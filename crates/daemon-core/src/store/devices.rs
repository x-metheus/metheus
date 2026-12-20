//! Durable pairing codes and device credentials, stored as SHA-256 digests.

use std::sync::Arc;

use anyhow::Result;
use ring::digest::Digest;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;
use subtle::ConstantTimeEq;
use uuid::Uuid;

use super::Store;

#[derive(Clone, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename = "PairedDevice", rename_all = "camelCase")]
pub struct Device {
    pub id: Uuid,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accessible_scope: Option<String>,
    #[cfg_attr(feature = "specta", specta(type = specta_typescript::Number))]
    pub(crate) created_at: u64,
    #[cfg_attr(feature = "specta", specta(type = Option<specta_typescript::Number>))]
    pub revoked_at: Option<u64>,
}

fn device_id(row: &Row<'_>) -> rusqlite::Result<Uuid> {
    Ok(Uuid::from_bytes(row.get(0)?))
}

impl Store {
    pub async fn issue_pairing_code(
        &self,
        digest: Digest,
        name: String,
        now: u64,
        expires_at: u64,
    ) -> Result<()> {
        anyhow::ensure!(
            !crate::execution_target::is_reserved_target_name(&name),
            "The device target name is reserved"
        );
        self.run(move |db| {
            let tx = db.connection.transaction()?;
            tx.execute(
                "DELETE FROM device_pairing_codes WHERE expires_at <= ?1",
                [now],
            )?;
            tx.execute(
                "INSERT INTO device_pairing_codes (digest, name, expires_at) VALUES (?1, ?2, ?3)",
                params![digest.as_ref(), name, expires_at],
            )?;
            Ok(tx.commit()?)
        })
        .await
    }

    pub async fn exchange_pairing_code(
        &self,
        code: Digest,
        token: Digest,
        native_digest: Option<[u8; 32]>,
        now: u64,
    ) -> Result<Option<Device>> {
        self.exchange_pairing_code_for_target(code, token, native_digest, now, None)
            .await
    }

    pub async fn exchange_pairing_code_for_target(
        &self,
        code: Digest,
        token: Digest,
        native_digest: Option<[u8; 32]>,
        now: u64,
        target: Option<Uuid>,
    ) -> Result<Option<Device>> {
        let devices = self.desktop_devices.clone();
        self.run(move |db| {
            let tx = db.connection.transaction()?;
            let Some(name) = tx.query_row(
                "DELETE FROM device_pairing_codes WHERE digest = ?1 AND expires_at > ?2 RETURNING name",
                params![code.as_ref(), now], |row| row.get::<_, String>(0),
            ).optional()? else { return Ok(None) };
            if crate::execution_target::is_reserved_target_name(&name) {
                tx.commit()?;
                return Ok(None);
            }
            let id = if let Some(target) = target {
                let existing: Option<(Uuid, String, u64)> = tx
                    .query_row(
                        "SELECT id, name, created_at FROM paired_devices WHERE id = ?1 AND revoked_at IS NULL",
                        [target.as_bytes()],
                        |row| Ok((Uuid::from_bytes(row.get(0)?), row.get(1)?, row.get(2)?)),
                    )
                    .optional()?;
                if let Some((id, existing_name, created_at)) = existing {
                    tx.execute(
                        "INSERT INTO paired_device_credentials (device, digest, created_at) VALUES (?1, ?2, ?3)",
                        params![id.as_bytes(), token.as_ref(), now],
                    )?;
                    if let Some(digest) = native_digest {
                        tx.execute(
                            "INSERT OR REPLACE INTO paired_device_native_credentials (device, digest) VALUES (?1, ?2)",
                            params![id.as_bytes(), digest.as_slice()],
                        )?;
                    }
                    publish_devices(tx, &devices)?;
                    return Ok(Some(Device {
                        id,
                        name: existing_name,
                        account: None,
                        accessible_scope: None,
                        created_at,
                        revoked_at: None,
                    }));
                }
                target
            } else {
                Uuid::new_v4()
            };
            insert_paired_device(&tx, id, &name, &token, now, native_digest)?;
            publish_devices(tx, &devices)?;
            Ok(Some(Device { id, name, account: None, accessible_scope: None, created_at: now, revoked_at: None }))
        }).await
    }

    pub async fn authenticate_device(&self, digest: Digest) -> Result<Option<Uuid>> {
        self.run(move |db| authenticated_device(&db.connection, digest))
            .await
    }

