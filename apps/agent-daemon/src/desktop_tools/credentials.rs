//! The credential references and revision snapshot for one native approval.

use std::sync::Arc;

use rig_core::tool::{ToolExecutionError, ToolResult};
use serde_json::{Value, json};

use crate::approvals::CredentialDetail;
use crate::credential_attachments::{Attachment, MAX_ATTACHMENTS, references};
use crate::ephemeral_credentials::{CredentialScope, ResolutionError, resolve_credentials};
use crate::store::vault::{ProtectionError, References, SavedRevisions, VaultStore};

pub(super) const ARGUMENT: &str = "credentials";
pub(super) const UNAVAILABLE: &str = "The Agent Daemon could not access the Credential Vault.";
const STALE: &str = "An attached credential changed. Review the Credential Vault in Desktop Settings, then request the operation again for fresh approval.";
const MAX_PAYLOAD_BYTES: usize = 512 * 1024;
pub(super) use crate::activity_problems::DESKTOP_CREDENTIAL_APPROVAL_REQUIRED as UNATTENDED_CODE;
const UNATTENDED: &str = "Credentialed desktop shell commands require approval on the Target Device. Review the Credential Vault in Desktop Settings. Use interactive Chat for a command that needs a desktop credential attachment.";

pub(super) fn nonempty(value: &Value) -> bool {
    value.as_array().is_none_or(|entries| !entries.is_empty())
}

pub(super) fn unattended_result() -> ToolResult {
    ToolResult::failed(
        ToolExecutionError::refused(UNATTENDED)
            .with_code(UNATTENDED_CODE)
            .with_model_feedback(
                json!({"status": "refused", "code": UNATTENDED_CODE, "message": UNATTENDED})
                    .to_string(),
            ),
    )
}

pub(super) fn schema() -> Value {
    json!({
        "type": "array", "maxItems": MAX_ATTACHMENTS,
        "description": "Optional Vault or one-time credential fields. The approved command reads the raw contents from the paths in METHEUS_CREDENTIAL_FILE_1, METHEUS_CREDENTIAL_FILE_2, and so on, in the listed order. Each use requires approval on the Target Device over HTTPS. Never put credential values in the command or arguments.",
        "items": {"type": "object", "additionalProperties": false, "required": ["handle", "field"], "properties": {
            "handle": {"type": "string"}, "field": {"type": "string"}
        }}
    })
}

pub(super) struct AttachmentRequest {
    references: References,
    entries: Vec<Attachment>,
    scope: Option<CredentialScope>,
}

impl AttachmentRequest {
    pub(super) fn parse(
        value: Value,
        scope: Option<CredentialScope>,
    ) -> Result<Self, ToolExecutionError> {
        let entries: Vec<Attachment> = serde_json::from_value(value).map_err(|_| {
            ToolExecutionError::invalid_args(
                "Select one or more credential handles and fields for the attachment.",
            )
        })?;
        let references = references(&entries)?;
        Ok(Self {
            references,
            entries,
            scope,
        })
    }

    pub(super) async fn propose(self, vault: &VaultStore) -> Result<Proposal, CredentialFailure> {
        let resolved = resolve_credentials(vault, self.scope.as_ref(), self.references.clone())
            .await
            .map_err(refusal)?;
        let revisions = resolved
            .iter()
            .filter_map(|(handle, credential)| {
                credential
                    .revision
                    .map(|revision| (handle.clone(), revision))
            })
            .collect();
        let (labels, fields) = self
            .entries
            .iter()
            .map(|entry| (resolved[&entry.handle].name.clone(), entry.field.clone()))
            .unzip();
        Ok(Proposal {
            request: self,
            revisions: Arc::new(revisions),
            detail: CredentialDetail {
                credential_labels: labels,
                field_names: fields,
                method: None,
                target_host: None,
                plaintext_command_access: true,
            },
        })
    }
}

pub(super) struct Proposal {
    request: AttachmentRequest,
    revisions: Arc<SavedRevisions>,
    pub(super) detail: CredentialDetail,
}

pub(super) struct Delivery {
    pub(super) payload: Vec<u8>,
    pub(super) checks: DispatchCredentials,
}

pub(super) struct DispatchCredentials {
    pub(super) revisions: Arc<SavedRevisions>,
    pub(super) handles: Vec<String>,
    pub(super) scope: Option<CredentialScope>,
}

