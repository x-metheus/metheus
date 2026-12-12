//! Memory-only capture and resolution inside an active Turn or Run.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use tokio::time::{self, Instant};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::credential_requests::{CaptureError, Fulfillment, Persistence, Request};
use crate::store::vault::{
    ProtectionError, References, ResolvedCredential, ResolvedField, VaultStore,
    normalize_allowed_hosts,
};

const TTL: Duration = Duration::from_secs(10 * 60);
const PREFIX: &str = "ephemeral:";

/// Redacts its debug representation and wipes the owned buffer on drop.
#[derive(Clone, Deserialize, Eq, PartialEq)]
#[serde(transparent)]
pub struct SecretValue(#[serde(deserialize_with = "deserialize_value")] Zeroizing<String>);

fn deserialize_value<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Zeroizing<String>, D::Error> {
    String::deserialize(input).map(Zeroizing::new)
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

impl From<String> for SecretValue {
    fn from(value: String) -> Self {
        Self::from_zeroizing(Zeroizing::new(value))
    }
}

impl SecretValue {
    pub(crate) fn from_zeroizing(value: Zeroizing<String>) -> Self {
        Self(value)
    }

    pub fn expose(&self) -> &str {
        self.0.as_str()
    }

    pub(crate) fn into_public(mut self) -> String {
        std::mem::take(&mut *self.0)
    }
}

struct Entry {
    deadline: Instant,
    credential: ResolvedCredential,
}

/// An in-process capability. Only its owning work can close it or share it with inline work.
#[derive(Clone)]
pub struct CredentialScope(Arc<Mutex<Option<HashMap<String, Entry>>>>);

impl Default for CredentialScope {
    fn default() -> Self {
        Self::new()
    }
}

impl CredentialScope {
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(Some(HashMap::new()))))
    }

    pub fn close(&self) {
        self.0
            .lock()
            .expect("credential scope lock poisoned")
            .take();
    }

    /// Commit metadata and publish the credential while settlement cannot close the scope.
    pub fn publish(
        &self,
        capture: OneTimeCapture,
        commit: impl FnOnce() -> rusqlite::Result<()>,
    ) -> anyhow::Result<()> {
        let mut scope = self.0.lock().expect("credential scope lock poisoned");
        let entries = scope
            .as_mut()
            .filter(|_| Instant::now() < capture.entry.deadline)
            .ok_or(CaptureError::ScopeUnavailable)?;
        commit()?;
        let deadline = capture.entry.deadline;
        let handle = capture.handle;
        entries.insert(handle.clone(), capture.entry);
        let scope = Arc::downgrade(&self.0);
        tokio::spawn(async move {
            time::sleep_until(deadline).await;
            if let Some(scope) = scope.upgrade()
                && let Some(entries) = scope
                    .lock()
                    .expect("credential scope lock poisoned")
                    .as_mut()
            {
                entries.remove(&handle);
            }
        });
        Ok(())
    }

    pub fn redaction_values(&self) -> Vec<Zeroizing<String>> {
        let scope = self.0.lock().expect("credential scope lock poisoned");
        let now = Instant::now();
        scope
            .iter()
            .flat_map(HashMap::values)
            .filter(|entry| now < entry.deadline)
            .flat_map(|entry| entry.credential.fields.values())
            .filter_map(ResolvedField::secret)
            .map(|secret| Zeroizing::new(secret.to_owned()))
            .collect()
    }

    fn resolve(&self, references: References) -> Option<BTreeMap<String, ResolvedCredential>> {
        let mut scope = self.0.lock().expect("credential scope lock poisoned");
        let entries = scope.as_mut()?;
        let now = Instant::now();
        references
            .into_iter()
            .map(|(handle, names)| {
                let entry = entries.get(&handle)?;
                if now >= entry.deadline {
                    entries.remove(&handle);
                    return None;
                }
                let credential = &entry.credential;
                Some((
                    handle,
                    ResolvedCredential {
                        name: credential.name.clone(),
                        revision: None,
                        allowed_hosts: credential.allowed_hosts.clone(),
                        allow_in_query: false,
                        require_approval_on_use: false,
                        header_name: credential.header_name.clone(),
                        fields: resolved_fields(&credential.fields, names)?,
                    },
                ))
            })
            .collect()
    }
}

fn resolved_fields(
    fields: &BTreeMap<String, ResolvedField>,
    names: BTreeSet<String>,
) -> Option<BTreeMap<String, ResolvedField>> {
    names
        .into_iter()
        .map(|name| {
            let field = fields.get(&name)?.clone();
            Some((name, field))
        })
        .collect()
}

pub struct OneTimeCapture {
    handle: String,
    entry: Entry,
}

impl OneTimeCapture {
    pub fn prepare(
        request: &Request,
        allowed_hosts: Vec<String>,
        values: BTreeMap<String, SecretValue>,
        submitted: Instant,
    ) -> anyhow::Result<(Self, Fulfillment)> {
        let allowed_hosts = normalize_allowed_hosts(allowed_hosts)?;
        request.validate_capture_fields(&values)?;
        let mut visible = BTreeMap::new();
        let fields = values
            .into_iter()
            .map(|(name, value)| {
                let field = if request.kind.is_secret(&name) {
                    ResolvedField::Ephemeral(value)
                } else {
                    let value = value.into_public();
                    visible.insert(name.clone(), value.clone());
                    ResolvedField::Public(value)
                };
                (name, field)
            })
            .collect();
        let header_name = visible.get("header_name").cloned();
        let handle = format!("{PREFIX}{}", Uuid::new_v4());
        let fulfilled = Fulfillment {
            handle: handle.clone(),
            persistence: Persistence::Ephemeral,
            allowed_hosts: allowed_hosts.clone(),
            fields: visible,
        };
        Ok((
            Self {
                handle,
                entry: Entry {
                    deadline: submitted + TTL,
                    credential: ResolvedCredential {
                        name: request.label.clone(),
                        revision: None,
                        allowed_hosts,
                        allow_in_query: false,
                        require_approval_on_use: false,
                        header_name,
                        fields,
                    },
                },
            },
            fulfilled,
        ))
    }
}