    pub async fn device_operations_enabled(&self, device: Uuid) -> Result<bool> {
        self.run(move |db| {
            Ok(db
                .connection
                .query_row(
                    "SELECT operations_enabled FROM target_device_settings WHERE device = ?1",
                    [device.as_bytes()],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?
                .is_none_or(|enabled| enabled != 0))
        })
        .await
    }

    pub async fn set_device_operations_enabled(&self, device: Uuid, enabled: bool) -> Result<()> {
        self.run(move |db| {
            db.connection.execute(
                "INSERT INTO target_device_settings (device, operations_enabled)
                 VALUES (?1, ?2)
                 ON CONFLICT(device) DO UPDATE SET operations_enabled = excluded.operations_enabled",
                params![device.as_bytes(), enabled as i64],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn update_device_disclosure(
        &self,
        device: Uuid,
        account: Option<String>,
        accessible_scope: Option<String>,
    ) -> Result<()> {
        self.run(move |db| {
            db.connection.execute(
                "INSERT INTO target_device_settings (device, account, accessible_scope)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(device) DO UPDATE SET account = excluded.account,
                     accessible_scope = excluded.accessible_scope",
                params![device.as_bytes(), account, accessible_scope],
            )?;
            Ok(())
        })
        .await
    }

    /// Lets frozen update routes authenticate until the HTTP listener closes during a drain.
    pub async fn authenticate_update_device(&self, digest: Digest) -> Result<Option<Uuid>> {
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || {
            let db = db.checkout()?;
            authenticated_device(&db.connection, digest)
        })
        .await?
    }

    pub async fn authenticate_native_credential(
        &self,
        device: Uuid,
        digest: Digest,
    ) -> Result<bool> {
        self.run(move |db| {
            let expected: Option<[u8; 32]> = db
                .connection
                .query_row(
                    "SELECT native.digest FROM paired_device_native_credentials native
                 JOIN paired_devices device ON device.id = native.device
                 WHERE device.id = ?1 AND device.revoked_at IS NULL",
                    [device.as_bytes()],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(expected
                .is_some_and(|expected| bool::from(expected.as_slice().ct_eq(digest.as_ref()))))
        })
        .await
    }

    pub async fn paired_devices(&self) -> Result<Vec<Device>> {
        self.run(|db| paired_devices(&db.connection)).await
    }

    /// Committed pairing metadata only. Session presence must be checked live.
    pub fn desktop_device_snapshot(&self) -> Arc<[Device]> {
        Arc::clone(&self.desktop_devices.borrow())
    }

    pub fn desktop_devices(&self) -> Result<Vec<Device>> {
        Ok(self.desktop_device_snapshot().to_vec())
    }

    pub async fn revoke_device(&self, device: Uuid, now: u64) -> Result<bool> {
        let devices = self.desktop_devices.clone();
        self.run(move |db| {
            let tx = db.connection.transaction()?;
            if tx.execute(
                "UPDATE paired_devices SET revoked_at = ?2 WHERE id = ?1 AND revoked_at IS NULL",
                params![device.as_bytes(), now],
            )? == 0
            {
                return Ok(false);
            }
            publish_devices(tx, &devices)?;
            Ok(true)
        })
        .await
    }
}

fn authenticated_device(db: &Connection, digest: Digest) -> Result<Option<Uuid>> {
    Ok(db
        .query_row(
            "SELECT device.id FROM paired_devices device
             LEFT JOIN paired_device_credentials credential ON credential.device = device.id
             WHERE device.revoked_at IS NULL AND (device.digest = ?1 OR credential.digest = ?1)
             LIMIT 1",
            [digest.as_ref()],
            device_id,
        )
        .optional()?)
}

fn insert_paired_device(
    tx: &rusqlite::Transaction<'_>,
    id: Uuid,
    name: &str,
    token: &Digest,
    now: u64,
    native_digest: Option<[u8; 32]>,
) -> Result<()> {
    tx.execute(
        "INSERT INTO paired_devices (id, name, digest, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![id.as_bytes(), name, token.as_ref(), now],
    )?;
    tx.execute(
        "INSERT INTO paired_device_credentials (device, digest, created_at) VALUES (?1, ?2, ?3)",
        params![id.as_bytes(), token.as_ref(), now],
    )?;
    if let Some(digest) = native_digest {
        tx.execute(
            "INSERT INTO paired_device_native_credentials (device, digest) VALUES (?1, ?2)",
            params![id.as_bytes(), digest.as_slice()],
        )?;
    }
    Ok(())
}

// Read inside the transaction so a failed snapshot cannot leave a committed
// revocation unpublished. Publish before the next Store operation can start.
fn publish_devices(
    tx: rusqlite::Transaction<'_>,
    devices: &tokio::sync::watch::Sender<Arc<[Device]>>,
) -> Result<()> {
    let snapshot = paired_devices(&tx)?.into();
    tx.commit()?;
    devices.send_replace(snapshot);
    Ok(())
}

pub(super) fn paired_devices(db: &Connection) -> Result<Vec<Device>> {
    let mut statement = db.prepare_cached(
        "SELECT device.id, device.name, device.created_at, device.revoked_at,
                settings.account, settings.accessible_scope
         FROM paired_devices device
         LEFT JOIN target_device_settings settings ON settings.device = device.id
         ORDER BY device.created_at DESC, device.id",
    )?;
    Ok(statement
        .query_map([], |row| {
            Ok(Device {
                id: device_id(row)?,
                name: row.get(1)?,
                account: row.get(4)?,
                accessible_scope: row.get(5)?,
                created_at: row.get(2)?,
                revoked_at: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::digest::{SHA256, digest};
    use std::time::Duration;

    #[tokio::test]
    async fn reserved_target_names_cannot_be_issued_for_pairing() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        for name in ["host", "bot-computer", "bot_computer"] {
            let error = store
                .issue_pairing_code(digest(&SHA256, name.as_bytes()), name.into(), 1, 10)
                .await
                .unwrap_err();
            assert!(error.to_string().contains("reserved"));
        }
    }

    #[tokio::test]
    async fn a_pairing_code_issued_before_host_was_reserved_cannot_create_a_device() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let code = digest(&SHA256, b"pair");
        store.with_connection(move |db| {
            db.execute("INSERT INTO device_pairing_codes (digest, name, expires_at) VALUES (?1, 'Host', 10)", [code.as_ref()])?;
            Ok(())
        }).await.unwrap();
        assert!(
            store
                .exchange_pairing_code(code, digest(&SHA256, b"device"), None, 2)
                .await
                .unwrap()
                .is_none()
        );
        assert!(store.paired_devices().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn desktop_devices_survive_restart_and_revocation_without_waiting_for_sqlite() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let code = digest(&SHA256, b"pair");
        let token = digest(&SHA256, b"device");
        store
            .issue_pairing_code(code, "Desk".into(), 1, 10)
            .await
            .unwrap();
        let device = store
            .exchange_pairing_code(code, token, None, 2)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(store.desktop_devices().unwrap()[0].id, device.id);
        drop(store);
        let store = Store::open(file.path()).unwrap();
        let (busy, started) = tokio::sync::oneshot::channel();
        let (release, resume) = std::sync::mpsc::channel();
        let worker = store.clone();
        let transaction = tokio::spawn(async move {
            worker
                .with_connection(move |db| {
                    let tx = db.transaction()?;
                    tx.execute("UPDATE paired_devices SET name = 'Uncommitted'", [])?;
                    busy.send(()).unwrap();
                    resume.recv()?;
                    Ok(tx.rollback()?)
                })
                .await
        });
        started.await.unwrap();
        let reader = store.clone();
        let read = tokio::task::spawn_blocking(move || reader.desktop_devices());
        let snapshot = tokio::time::timeout(Duration::from_secs(1), read).await;
        release.send(()).unwrap();
        transaction.await.unwrap().unwrap();
        let devices = snapshot.expect("Agent waited for SQLite").unwrap().unwrap();
        assert_eq!(devices[0].id, device.id);
        assert_eq!(devices[0].name, "Desk");
        assert!(store.revoke_device(device.id, 3).await.unwrap());
        assert_eq!(store.desktop_devices().unwrap()[0].revoked_at, Some(3));
        assert!(store.authenticate_device(token).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn local_pairing_reuses_the_target_identity_but_keeps_client_credentials_separate() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let target = Uuid::from_u128(0x55);
        let first_code = digest(&SHA256, b"first-code");
        let first_token = digest(&SHA256, b"first-token");
        store
            .issue_pairing_code(first_code, "This computer".into(), 1, 10)
            .await
            .unwrap();
        let first = store
            .exchange_pairing_code_for_target(first_code, first_token, None, 2, Some(target))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.id, target);

        let second_code = digest(&SHA256, b"second-code");
        let second_token = digest(&SHA256, b"second-token");
        store
            .issue_pairing_code(second_code, "This computer".into(), 3, 10)
            .await
            .unwrap();
        let second = store
            .exchange_pairing_code_for_target(second_code, second_token, None, 4, Some(target))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.id, target);
        assert_eq!(
            store.authenticate_device(first_token).await.unwrap(),
            Some(target)
        );
        assert_eq!(
            store.authenticate_device(second_token).await.unwrap(),
            Some(target)
        );
        assert_eq!(store.paired_devices().await.unwrap().len(), 1);
    }
}
