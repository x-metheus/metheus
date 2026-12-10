//! Shell registration and the per-call credential delivery path.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use metheus_credential_redaction::Scrubber;
use metheus_protocol::Problem;
use rig_core::tool::{
    ExitStatus, Tool, ToolContext, ToolErrorKind, ToolExecutionError, args_schema,
};
use rig_harness::prelude::{CallPlace, Processes, ShellOutput, ToolDef, World};
use rig_harness::rig_tools::{LineFilter, Shell, ShellArgs};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::runtime::Handle;
use uuid::Uuid;

use crate::agent::AbortOnDrop;
use zeroize::Zeroizing;

use super::CredentialFiles;
use crate::activity_problems::{self, EPHEMERAL_UNAVAILABLE, MISSING_CREDENTIAL};
use crate::agent::host_approval::resolve;
use crate::approvals::{self, CredentialDetail};
use crate::credential_attachments::{Attachment, references};
use crate::ephemeral_credentials::{
    CredentialScope, ResolutionError, ephemeral_handles_current, resolve_credentials,
};
use crate::store::Store;
use crate::store::recovery::dispatch::{DispatchError, Settlement};
use crate::store::recovery::{EffectScope, ReceiptOwner};
use crate::store::vault::{References, ResolvedCredential, SavedRevisions, VaultStore};

