//! The credential references and revision snapshot for one native approval.

use std::sync::Arc;

use rig_core::tool::{ToolExecutionError, ToolResult};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::approvals::CredentialDetail;
use crate::ephemeral_credentials::{CredentialScope, ResolutionError, resolve_credentials};
use crate::store::vault::{References, SavedRevisions, VaultStore};

pub(super) const ARGUMENT: &str = "credentials";
pub(super) const UNAVAILABLE: &str = "The Agent Daemon could not access the Credential Vault.";
const STALE: &str = "An attached credential changed. Review the Credential Vault in Desktop Settings, then confirm Retry in Conversation activity for fresh approval.";
const MAX_PAYLOAD_BYTES: usize = 512 * 1024;
const MAX_ATTACHMENTS: usize = 8;
pub(crate) const UNATTENDED_CODE: &str = "desktop_credential_approval_required";
const UNATTENDED: &str = "Credentialed desktop shell commands require approval on the Target Device. Review the Credential Vault in Desktop Settings, then confirm Retry in Conversation activity. Use interactive Chat for a command that needs a desktop credential attachment.";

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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Attachment {
    handle: String,
    field: String,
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
        let invalid = || {
            ToolExecutionError::invalid_args(
                "Select one or more credential handles and fields for the attachment.",
            )
        };
        let entries: Vec<Attachment> = serde_json::from_value(value).map_err(|_| invalid())?;
        if entries.is_empty() || entries.len() > MAX_ATTACHMENTS {
            return Err(invalid());
        }
        let mut references = References::new();
        for Attachment { handle, field } in &entries {
            if handle.is_empty() || field.is_empty() {
                return Err(invalid());
            }
            references
                .entry(handle.clone())
                .or_default()
                .insert(field.clone());
        }
        Ok(Self {
            references,
            entries,
            scope,
        })
    }

    pub(super) async fn propose(self, vault: &VaultStore) -> Result<Proposal, &'static str> {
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

impl Proposal {
    pub(super) async fn deliver(self, vault: &VaultStore) -> Result<Vec<u8>, &'static str> {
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
                ResolutionError::SavedMissing => STALE,
                other => refusal(other),
            })?;
        if self
            .revisions
            .iter()
            .any(|(handle, revision)| resolved[handle].revision != Some(*revision))
        {
            return Err(STALE);
        }
        if !self.revisions.is_empty()
            && !vault
                .mark_used(self.revisions)
                .await
                .map_err(|_| UNAVAILABLE)?
        {
            return Err(STALE);
        }
        let ephemeral = resolve_credentials(vault, scope.as_ref(), references)
            .await
            .map_err(refusal)?;
        resolved.extend(ephemeral);
        let values: Vec<_> = entries
            .iter()
            .map(|entry| resolved[&entry.handle].fields[&entry.field].value())
            .collect();
        let bytes = serde_json::to_vec(&values).map_err(|_| UNAVAILABLE)?;
        if bytes.len() > MAX_PAYLOAD_BYTES {
            return Err(
                "The credential attachment is too large. Select fewer fields and confirm a fresh operation.",
            );
        }
        Ok(bytes)
    }
}

fn refusal(error: ResolutionError) -> &'static str {
    match error {
        ResolutionError::EphemeralUnavailable => {
            "The one-time credential is unavailable to this work. Request a fresh one-time credential before asking for approval."
        }
        ResolutionError::SavedMissing => {
            "An attached credential or field is missing. Review the Credential Vault in Desktop Settings."
        }
        ResolutionError::Vault => UNAVAILABLE,
    }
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
            assert!(
                proposal
                    .deliver(&vault)
                    .await
                    .unwrap_err()
                    .contains("one-time credential is unavailable")
            );
        }
    }
}
