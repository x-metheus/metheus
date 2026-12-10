use std::fmt;

use anyhow::Result;
use rusqlite::Connection;

use super::cipher::FieldCipher;
use super::{KeyUse, ProtectionError};
use crate::store::{Database, Store};

#[derive(Debug)]
struct NeedsKey;

impl fmt::Display for NeedsKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Vault operation needs a key")
    }
}

impl std::error::Error for NeedsKey {}

pub(in crate::store) struct RuntimeKey(Option<Result<FieldCipher, ProtectionError>>);

impl RuntimeKey {
    pub(super) fn cipher(&self) -> Result<&FieldCipher> {
        Ok(self
            .0
            .as_ref()
            .ok_or(NeedsKey)?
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
        allowed_use: KeyUse,
        mut operation: impl FnMut(&mut Database, &RuntimeKey) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (mut operation, result) = self
            .run(move |db| {
                let result = operation(db, &RuntimeKey(None));
                Ok((operation, result))
            })
            .await?;
        if !result.as_ref().is_err_and(|error| error.is::<NeedsKey>()) {
            return result;
        }

        let mut write_guard = None;
        let mut acquire_for = allowed_use;
        if matches!(allowed_use, KeyUse::FirstWrite) {
            // Serialize only writers that need a key, from the emptiness check
            // through commit. A competing writer may have added ciphertext since
            // the first attempt, in which case generation is forbidden.
            write_guard = Some(self.vault_secret_writes.clone().lock_owned().await);
            if self
                .with_connection(|db| Ok(has_secret_values(db)?))
                .await?
            {
                acquire_for = KeyUse::Existing;
            }
        }
        let source = self.vault_key.clone();
        let shutdown = self.shutdown().clone();
        let (write_guard, key) = tokio::task::spawn_blocking(move || {
            anyhow::ensure!(!shutdown.storage_closed(), "daemon_shutting_down");
            let cipher = source
                .acquire(acquire_for)
                .and_then(|key| FieldCipher::new(&key));
            Ok::<_, anyhow::Error>((write_guard, RuntimeKey(Some(cipher))))
        })
        .await??;
        self.run(move |db| {
            let _write_guard = write_guard;
            operation(db, &key)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    use serde_json::json;
    use tokio::sync::oneshot;

    use super::*;
    use crate::store::schema::open_in_memory;
    use crate::store::vault::key::{KeySource, MasterKey};
    use crate::store::vault::{Input, VaultStore};

    #[tokio::test]
    async fn slow_first_key_load_leaves_storage_free_and_next_writer_uses_existing_key() {
        let limit = Duration::from_secs(5);
        let (started, first_load) = oneshot::channel();
        let started = Mutex::new(Some(started));
        let (resume, blocked) = mpsc::channel();
        let blocked = Mutex::new(blocked);
        let (observed, loads) = mpsc::channel();
        let key = KeySource::Test(Arc::new(move |purpose| {
            observed.send(purpose).unwrap();
            if let Some(started) = started.lock().unwrap().take() {
                started.send(()).unwrap();
                blocked.lock().unwrap().recv_timeout(limit).unwrap();
            }
            Ok(MasterKey::new([0x51; 32]))
        }));
        let store = Store::recover_on_startup(open_in_memory().unwrap(), key).unwrap();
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
        let competing_store = store.clone();
        let (attempted, second_attempt) = oneshot::channel();
        let second = tokio::spawn(async move {
            let mut attempted = Some(attempted);
            let input = input();
            competing_store
                .run_with_vault_key(KeyUse::FirstWrite, move |db, key| {
                    let tx = db.connection.transaction()?;
                    let saved = VaultStore::create_in(&tx, key, &input);
                    if let Some(attempted) = attempted.take() {
                        assert!(saved.as_ref().is_err_and(|error| error.is::<NeedsKey>()));
                        attempted.send(()).unwrap();
                    }
                    let saved = saved?;
                    tx.commit()?;
                    Ok(saved)
                })
                .await
        });
        tokio::time::timeout(limit, second_attempt)
            .await
            .unwrap()
            .unwrap();
        // This reads the same Store connection while key acquisition is parked.
        tokio::time::timeout(limit, store.settings())
            .await
            .unwrap()
            .unwrap();
        resume.send(()).unwrap();
        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();
        assert!(matches!(loads.try_recv().unwrap(), KeyUse::Existing));
        assert_eq!(store.vault().list().await.unwrap().len(), 2);
    }
}
