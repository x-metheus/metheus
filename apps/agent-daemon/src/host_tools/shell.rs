//! Shell registration and the per-call credential delivery path.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rig_core::tool::{Tool, ToolContext, ToolExecutionError, args_schema};
use rig_harness::prelude::{CallPlace, Processes, ShellOutput, ToolDef, World};
use rig_harness::rig_tools::{LineFilter, Shell, ShellArgs};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::runtime::Handle;
use tokio::task::AbortHandle;
use uuid::Uuid;

use super::CredentialFiles;
use crate::agent::host_approval::resolve;
use crate::agent::http_request::Scrubber;
use crate::approvals::{self, CredentialDetail};
use crate::ephemeral_credentials::{CredentialScope, ResolutionError, resolve_credentials};
use crate::store::Store;
use crate::store::vault::{
    References, ResolvedCredential, SavedRevisions, VaultStore, valid_field_name,
};

const FILE_ENV_PREFIX: &str = "METHEUS_CREDENTIAL_FILE_";
const MAX_ATTACHMENTS: usize = 8;
pub(crate) const UNATTENDED: &str = "shell_credentials_unattended";
const DESCRIPTION: &str = " Attach Vault or one-time credential fields by handle and field name. After manual approval, read their files at the paths in METHEUS_CREDENTIAL_FILE_1, METHEUS_CREDENTIAL_FILE_2, and so on. Omit credentials for ordinary shell use. Scheduled Tasks cannot attach credentials.";

#[derive(Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Args {
    /// The command line.
    command: String,
    /// Seconds before stopping the command. Omit to wait until it exits.
    timeout_secs: Option<u64>,
    /// Working directory relative to the Agent Workspace. Defaults to the Workspace root.
    cwd: Option<String>,
    /// Credential fields to deliver as private files, in environment variable order starting at 1.
    #[serde(default)]
    #[schemars(length(max = 8))]
    credentials: Vec<Attachment>,
}

#[derive(Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Attachment {
    /// Opaque vault: or ephemeral: handle.
    handle: String,
    /// Name of the field whose raw contents the file will contain.
    field: String,
}

pub(crate) fn credential_attempt(name: &str, args: &Map<String, Value>) -> bool {
    name == Shell::NAME
        && args
            .get("credentials")
            .is_some_and(|value| !value.as_array().is_some_and(Vec::is_empty))
}

pub(super) fn describe_credentials(world: &mut World) {
    let mut tools = world.query::<&mut ToolDef>();
    if let Some(mut shell) = tools
        .iter_mut(world)
        .find(|tool| tool.0.name.as_str() == Shell::NAME)
    {
        let definition = Arc::make_mut(&mut shell.0);
        definition.parameters = args_schema::<Args>();
        definition.description.push_str(DESCRIPTION);
    }
}

#[derive(Clone)]
pub(crate) struct CredentialShell {
    pub(crate) store: Store,
    pub(crate) runtime: Handle,
    pub(crate) bot: Uuid,
    pub(crate) host: Uuid,
    pub(crate) place: CallPlace,
    pub(crate) scope: Option<CredentialScope>,
    pub(crate) unattended: bool,
    pub(crate) files: Option<CredentialFiles>,
    pub(crate) processes: Processes,
    pub(crate) output: ShellOutput,
}

