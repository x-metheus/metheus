//! Authorize daemon-host shell calls that attach private credentials.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use crate::agent::host_approval::HostCall;
use metheus_credential_redaction::Scrubber;
use metheus_protocol::operation::ShellArgs;
use rig_core::tool::{ToolContext, ToolExecutionError};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use zeroize::Zeroizing;

use super::resolve;
use super::shell::{publish, settlement, shell_error};
use crate::agent::AbortOnDrop;
use crate::agent::tool_errors::{dispatch_error, protection_error, reference_error};
use metheus_daemon_core::activity_problems::{EPHEMERAL_UNAVAILABLE, MISSING_CREDENTIAL};
use metheus_daemon_core::approvals::{self, credentials::CredentialApproval};
use metheus_daemon_core::credential_attachments::{Attachment, references};
use metheus_daemon_core::ephemeral_credentials::{
    ResolutionError, ephemeral_handles_current, resolve_credentials,
};
use metheus_daemon_core::host_tools::{CredentialFiles, UNATTENDED};
use metheus_daemon_core::store::recovery::dispatch::{DispatchError, Settlement};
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
    /// Seconds before stopping the command. On host the default is 600.
    pub(super) timeout_secs: Option<u64>,
    /// Working directory. Required on a device. On host defaults to the Agent Workspace root.
    pub(super) cwd: Option<String>,
    /// Credential fields to deliver as private files, in environment variable order starting at 1.
    #[serde(default)]
    #[schemars(length(max = 8))]
    pub(super) credentials: Vec<Attachment>,
}

impl HostCall<'_> {
    pub(in crate::agent) async fn credential_shell(
        &self,
        context: &mut ToolContext,
        args: ShellArgs,
        credentials: Vec<Attachment>,
    ) -> Result<String, ToolExecutionError> {
        if self.place.overlaid {
            return Err(ToolExecutionError::refused(
                "Shell cannot run in a Workspace overlay.",
            ));
        }
        if self.call.unattended {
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
        let files = self.call.files.as_ref().ok_or_else(files_unavailable)?;
        let command = super::shell::workspace_shell(args)?;
        let references = references(&credentials).map_err(reference_error)?;
        let path = command.directory().to_owned();
        let canonical = resolve(self.place, &path)?;
        let operation = command.approval_operation(&canonical);
        let effect = self
            .call
            .store
            .prepare_workspace_shell(self.call.bot, self.call.owner, &command, &credentials)
            .await
            .map_err(|error| dispatch_error(&error))?;
        let (resolved, revisions) = self
            .authorize_credentials(
                references,
                &credentials,
                operation,
                path.clone(),
                canonical.clone(),
                effect.requires_confirmation(),
            )
            .await?;
        if resolve(self.place, &path)? != canonical {
            return Err(ToolExecutionError::refused(
                "The Workspace path changed while waiting for approval.",
            ));
        }
        let mut shell = command.launcher().without_external_output();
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
        if !resolve(self.place, &path).is_ok_and(|current| current == canonical) {
            return Err(dispatch_error(&DispatchError::Stale));
        }
        let scope = self.call.scope.clone();
        let reservation = effect
            .reserve(&self.call.store, move |tx| {
                Ok(ephemeral_handles_current(
                    scope.as_ref(),
                    credentials.iter().map(|entry| entry.handle.as_str()),
                ) && VaultStore::mark_used_in_dispatch(tx, &revisions)?)
            })
            .await
            .map_err(|error| dispatch_error(&error))?;
        let place = self.place.clone();
        let timeout_secs = command.effective_timeout_secs();
        let execution = self.call.runtime.spawn(async move {
            // The process future owns the lease through cancellation and output capture.
            let _lease = lease;
            if !resolve(&place, &path).is_ok_and(|current| current == canonical) {
                return Err(DispatchError::Stale);
            }
            Ok(shell.run(command.into_args(canonical)).await)
        });
        let _abort = AbortOnDrop(execution.abort_handle());
        let run = match execution
            .await
            .map_err(|_| dispatch_error(&DispatchError::OutcomeUnknown))?
        {
            Ok(run) => run,
            Err(error) => {
                let settle = self
                    .call
                    .runtime
                    .spawn(reservation.settle(Settlement::Rejected));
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
        let settlement = settlement(context, &output);
        let settle = self.call.runtime.spawn(reservation.settle(settlement));
        settle
            .await
            .unwrap_or(Err(DispatchError::OutcomeUnknown))
            .map_err(|error| dispatch_error(&error))?;
        output.map_err(|_| {
            ToolExecutionError::other("The Agent Daemon could not run the approved shell command.")
        })
    }

    async fn authorize_credentials(
        &self,
        mut references: References,
        credentials: &[Attachment],
        operation: String,
        path: PathBuf,
        canonical: PathBuf,
        outcome_unknown: bool,
    ) -> Result<(BTreeMap<String, ResolvedCredential>, Arc<SavedRevisions>), ToolExecutionError>
    {
        let vault = self.call.store.vault();
        let (revisions, (credential_labels, field_names)) = {
            let resolved =
                resolve_credentials(&vault, self.call.scope.as_ref(), references.clone())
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
        let approval = CredentialApproval::shell(self.call.host, operation, outcome_unknown);
        let expected = Arc::clone(&revisions);
        let place = self.place.clone();
        let ask = approval.ask(
            &self.call.store,
            self.call.bot,
            credential_labels,
            field_names,
            approvals::Check::database(move |db| {
                VaultStore::saved_revisions_current(db, &expected)
            })
            .with_filesystem(move || {
                resolve(&place, &path).is_ok_and(|current| current == canonical)
            }),
        );
        if !self
            .call
            .store
            .with_approval_input(self.call.source, ask)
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
            resolve_credentials(&vault, self.call.scope.as_ref(), ephemeral)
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
