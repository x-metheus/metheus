//! The credential references and revision snapshot for one native approval.

use std::sync::Arc;

use metheus_protocol::target_device::{
    CredentialDetail, CredentialPayload, MAX_CREDENTIAL_PAYLOAD_BYTES,
};
use zeroize::Zeroizing;

use crate::credential_attachments::{Attachment, ReferenceError, references};
use crate::ephemeral_credentials::{CredentialScope, ResolutionError, resolve_credentials};
use crate::store::vault::{ProtectionError, References, SavedRevisions, VaultStore};

pub(crate) const UNAVAILABLE: &str = "The Agent Daemon could not access the Credential Vault.";
const STALE: &str = "An attached credential changed. Review the Credential Vault in Desktop Settings, then request the operation again for fresh approval.";

pub(crate) struct AttachmentRequest {
    references: References,
    entries: Vec<Attachment>,
    scope: Option<CredentialScope>,
}

impl AttachmentRequest {
    pub(crate) fn new(
        entries: Vec<Attachment>,
        scope: Option<CredentialScope>,
    ) -> Result<Self, ReferenceError> {
        let references = references(&entries)?;
        Ok(Self {
            references,
            entries,
            scope,
        })
    }

    pub(crate) fn entries(&self) -> &[Attachment] {
        &self.entries
    }

    pub(crate) async fn propose(self, vault: &VaultStore) -> Result<Proposal, CredentialFailure> {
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
                plaintext_command_access: true,
            },
        })
    }
}

pub(crate) struct Proposal {
    request: AttachmentRequest,
    revisions: Arc<SavedRevisions>,
    pub(super) detail: CredentialDetail,
}

pub(super) struct Delivery {
    pub(super) payload: CredentialPayload,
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
        let values = entries
            .iter()
            .map(|entry| {
                Zeroizing::new(
                    resolved[&entry.handle].fields[&entry.field]
                        .value()
                        .to_owned(),
                )
            })
            .collect();
        let payload = CredentialPayload::new(values);
        let bytes = Zeroizing::new(
            serde_json::to_vec(&payload).map_err(|_| CredentialFailure::Refused(UNAVAILABLE))?,
        );
        if bytes.len() > MAX_CREDENTIAL_PAYLOAD_BYTES {
            return Err(CredentialFailure::Refused(
                "The credential attachment is too large. Select fewer fields and confirm a fresh operation.",
            ));
        }
        Ok(Delivery {
            payload,
            checks: DispatchCredentials {
                revisions: self.revisions,
                handles,
                scope,
            },
        })
    }
}

#[derive(Debug)]
pub(crate) enum CredentialFailure {
    Refused(&'static str),
    Protection(ProtectionError),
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
    use serde_json::json;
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
            let proposal = AttachmentRequest::new(
                vec![Attachment {
                    handle: fulfillment["handle"].as_str().unwrap().into(),
                    field: "token".into(),
                }],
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