impl Tool for CredentialShell {
    const NAME: &'static str = Shell::NAME;
    type Args = Args;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        DESCRIPTION.trim_start().into()
    }

    fn parameters(&self) -> Value {
        args_schema::<Args>()
    }

    async fn call(
        &self,
        context: &mut ToolContext,
        args: Args,
    ) -> Result<String, ToolExecutionError> {
        let Args {
            command,
            cwd,
            timeout_secs,
            credentials,
        } = args;
        let mut args = ShellArgs {
            command,
            cwd,
            timeout_secs,
        };
        if credentials.is_empty() {
            return Err(ToolExecutionError::invalid_args(
                "Expected credential attachments.",
            ));
        }
        if self.unattended {
            let message = "Scheduled Tasks cannot attach credentials to shell commands. Add or adjust credentials in Desktop Settings → Credential Vault. Confirm Retry in Conversation activity to retry the original call with its Run restrictions. Use an interactive Conversation to approve a shell attachment.";
            return Err(ToolExecutionError::refused(message)
                .with_code(UNATTENDED)
                .with_model_feedback(
                    json!({
                        "status": "refused", "code": UNATTENDED, "message": message,
                    })
                    .to_string(),
                ));
        }
        let files = self.files.as_ref().ok_or_else(files_unavailable)?;
        if timeout_secs == Some(0) {
            return Err(ToolExecutionError::invalid_args(
                "timeout_secs must be at least 1; leave it out to wait until the command ends",
            ));
        }
        let references = references(&credentials)?;
        let path = args.cwd.as_deref().unwrap_or(".");
        let canonical = resolve(&self.place, path)?;
        let operation = format!("{canonical:?}\n{}", args.command);
        let approved = self.clone();
        let checked_path = path.to_owned();
        let checked_target = canonical.clone();
        let task = self.runtime.spawn(async move {
            approved
                .authorize(
                    references,
                    &credentials,
                    operation,
                    checked_path,
                    checked_target,
                )
                .await
                .map(|resolved| (credentials, resolved))
        });
        let _abort = AbortOnDrop(task.abort_handle());
        let (credentials, (resolved, revisions)) =
            task.await.map_err(|_| approval_unavailable())??;
        if resolve(&self.place, path)? != canonical {
            return Err(ToolExecutionError::refused(
                "The Workspace path changed while waiting for approval.",
            ));
        }
        // Freeze the approved cwd and read the current launcher without mutating the app-wide policy.
        let cwd = canonical
            .strip_prefix(&self.place.base)
            .ok()
            .and_then(Path::to_str)
            .ok_or_else(|| {
                ToolExecutionError::refused("This call is outside the configured Agent Workspace.")
            })?;
        args.cwd = (!cwd.is_empty()).then(|| cwd.to_owned());
        let mut launcher = self.processes.launcher().in_dir(&self.place.base);
        let lease = files.lease().map_err(|_| files_unavailable())?;
        let values = credentials
            .iter()
            .map(|attachment| resolved[&attachment.handle].fields[&attachment.field].value());
        for (offset, value) in values.clone().enumerate() {
            let index = offset + 1;
            let path = lease.write(index, value).map_err(|_| files_unavailable())?;
            launcher = launcher.with_env(format!("{FILE_ENV_PREFIX}{index}"), path);
        }
        let scrubber = Arc::new(Scrubber::from_values(
            values.clone().chain(
                values
                    .filter(|value| value.contains('\n'))
                    .flat_map(str::lines),
            ),
        ));
        drop(resolved);
        let private_path = lease.path().to_string_lossy().into_owned();
        let place = self.place.clone();
        #[cfg(windows)]
        let place = super::windows::powershell(place);
        let filter = place.filter;
        let line_scrubber = Arc::clone(&scrubber);
        let shell = Shell {
            launcher,
            cut: self.output.cut(),
            filter: Some(LineFilter::new(move |text| {
                let text = line_scrubber.redact(text);
                let text = if text.contains(&private_path) {
                    text.replace(&private_path, "[redacted]")
                } else {
                    text
                };
                match &filter {
                    Some(filter) => filter.apply(&text),
                    None => text,
                }
            })),
            // Keep credential command output out of Workspace-readable spill files and live events.
            live: None,
            spill: None,
            workspace: place.workspace,
            confine: place.confine,
        };
        if !revisions.is_empty() {
            let vault = self.store.vault();
            let record = self
                .runtime
                .spawn(async move { vault.mark_used(revisions).await });
            let _abort = AbortOnDrop(record.abort_handle());
            let current = record
                .await
                .map_err(|_| approval_unavailable())?
                .map_err(|_| approval_unavailable())?;
            if !current {
                return Err(credential_changed());
            }
        }
        let output = shell.call(context, args).await;
        drop(lease);
        output.map(|text| scrubber.redact(&text)).map_err(|_| {
            ToolExecutionError::other("The Agent Daemon could not run the approved shell command.")
        })
    }
}

