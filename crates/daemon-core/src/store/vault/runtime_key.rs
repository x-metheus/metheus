use std::fmt;

use anyhow::Result;
use rusqlite::Connection;

use super::cipher::FieldCipher;
use super::{KeyUse, ProtectionError};
use crate::store::{Database, Store};

struct NeedsKey(KeyUse);

impl fmt::Debug for NeedsKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl fmt::Display for NeedsKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Vault operation needs a key")
    }
}

impl std::error::Error for NeedsKey {}

pub(in crate::store) struct RuntimeKey(Option<Result<FieldCipher, ProtectionError>>);

impl RuntimeKey {
    pub(super) fn cipher(&self, purpose: KeyUse) -> Result<&FieldCipher> {
        Ok(self
            .0
            .as_ref()
            .ok_or(NeedsKey(purpose))?
            .as_ref()
            .map_err(|error| *error)?)
    }
}

fn has_secret_values(db: &Connection) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS (SELECT 1 FROM vault_fields WHERE secret_ciphertext IS NOT NULL)",
        [],
        |row| row.get(0),
    )
}

impl Store {
    /// Run the operation with a fresh key only if needed. An operation requesting
    /// the key must return the error before committing or changing in-memory state.
    pub(in crate::store) async fn run_with_vault_key<T: Send + 'static>(
        &self,
        mut operation: impl FnMut(&mut Database, &RuntimeKey) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (mut operation, result) = self
            .run(move |db| {
                let result = operation(db, &RuntimeKey(None));
                Ok((operation, result))
            })
            .await?;
        let Some(&NeedsKey(purpose)) = result.as_ref().err().and_then(|error| error.downcast_ref())
        else {
            return result;
        };

        let source = self.vault_key.clone();
        let db = self.db.clone();
        let shutdown = self.shutdown().clone();
        let key = tokio::task::spawn_blocking(move || {
            let purpose = if matches!(purpose, KeyUse::FirstWrite) {
                // Check immediately before acquisition. Concurrent first writes
                // share the key published by the source's no-replace creation.
                let db = db.checkout()?;
                if has_secret_values(&db.connection)? {
                    KeyUse::Existing
                } else {
                    KeyUse::FirstWrite
                }
            } else {
                KeyUse::Existing
            };
            anyhow::ensure!(!shutdown.storage_closed(), "daemon_shutting_down");
            let cipher = source
                .acquire(purpose)
                .and_then(|key| FieldCipher::new(&key));
            Ok::<_, anyhow::Error>(RuntimeKey(Some(cipher)))
        })
        .await??;
        // Replay against current state. Writes authenticate any existing values
        // against the acquired key within the same transaction as their changes.
        self.run(move |db| operation(db, &key)).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    use serde_json::json;
    use tokio::sync::oneshot;

    use super::*;
    use crate::store::schema::{open_in_memory, open_knowledge_in_memory};
    use crate::store::vault::Input;
    use crate::store::vault::key::{KeySource, MasterKey};

    #[tokio::test]
    async fn clearing_an_empty_secret_and_deleting_its_credential_need_no_key() {
        let source = KeySource::Test(Arc::new(|_| {
            panic!("empty secret must not open the key source")
        }));
        let store = Store::recover_on_startup(
            open_in_memory().unwrap(),
            open_knowledge_in_memory().unwrap(),
            source,
        )
        .unwrap();
        let vault = store.vault();
        let saved = vault
            .create(
                serde_json::from_value(json!({
                    "kind": "custom", "name": "fixture", "fields": [{"name": "secret"}],
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        for value in [json!(null), json!("")] {
            let cleared = vault
                .update(
                    saved.handle.clone(),
                    serde_json::from_value(json!({
                        "fields": [{"name": "secret", "value": value}],
                    }))
                    .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(cleared.fields[0].has_value, Some(false));
        }
        vault.delete(saved.handle).await.unwrap();
        assert!(vault.list().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn slow_first_key_load_allows_a_competing_commit_and_checks_the_winning_key() {
        let limit = Duration::from_secs(5);
        let (started, first_load) = oneshot::channel();
        let started = Mutex::new(Some(started));
        let (resume, blocked) = mpsc::channel();
        let blocked = Mutex::new(blocked);
        let (observed, loads) = mpsc::channel();
        let key = KeySource::Test(Arc::new(move |purpose| {
            observed.send(purpose).unwrap();
            let started = started.lock().unwrap().take();
            if let Some(started) = started {
                started.send(()).unwrap();
                blocked.lock().unwrap().recv_timeout(limit).unwrap();
                // Simulate a source returning stale key material only to this writer.
                return Ok(MasterKey::new([0x51; 32]));
            }
            if matches!(purpose, KeyUse::Existing) {
                return Err(ProtectionError::KeyUnavailable);
            }
            Ok(MasterKey::new([0x52; 32]))
        }));
        let store = Store::recover_on_startup(
            open_in_memory().unwrap(),
            open_knowledge_in_memory().unwrap(),
            key,
        )
        .unwrap();
        let input = || -> Input {
            serde_json::from_value(json!({
                "kind": "custom", "name": "fixture",
                "fields": [{"name": "secret", "value": "fixture value"}],
            }))
            .unwrap()
        };
        let vault = store.vault();
        let first = tokio::spawn(async move { vault.create(input()).await });
        tokio::time::timeout(limit, first_load)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(loads.try_recv().unwrap(), KeyUse::FirstWrite));
        let vault = store.vault();
        let settings = tokio::time::timeout(limit, store.settings()).await;
        let second = tokio::time::timeout(limit, vault.create(input())).await;
        resume.send(()).unwrap();
        settings.unwrap().unwrap();
        second
            .expect("another write can commit during key I/O")
            .unwrap();
        assert!(matches!(loads.try_recv().unwrap(), KeyUse::FirstWrite));
        assert!(matches!(
            first
                .await
                .unwrap()
                .err()
                .unwrap()
                .downcast_ref::<ProtectionError>(),
            Some(ProtectionError::CiphertextUnreadable)
        ));

        let missing_key = vault.create(input()).await.err().unwrap();
        assert!(matches!(
            missing_key.downcast_ref::<ProtectionError>(),
            Some(ProtectionError::KeyUnavailable)
        ));
        assert!(matches!(loads.try_recv().unwrap(), KeyUse::Existing));
        assert_eq!(vault.list().await.unwrap().len(), 1);
    }
}
