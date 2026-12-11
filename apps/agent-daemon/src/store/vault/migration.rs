use anyhow::Result;
use rusqlite::{Connection, Transaction, params};

use super::cipher::FieldCipher;
use super::key::KeyUse;
use super::{KeySource, ProtectionError};

/// Acquire the migration key before opening a write transaction. Startup holds the Daemon Home
/// lock, and the Store is unavailable until migration completes.
pub(in crate::store) fn load_legacy_cipher(
    db: &Connection,
    source: &KeySource,
) -> Result<Option<FieldCipher>> {
    let populated: bool = db.query_row(
        "SELECT EXISTS (SELECT 1 FROM vault_fields WHERE secret_value IS NOT NULL)",
        [],
        |row| row.get(0),
    )?;
    populated
        .then(|| FieldCipher::new(&source.acquire(KeyUse::FirstWrite)?))
        .transpose()
        .map_err(Into::into)
}

/// Convert populated development fixtures before the migration transaction advances user_version.
pub(in crate::store) fn encrypt_legacy_values(
    tx: &Transaction<'_>,
    cipher: Option<&FieldCipher>,
) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE vault_fields_encrypted (
            handle TEXT NOT NULL REFERENCES vault_credentials(handle) ON DELETE CASCADE,
            name TEXT NOT NULL,
            label TEXT NOT NULL,
            secret INTEGER NOT NULL,
            public_value TEXT,
            secret_ciphertext BLOB,
            PRIMARY KEY (handle, name),
            CHECK ((secret = 0 AND secret_ciphertext IS NULL) OR (secret = 1 AND public_value IS NULL)),
            CHECK (secret_ciphertext IS NULL OR typeof(secret_ciphertext) = 'blob')
        );
        INSERT INTO vault_fields_encrypted (handle, name, label, secret, public_value)
            SELECT handle, name, label, secret, public_value FROM vault_fields;",
    )?;
    {
        let mut fields = tx.prepare(
            "SELECT handle, name, secret_value FROM vault_fields WHERE secret_value IS NOT NULL",
        )?;
        let mut rows = fields.query([])?;
        let mut update = tx.prepare(
            "UPDATE vault_fields_encrypted SET secret_ciphertext = ?3 WHERE handle = ?1 AND name = ?2",
        )?;
        while let Some(row) = rows.next()? {
            // An unexpected legacy value after an empty preflight must roll back the upgrade.
            let cipher = cipher.ok_or(ProtectionError::KeyUnavailable)?;
            let handle_ref = row.get_ref(0)?;
            let handle = handle_ref.as_str()?;
            let name_ref = row.get_ref(1)?;
            let name = name_ref.as_str()?;
            let value_ref = row.get_ref(2)?;
            let ciphertext = cipher.seal(handle, name, value_ref.as_str()?)?;
            update.execute(params![handle, name, ciphertext])?;
        }
    }
    // A WAL can contain committed plaintext frames even if the legacy values
    // have since been deleted. Record the pending truncation in the migration
    // transaction so a crash cannot leave v8 with no indication to retry it.
    let journal: String = tx.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
    if journal == "wal" {
        tx.execute_batch("CREATE TABLE vault_legacy_wal_pending (unused INTEGER)")?;
    }
    // Remove the legacy table's plaintext from its old pages before committing.
    let secure_delete = tx.pragma_query_value(None, "secure_delete", |row| row.get::<_, i32>(0))?;
    tx.pragma_update(None, "secure_delete", true)?;
    let migrated = tx.execute_batch(
        "DROP TABLE vault_fields;
         ALTER TABLE vault_fields_encrypted RENAME TO vault_fields;",
    );
    let restored = tx.pragma_update(None, "secure_delete", secure_delete);
    migrated.and(restored).map_err(anyhow::Error::from)
}

pub(in crate::store) fn finish_legacy_wal_cleanup(db: &Connection) -> Result<()> {
    let pending: bool = db.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'vault_legacy_wal_pending')",
        [],
        |row| row.get(0),
    )?;
    if pending {
        // SQLite reports a busy checkpoint through the result row, even when
        // the statement succeeds. Keep the marker and retry on the next start.
        let busy: bool = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
        anyhow::ensure!(!busy, "legacy Vault WAL checkpoint is busy");
        db.execute_batch("DROP TABLE vault_legacy_wal_pending")?;
    }
    Ok(())
}