const FILE_ENV_PREFIX: &str = "METHEUS_CREDENTIAL_FILE_";
pub(crate) use crate::activity_problems::SHELL_CREDENTIALS_UNATTENDED as UNATTENDED;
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
    pub(crate) owner: Option<ReceiptOwner>,
    pub(crate) arguments: Value,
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
            let message = "Scheduled Tasks cannot attach credentials to shell commands. Add or adjust credentials in Desktop Settings → Credential Vault. Use an interactive Conversation to approve a shell attachment.";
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
        let path = args.cwd.as_deref().unwrap_or(".").to_owned();
        let canonical = resolve(&self.place, &path)?;
        let operation = format!("{canonical:?}\n{}", args.command);
        let approved = self.clone();
        let checked_path = path.clone();
        let dispatch_path = path.clone();
        let checked_target = canonical.clone();
        let task = self.runtime.spawn(async move {
            let effect = approved
                .store
                .prepare_effect(
                    approved.bot,
                    approved.owner,
                    EffectScope::Daemon,
                    Shell::NAME.into(),
                    approved.arguments.clone(),
                )
                .await
                .map_err(|error| error.tool_error())?;
            approved
                .authorize(
                    references,
                    &credentials,
                    operation,
                    checked_path,
                    checked_target,
                    effect.requires_confirmation(),
                )
                .await
                .map(|resolved| (credentials, resolved, effect))
        });
        let _abort = AbortOnDrop(task.abort_handle());
        let (credentials, (resolved, revisions), effect) =
            task.await.map_err(|_| approval_unavailable())??;
        if resolve(&self.place, &path)? != canonical {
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
        let mut lease = files.lease().map_err(|_| files_unavailable())?;
        let values = credentials
            .iter()
            .map(|attachment| resolved[&attachment.handle].fields[&attachment.field].value());
        for (offset, value) in values.clone().enumerate() {
            let index = offset + 1;
            let path = CredentialFiles::write(&mut lease, index, value)
                .map_err(|_| files_unavailable())?;
            launcher = launcher.with_env(format!("{FILE_ENV_PREFIX}{index}"), path);
        }
        let scrubber = Scrubber::for_lines(
            values.map(|value| Zeroizing::new(value.to_owned())),
            [lease.path().to_string_lossy().into_owned()],
        );
        drop(resolved);
        let place = self.place.clone();
        #[cfg(windows)]
        let place = super::windows::powershell(place);
        let filter = place.filter;
        let shell = Shell {
            launcher,
            cut: self.output.cut(),
            filter: Some(LineFilter::new(move |text| {
                let text = scrubber.redact(text);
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
        let store = self.store.clone();
        let scope = self.scope.clone();
        let handles: Vec<_> = credentials.into_iter().map(|entry| entry.handle).collect();
        let dispatch_place = self.place.clone();
        let dispatch_target = canonical.clone();
        let record = self.runtime.spawn(async move {
            if !resolve(&dispatch_place, &dispatch_path)
                .is_ok_and(|current| current == dispatch_target)
            {
                return Err(DispatchError::Stale);
            }
            effect
                .reserve(&store, move |tx| {
                    Ok(ephemeral_handles_current(
                        scope.as_ref(),
                        handles.iter().map(String::as_str),
                    ) && VaultStore::mark_used_in_dispatch(tx, &revisions)?)
                })
                .await
        });
        let _abort = AbortOnDrop(record.abort_handle());
        let reservation = record
            .await
            .map_err(|_| approval_unavailable())?
            .map_err(|error| error.tool_error())?;
        if !resolve(&self.place, &path).is_ok_and(|current| current == canonical) {
            let settle = self.runtime.spawn(reservation.settle(Settlement::Rejected));
            settle
                .await
                .map_err(|_| DispatchError::OutcomeUnknown.tool_error())?
                .map_err(|error| error.tool_error())?;
            return Err(DispatchError::Stale.tool_error());
        }
        let output = shell.call(context, args).await;
        drop(lease);
        let settlement = match &output {
            Ok(_)
                if matches!(
                    context.result::<ExitStatus>(),
                    Ok(Some(ExitStatus::Exited(_)))
                ) =>
            {
                Settlement::Completed
            }
            Err(error)
                if matches!(
                    error.kind(),
                    ToolErrorKind::InvalidArgs | ToolErrorKind::PermissionDenied
                ) =>
            {
                Settlement::Rejected
            }
            _ => Settlement::Unknown,
        };
        let settle = self.runtime.spawn(reservation.settle(settlement));
        settle
            .await
            .map_err(|_| DispatchError::OutcomeUnknown.tool_error())?
            .map_err(|error| error.tool_error())?;
        output.map_err(|_| {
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
        outcome_unknown: bool,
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
            target: approvals::Target::daemon_host(self.host),
            tool: Shell::NAME.into(),
            operation,
            status: approvals::Status::Pending,
            reason: activity_problems::problem(Problem::ApprovalPlaintextCredentialAccess, "This command can read the attached plaintext. It can copy the secret or return it to the Bot beyond the file's lifetime.").into(),
            resolution: None,
            outcome_unknown: outcome_unknown.then_some(approvals::OutcomeUnknown),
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
            approvals::Check::database(move |db| {
                VaultStore::saved_revisions_current(db, &expected)
            })
            .with_filesystem(move || {
                resolve(&place, &path).is_ok_and(|current| current == canonical)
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

fn resolution_error(error: ResolutionError) -> ToolExecutionError {
    match error {
        ResolutionError::EphemeralUnavailable => ToolExecutionError::refused(
            "This one-time credential is unavailable in the current work. Make a fresh Credential Request.",
        ).with_code(EPHEMERAL_UNAVAILABLE),
        ResolutionError::SavedMissing => ToolExecutionError::refused(
            "A saved Vault Credential or field is unavailable. Ask the user to review the Credential Vault in Desktop Settings.",
        ).with_code(MISSING_CREDENTIAL),
        ResolutionError::Protection(error) => error.tool_error(),
        ResolutionError::Vault => approval_unavailable(),
    }
}

fn credential_changed() -> ToolExecutionError {
    ToolExecutionError::refused(
        "A Vault Credential changed before execution. Request fresh approval using the current credential.",
    )
}

fn approval_unavailable() -> ToolExecutionError {
    ToolExecutionError::other("The Agent Daemon could not authorize shell credential delivery.")
}

fn files_unavailable() -> ToolExecutionError {
    ToolExecutionError::other("The Agent Daemon could not prepare private shell credential files.")
}