impl Proposal {
    pub(super) async fn deliver(self, vault: &VaultStore) -> Result<Delivery, CredentialFailure> {
        let AttachmentRequest {
            mut references,
            entries,
            scope,
        } = self.request;
        let saved: References = references
            .extract_if(.., |handle, _| self.revisions.contains_key(handle))
            .collect();
        let mut resolved = resolve_credentials(vault, None, saved)
            .await
            .map_err(|error| match error {
                ResolutionError::SavedMissing => CredentialFailure::Refused(STALE),
                other => refusal(other),
            })?;
        if self
            .revisions
            .iter()
            .any(|(handle, revision)| resolved[handle].revision != Some(*revision))
        {
            return Err(CredentialFailure::Refused(STALE));
        }
        let handles = references.keys().cloned().collect();
        let ephemeral = resolve_credentials(vault, scope.as_ref(), references)
            .await
            .map_err(refusal)?;
        resolved.extend(ephemeral);
        let values: Vec<_> = entries
            .iter()
            .map(|entry| resolved[&entry.handle].fields[&entry.field].value())
            .collect();
        let bytes =
            serde_json::to_vec(&values).map_err(|_| CredentialFailure::Refused(UNAVAILABLE))?;
        if bytes.len() > MAX_PAYLOAD_BYTES {
            return Err(CredentialFailure::Refused(
                "The credential attachment is too large. Select fewer fields and confirm a fresh operation.",
            ));
        }
        Ok(Delivery {
            payload: bytes,
            checks: DispatchCredentials {
                revisions: self.revisions,
                handles,
                scope,
            },
        })
    }
}

#[derive(Debug)]
pub(super) enum CredentialFailure {
    Refused(&'static str),
    Protection(ProtectionError),
}

impl CredentialFailure {
    pub(super) fn tool_error(self) -> ToolExecutionError {
        match self {
            Self::Refused(message) => {
                ToolExecutionError::refused(message).with_model_feedback(message)
            }
            Self::Protection(error) => error.tool_error(),
        }
    }
}

fn refusal(error: ResolutionError) -> CredentialFailure {
    let message = match error {
        ResolutionError::EphemeralUnavailable => {
            "The one-time credential is unavailable to this work. Request a fresh one-time credential before asking for approval."
        }
        ResolutionError::SavedMissing => {
            "An attached credential or field is missing. Review the Credential Vault in Desktop Settings."
        }
        ResolutionError::Protection(error) => return CredentialFailure::Protection(error),
        ResolutionError::Vault => UNAVAILABLE,
    };
    CredentialFailure::Refused(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use tokio::time::{self, Duration, Instant};

    use crate::credential_requests::Request;
    use crate::ephemeral_credentials::OneTimeCapture;
    use crate::store::Store;

    #[tokio::test(start_paused = true)]
    async fn pending_desktop_credentials_cannot_use_closed_or_expired_one_time_scopes() {
        let database = tempfile::NamedTempFile::new().unwrap();
        let vault = Store::open(database.path()).unwrap().vault();
        let request: Request = serde_json::from_value(json!({
            "kind":"api_token", "persistence":"ephemeral", "label":"Sample fixture",
            "reason":"Exercise scoped desktop approval", "fields":[]
        }))
        .unwrap();
        let request = request.validate().unwrap();
        for expire in [false, true] {
            let scope = CredentialScope::new();
            let (capture, fulfillment) = OneTimeCapture::prepare(
                &request,
                Vec::new(),
                BTreeMap::from([(
                    "token".into(),
                    serde_json::from_value(json!("one-time sample")).unwrap(),
                )]),
                Instant::now(),
            )
            .unwrap();
            scope.publish(capture, || Ok(())).unwrap();
            let fulfillment = serde_json::to_value(fulfillment).unwrap();
            let proposal = AttachmentRequest::parse(
                json!([{"handle":fulfillment["handle"], "field":"token"}]),
                Some(scope.clone()),
            )
            .unwrap()
            .propose(&vault)
            .await
            .unwrap();
            if expire {
                time::advance(Duration::from_secs(10 * 60)).await;
            } else {
                scope.close();
            }
            assert!(matches!(
                proposal.deliver(&vault).await,
                Err(CredentialFailure::Refused(message)) if message.contains("one-time credential is unavailable")
            ));
        }
    }
}
