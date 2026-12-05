//! Durable pairing codes and device credentials, stored as SHA-256 digests.

use anyhow::Result;
use ring::digest::Digest;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;
use subtle::ConstantTimeEq;
use uuid::Uuid;

use super::Store;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Device {
    pub(crate) id: Uuid,
    pub(crate) name: String,
    pub(crate) created_at: u64,
    pub(crate) revoked_at: Option<u64>,
}

pub(super) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS device_pairing_codes (
            digest BLOB PRIMARY KEY NOT NULL,
            name TEXT NOT NULL,
            expires_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS paired_devices (
            id BLOB PRIMARY KEY NOT NULL,
            name TEXT NOT NULL,
            digest BLOB UNIQUE NOT NULL,
            created_at INTEGER NOT NULL,
            revoked_at INTEGER
         );
         CREATE TABLE IF NOT EXISTS paired_device_native_credentials (
            device BLOB PRIMARY KEY NOT NULL REFERENCES paired_devices(id) ON DELETE CASCADE,
            digest BLOB NOT NULL
         );",
    )
}

fn device_id(row: &Row<'_>) -> rusqlite::Result<Uuid> {
    Ok(Uuid::from_bytes(row.get(0)?))
}

impl Store {
    pub(crate) async fn issue_pairing_code(
        &self,
        digest: Digest,
        name: String,
        now: u64,
        expires_at: u64,
    ) -> Result<()> {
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

    pub(crate) async fn exchange_pairing_code(
        &self,
        code: Digest,
        token: Digest,
        native_digest: Option<[u8; 32]>,
        now: u64,
    ) -> Result<Option<Device>> {
        self.run(move |db| {
            let tx = db.connection.transaction()?;
            let Some(name) = tx.query_row(
                "DELETE FROM device_pairing_codes WHERE digest = ?1 AND expires_at > ?2 RETURNING name",
                params![code.as_ref(), now], |row| row.get::<_, String>(0),
            ).optional()? else { return Ok(None) };
            let id = Uuid::new_v4();
            tx.execute(
                "INSERT INTO paired_devices (id, name, digest, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![id.as_bytes(), name, token.as_ref(), now],
            )?;
            if let Some(digest) = native_digest {
                tx.execute(
                    "INSERT INTO paired_device_native_credentials (device, digest) VALUES (?1, ?2)",
                    params![id.as_bytes(), digest.as_slice()],
                )?;
            }
            tx.commit()?;
            Ok(Some(Device { id, name, created_at: now, revoked_at: None }))
        }).await
    }

    pub(crate) async fn authenticate_device(&self, digest: Digest) -> Result<Option<Uuid>> {
        self.run(move |db| {
            Ok(db
                .connection
                .query_row(
                    "SELECT id FROM paired_devices WHERE digest = ?1 AND revoked_at IS NULL",
                    [digest.as_ref()],
                    device_id,
                )
                .optional()?)
        })
        .await
    }

    pub(crate) async fn authenticate_native_credential(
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

    pub(crate) async fn paired_devices(&self) -> Result<Vec<Device>> {
        self.run(|db| paired_devices(&db.connection)).await
    }

    pub(crate) fn desktop_devices(&self) -> Result<Vec<Device>> {
        crate::logging::agent_wait("desktop_devices", || {
            let db = self.0.lock().expect("SQLite connection lock poisoned");
            paired_devices(&db.connection)
        })
    }

    pub(crate) async fn revoke_device(&self, device: Uuid, now: u64) -> Result<bool> {
        self.run(move |db| {
            Ok(db.connection.execute(
                "UPDATE paired_devices SET revoked_at = ?2 WHERE id = ?1 AND revoked_at IS NULL",
                params![device.as_bytes(), now],
            )? != 0)
        })
        .await
    }
}

fn paired_devices(db: &Connection) -> Result<Vec<Device>> {
    let mut statement = db.prepare_cached(
        "SELECT id, name, created_at, revoked_at FROM paired_devices ORDER BY created_at DESC, id",
    )?;
    Ok(statement
        .query_map([], |row| {
            Ok(Device {
                id: device_id(row)?,
                name: row.get(1)?,
                created_at: row.get(2)?,
                revoked_at: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}