#[derive(Debug)]
pub enum ResolutionError {
    EphemeralUnavailable,
    SavedMissing,
    Protection(ProtectionError),
    Vault,
}

fn is_ephemeral(handle: &str) -> bool {
    handle.starts_with(PREFIX)
}

/// Recheck one-time credential lifetime at the final dispatch gate, without reading values.
pub fn ephemeral_handles_current<'a>(
    scope: Option<&CredentialScope>,
    handles: impl IntoIterator<Item = &'a str>,
) -> bool {
    let mut handles = handles
        .into_iter()
        .filter(|handle| is_ephemeral(handle))
        .peekable();
    if handles.peek().is_none() {
        return true;
    }
    let Some(scope) = scope else {
        return false;
    };
    let scope = scope.0.lock().expect("credential scope lock poisoned");
    let now = Instant::now();
    scope.as_ref().is_some_and(|entries| {
        handles.all(|handle| {
            entries
                .get(handle)
                .is_some_and(|entry| now < entry.deadline)
        })
    })
}

/// Resolve exactly the selected fields. Call again after any approval wait with the same live scope.
pub async fn resolve_credentials(
    vault: &VaultStore,
    scope: Option<&CredentialScope>,
    mut references: References,
) -> Result<BTreeMap<String, ResolvedCredential>, ResolutionError> {
    let ephemeral: References = references
        .extract_if(.., |handle, _| is_ephemeral(handle))
        .collect();
    let mut resolved = if ephemeral.is_empty() {
        BTreeMap::new()
    } else {
        scope
            .and_then(|scope| scope.resolve(ephemeral))
            .ok_or(ResolutionError::EphemeralUnavailable)?
    };
    if !references.is_empty() {
        let saved = vault
            .resolve_saved(references)
            .await
            .map_err(|error| {
                error
                    .downcast_ref::<ProtectionError>()
                    .copied()
                    .map_or(ResolutionError::Vault, ResolutionError::Protection)
            })?
            .ok_or(ResolutionError::SavedMissing)?;
        resolved.extend(saved);
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn one_time_credentials_expire_at_submission_deadline() {
        let submitted = Instant::now();
        time::advance(Duration::from_secs(30)).await;
        let request: Request = serde_json::from_value(serde_json::json!({
            "kind": "api_token", "persistence": "ephemeral", "label": "API token", "reason": "Read reports",
            "allowedHosts": [], "fields": [{"name":"token", "label":"Token", "secret":true}]
        })).unwrap();
        let (capture, fulfilled) = OneTimeCapture::prepare(
            &request,
            vec!["api.example.test".into()],
            BTreeMap::from([(
                "token".into(),
                SecretValue(Zeroizing::new("first-use-token".into())),
            )]),
            submitted,
        )
        .unwrap();
        let scope = CredentialScope::new();
        scope.publish(capture, || Ok(())).unwrap();
        let references =
            || BTreeMap::from([(fulfilled.handle.clone(), BTreeSet::from(["token".into()]))]);
        time::advance(Duration::from_secs(570) - Duration::from_millis(1)).await;
        let in_flight = scope
            .resolve(references())
            .expect("resolves immediately before expiry");
        assert!(CredentialScope::new().resolve(references()).is_none());
        time::advance(Duration::from_millis(1)).await;
        assert!(
            scope.resolve(references()).is_none(),
            "expiry includes the deadline"
        );
        assert_eq!(
            in_flight[&fulfilled.handle].fields["token"].secret(),
            Some("first-use-token")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn one_time_credentials_are_evicted_without_a_lookup_or_close() {
        let scope = CredentialScope::new();
        let deadline = Instant::now() + TTL;
        let capture = |handle: &str| OneTimeCapture {
            handle: handle.into(),
            entry: Entry {
                deadline,
                credential: ResolvedCredential {
                    name: "Idle token".into(),
                    revision: None,
                    allowed_hosts: Vec::new(),
                    allow_in_query: false,
                    require_approval_on_use: false,
                    header_name: None,
                    fields: BTreeMap::from([(
                        "token".into(),
                        ResolvedField::Ephemeral(SecretValue(Zeroizing::new("idle-token".into()))),
                    )]),
                },
            },
        };
        scope.publish(capture("ephemeral:idle"), || Ok(())).unwrap();
        time::sleep_until(deadline + Duration::from_millis(1)).await;
        assert!(
            scope.0.lock().unwrap().as_ref().unwrap().is_empty(),
            "timer drops idle storage"
        );

        let scope = CredentialScope::new();
        scope.close();
        assert!(
            scope
                .publish(capture("ephemeral:closed"), || panic!(
                    "closed scope cannot commit"
                ))
                .is_err()
        );
    }
}