impl CredentialShell {
    async fn authorize(
        &self,
        mut references: References,
        credentials: &[Attachment],
        operation: String,
        path: String,
        canonical: PathBuf,
    ) -> Result<(BTreeMap<String, ResolvedCredential>, Arc<SavedRevisions>), ToolExecutionError>
    {
        let vault = self.store.vault();
        let (revisions, (credential_labels, field_names)) = {
            let resolved = resolve_credentials(&vault, self.scope.as_ref(), references.clone())
                .await
                .map_err(resolution_error)?;
            let revisions: SavedRevisions = resolved
                .iter()
                .filter_map(|(handle, credential)| {
                    credential
                        .revision
                        .map(|revision| (handle.clone(), revision))
                })
                .collect();
            let details = credentials
                .iter()
                .map(|entry| (resolved[&entry.handle].name.clone(), entry.field.clone()))
                .unzip();
            (Arc::new(revisions), details)
        };
        let (_, _, bot_name, _, _) = self
            .store
            .approval_context(self.bot, None)
            .await
            .map_err(|_| approval_unavailable())?;
        let event = approvals::Event {
            id: Uuid::new_v4(),
            bot: self.bot,
            bot_name,
            target: format!("Agent Daemon host ({})", self.host),
            tool: Shell::NAME.into(),
            operation,
            status: approvals::Status::Pending,
            reason: "This command can read the attached plaintext. It can copy the secret or return it to the Bot beyond the file's lifetime.".into(),
            credential_detail: Some(CredentialDetail {
                credential_labels,
                field_names,
                method: None,
                target_host: None,
                plaintext_command_access: true,
            }),
        };
        let expected = Arc::clone(&revisions);
        let place = self.place.clone();
        if !approvals::ask(
            &self.store,
            event,
            None,
            Arc::new(move |db| {
                Ok(
                    resolve(&place, &path).is_ok_and(|current| current == canonical)
                        && VaultStore::saved_revisions_current(db, &expected)?,
                )
            }),
        )
        .await
        .map_err(|_| approval_unavailable())?
        {
            return Err(ToolExecutionError::refused(
                "Shell credential use was denied or its approval expired.",
            ));
        }
        // Resolve saved revisions before checking one-time scope and TTL again, after the final store wait.
        let ephemeral = references
            .extract_if(.., |handle, _| handle.starts_with("ephemeral:"))
            .collect();
        let mut resolved = resolve_credentials(&vault, None, references)
            .await
            .map_err(resolution_error)?;
        if revisions
            .iter()
            .any(|(handle, revision)| resolved[handle].revision != Some(*revision))
        {
            return Err(credential_changed());
        }
        resolved.extend(
            resolve_credentials(&vault, self.scope.as_ref(), ephemeral)
                .await
                .map_err(resolution_error)?,
        );
        Ok((resolved, revisions))
    }
}

fn references(attachments: &[Attachment]) -> Result<References, ToolExecutionError> {
    let invalid = || {
        ToolExecutionError::invalid_args(
            "Use up to eight distinct credential handle and field pairs.",
        )
    };
    if attachments.len() > MAX_ATTACHMENTS {
        return Err(invalid());
    }
    let mut refs = References::new();
    for Attachment { handle, field } in attachments {
        let valid = handle.split_once(':').is_some_and(|(kind, id)| {
            matches!(kind, "vault" | "ephemeral") && Uuid::parse_str(id).is_ok()
        }) && valid_field_name(field);
        if !valid
            || !refs
                .entry(handle.clone())
                .or_default()
                .insert(field.clone())
        {
            return Err(invalid());
        }
    }
    Ok(refs)
}

fn resolution_error(error: ResolutionError) -> ToolExecutionError {
    match error {
        ResolutionError::EphemeralUnavailable => ToolExecutionError::refused(
            "This one-time credential is unavailable in the current work. Make a fresh Credential Request.",
        ),
        ResolutionError::SavedMissing => ToolExecutionError::refused(
            "A saved Vault Credential or field is unavailable. Check Desktop Settings and confirm Retry.",
        ),
        ResolutionError::Vault => approval_unavailable(),
    }
}

fn credential_changed() -> ToolExecutionError {
    ToolExecutionError::refused(
        "A Vault Credential changed before execution. Confirm Retry to request fresh approval.",
    )
}

fn approval_unavailable() -> ToolExecutionError {
    ToolExecutionError::other("The Agent Daemon could not authorize shell credential delivery.")
}

fn files_unavailable() -> ToolExecutionError {
    ToolExecutionError::other("The Agent Daemon could not prepare private shell credential files.")
}

struct AbortOnDrop(AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}
