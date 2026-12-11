//! Authorize daemon-host shell calls that attach private credentials.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use metheus_credential_redaction::Scrubber;
use metheus_local_tools::ShellArgs;
use metheus_protocol::Problem;
use rig_core::tool::{
    ExitStatus, Tool, ToolContext, ToolErrorKind, ToolExecutionError, args_schema,
};
use rig_harness::prelude::CallPlace;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::runtime::Handle;
use uuid::Uuid;

use zeroize::Zeroizing;

use super::resolve;
use super::shell::{publish, shell_error};
use crate::agent::AbortOnDrop;
use crate::agent::tool_errors::{dispatch_error, protection_error, reference_error};
use metheus_daemon_core::activity_problems::{self, EPHEMERAL_UNAVAILABLE, MISSING_CREDENTIAL};
use metheus_daemon_core::approvals::{self, CredentialDetail};
use metheus_daemon_core::credential_attachments::{Attachment, references};
use metheus_daemon_core::ephemeral_credentials::{
    CredentialScope, ResolutionError, ephemeral_handles_current, resolve_credentials,
};
use metheus_daemon_core::host_tools::{CredentialFiles, SHELL, UNATTENDED, shell};
use metheus_daemon_core::store::Store;
use metheus_daemon_core::store::recovery::dispatch::{DispatchError, Settlement};
use metheus_daemon_core::store::recovery::{EffectScope, ReceiptOwner};
use metheus_daemon_core::store::vault::{
    References, ResolvedCredential, SavedRevisions, VaultStore,
};

const FILE_ENV_PREFIX: &str = "METHEUS_CREDENTIAL_FILE_";
pub(super) const DESCRIPTION: &str = "Attach Vault or one-time credential fields by handle and field name. After manual approval, read their files at the paths in METHEUS_CREDENTIAL_FILE_1, METHEUS_CREDENTIAL_FILE_2, and so on. Omit credentials for ordinary shell use. Scheduled Tasks cannot attach credentials.";

#[derive(Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Args {
    /// The command line.
    pub(super) command: String,
    /// Seconds before stopping the command. Omit to wait until it exits.
    pub(super) timeout_secs: Option<u64>,
    /// Working directory relative to the Agent Workspace. Defaults to the Workspace root.
    pub(super) cwd: Option<String>,
    /// Credential fields to deliver as private files, in environment variable order starting at 1.
    #[serde(default)]
    #[schemars(length(max = 8))]
    pub(super) credentials: Vec<Attachment>,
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
}

impl Tool for CredentialShell {
    const NAME: &'static str = SHELL;
    type Args = Args;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        DESCRIPTION.into()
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
        if self.place.overlaid {
            return Err(ToolExecutionError::refused(
                "Shell cannot run in a Workspace overlay.",
            ));
        }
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
        let references = references(&credentials).map_err(reference_error)?;
        let path = PathBuf::from(cwd.as_deref().unwrap_or("."));
        let canonical = resolve(&self.place, &path)?;
        let operation = format!("{canonical:?}\n{command}");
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
                    SHELL.into(),
                    approved.arguments.clone(),
                )
                .await
                .map_err(|error| dispatch_error(&error))?;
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
        let mut shell = shell().without_external_output();
        let mut lease = files.lease().map_err(|_| files_unavailable())?;
        let values = credentials
            .iter()
            .map(|attachment| resolved[&attachment.handle].fields[&attachment.field].value());
        for (offset, value) in values.clone().enumerate() {
            let index = offset + 1;
            let path = CredentialFiles::write(&mut lease, index, value)
                .map_err(|_| files_unavailable())?;
            shell = shell.with_env(format!("{FILE_ENV_PREFIX}{index}"), path);
        }
        let scrubber = Scrubber::for_lines(
            values.map(|value| Zeroizing::new(value.to_owned())),
            [lease.path().to_string_lossy().into_owned()],
        );
        drop(resolved);
        let filter = self.place.filter.clone();
        // Scrub complete lines before the shared shell trims the captured output.
        let shell = shell.with_line_filter(move |text| {
            let text = scrubber.redact(text);
            match &filter {
                Some(filter) => filter.apply(&text),
                None => text,
            }
        });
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
            .map_err(|error| dispatch_error(&error))?;
        let place = self.place.clone();
        let execution = self.runtime.spawn(async move {
            // The process future owns the lease through cancellation and output capture.
            let _lease = lease;
            if !resolve(&place, &path).is_ok_and(|current| current == canonical) {
                return Err(DispatchError::Stale);
            }
            Ok(shell
                .run(ShellArgs {
                    command,
                    cwd: Some(canonical),
                    timeout_secs,
                })
                .await)
        });
        let _abort = AbortOnDrop(execution.abort_handle());
        let run = match execution
            .await
            .map_err(|_| dispatch_error(&DispatchError::OutcomeUnknown))?
        {
            Ok(run) => run,
            Err(error) => {
                let settle = self.runtime.spawn(reservation.settle(Settlement::Rejected));
                settle
                    .await
                    .unwrap_or(Err(DispatchError::OutcomeUnknown))
                    .map_err(|error| dispatch_error(&error))?;
                return Err(dispatch_error(&error));
            }
        };
        let output = run
            .map_err(shell_error)
            .and_then(|run| publish(context, run, timeout_secs));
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
            .unwrap_or(Err(DispatchError::OutcomeUnknown))
            .map_err(|error| dispatch_error(&error))?;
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
        path: PathBuf,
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
            tool: SHELL.into(),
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
        ResolutionError::Protection(error) => protection_error(error),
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
