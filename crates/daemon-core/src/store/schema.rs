//! SQLite schema migrations and compatibility checks for the Agent Daemon.

use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{error, fmt};

use ring::rand::{SecureRandom, SystemRandom};
use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};
use zeroize::Zeroizing;

mod backup;
pub(crate) use backup::BackupOperation;
pub use backup::discard_upgrade_backup;
#[cfg(test)]
mod tests;

// "MTH2" distinguishes this baseline from the old MTHS version sequence.
const METHEUS_APP_ID: i32 = 0x4D54_4832;
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
#[derive(Clone, Copy)]
struct Migration {
    // SQL scripts and Rust hooks run in the supplied transaction. Only the runner
    // manages transactions and sets user_version, application_id, and foreign_keys.
    apply: fn(&Transaction<'_>) -> anyhow::Result<()>,
    disable_foreign_keys: bool,
}

// Entry n advances the schema to version n + 1. Append new steps here.
const MIGRATIONS: &[Migration] = &[
    Migration {
        apply: |tx| {
            tx.execute_batch(include_str!("schema/v1.sql"))?;
            let mut key = Zeroizing::new([0_u8; 32]);
            SystemRandom::new()
                .fill(&mut *key)
                .map_err(|_| anyhow::anyhow!("generate recovery fingerprint key"))?;
            tx.execute(
                "INSERT INTO recovery_fingerprint_key VALUES (1, ?1)",
                [&key[..]],
            )?;
            Ok(())
        },
        disable_foreign_keys: false,
    },
    Migration {
        apply: |tx| {
            tx.execute_batch(
                "CREATE VIRTUAL TABLE recall_fts USING fts5(
                    tokens,
                    tokenize = 'unicode61 remove_diacritics 2 tokenchars ''_'''
                );",
            )?;
            let mut select =
                tx.prepare("SELECT id, text FROM conversation_messages ORDER BY id")?;
            let rows: Vec<(i64, String)> = select
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            drop(select);
            let mut insert =
                tx.prepare("INSERT INTO recall_fts (rowid, tokens) VALUES (?1, ?2)")?;
            for (id, text) in rows {
                let tokens = crate::lexical::tokenize_for_fts(&text);
                insert.execute(rusqlite::params![id, tokens])?;
            }
            Ok(())
        },
        disable_foreign_keys: false,
    },
    Migration {
        apply: |tx| {
            tx.execute_batch(
                "ALTER TABLE conversation_work
             ADD COLUMN awaiting_first_dispatch INTEGER NOT NULL DEFAULT 0
             CHECK (awaiting_first_dispatch IN (0, 1));
             CREATE INDEX conversation_work_pending_dispatch ON conversation_work(message_id)
             WHERE awaiting_first_dispatch = 1;",
            )?;
            Ok(())
        },
        disable_foreign_keys: false,
    },
];

#[derive(Debug)]
pub enum OpenError {
    SchemaTooNew {
        found_version: i32,
        supported_version: i32,
    },
    SchemaUnversioned {
        application_id: i32,
        found_version: i32,
    },
    BackupFailed(anyhow::Error),
    BackupPermissionsFailed(anyhow::Error),
    MigrationFailed {
        from: i32,
        to: i32,
        backup_path: Option<PathBuf>,
        cause: anyhow::Error,
    },
    OpenFailed(anyhow::Error),
}

impl OpenError {
    /// Stable diagnostic code for daemon startup logs.
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::SchemaTooNew { .. } => "database_schema_too_new",
            Self::SchemaUnversioned { .. } => "database_schema_unversioned",
            Self::BackupFailed(_) => "database_backup_failed",
            Self::BackupPermissionsFailed(_) => "daemon_directory_permissions_failed",
            Self::MigrationFailed { .. } => "database_migration_failed",
            Self::OpenFailed(_) => "database_open_failed",
        }
    }
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SchemaTooNew {
                found_version,
                supported_version,
            } => write!(
                f,
                "database schema version {found_version} exceeds supported version {supported_version}"
            ),
            Self::SchemaUnversioned {
                application_id,
                found_version,
            } => write!(
                f,
                "unsupported database marker and version (application_id={application_id}, user_version={found_version})"
            ),
            Self::BackupFailed(_) => f.write_str("failed to back up the database before migration"),
            Self::BackupPermissionsFailed(_) => f.write_str("failed to tighten backup permissions"),
            Self::MigrationFailed {
                from,
                to,
                backup_path,
                ..
            } => {
                write!(f, "database migration from version {from} to {to} failed")?;
                if let Some(path) = backup_path {
                    write!(f, " (preserved backup at {})", path.display())?;
                }
                Ok(())
            }
            Self::OpenFailed(_) => f.write_str("failed to open the database"),
        }
    }
}

impl error::Error for OpenError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::MigrationFailed { cause, .. }
            | Self::BackupFailed(cause)
            | Self::BackupPermissionsFailed(cause)
            | Self::OpenFailed(cause) => Some(cause.as_ref()),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for OpenError {
    fn from(cause: rusqlite::Error) -> Self {
        Self::OpenFailed(cause.into())
    }
}

/// Open an existing database file and return a connection at the current schema version.
///
/// # Errors
/// Returns [`OpenError`] if the database cannot be opened, initialized, or used by this daemon.
pub fn open(path: &Path) -> Result<Connection, OpenError> {
    let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    initialize(&mut db, Some(path), MIGRATIONS)?;
    Ok(db)
}

#[cfg(test)]
pub(super) fn open_in_memory() -> Result<Connection, OpenError> {
    let mut db = Connection::open_in_memory()?;
    initialize(&mut db, None, MIGRATIONS)?;
    Ok(db)
}

fn initialize(
    db: &mut Connection,
    path: Option<&Path>,
    migrations: &[Migration],
) -> Result<(), OpenError> {
    db.pragma_update(None, "secure_delete", true)?;
    let current_version =
        i32::try_from(migrations.len()).expect("migration count fits user_version");
    db.busy_timeout(BUSY_TIMEOUT)?;
    db.pragma_update(None, "foreign_keys", true)?;
    db.pragma_update(None, "synchronous", "FULL")?;

    // Read through SQLite so that committed changes in a WAL are visible.
    let application_id = db.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let found_version = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let refusal = match (application_id, found_version) {
        (METHEUS_APP_ID, found_version) if found_version > current_version => {
            Some(OpenError::SchemaTooNew {
                found_version,
                supported_version: current_version,
            })
        }
        (METHEUS_APP_ID, 1..) => None,
        (0, 0) if schema_is_empty(db)? => None,
        _ => Some(OpenError::SchemaUnversioned {
            application_id,
            found_version,
        }),
    };
    if let Some(error) = refusal {
        // Closing the last connection must not checkpoint a rejected database's WAL.
        db.set_db_config(
            rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
            true,
        )?;
        return Err(error);
    }

    let backup_path = match path {
        Some(path) if 0 < found_version && found_version < current_version => {
            backup::create(db, path).map_err(OpenError::BackupFailed)?
        }
        Some(path) => {
            backup::tighten_existing_permissions(path)
                .map_err(OpenError::BackupPermissionsFailed)?;
            None
        }
        None => None,
    };

    let completed =
        usize::try_from(found_version).expect("validated schema version is nonnegative");
    let pending = &migrations[completed..];
    if pending.is_empty() {
        return Ok(());
    }
    migrate(db, pending, found_version, current_version, backup_path)
}

fn migrate(
    db: &mut Connection,
    pending: &[Migration],
    found_version: i32,
    current_version: i32,
    mut backup_path: Option<PathBuf>,
) -> Result<(), OpenError> {
    let disable_foreign_keys = pending.iter().any(|step| step.disable_foreign_keys);
    let mut to = found_version + 1;
    let result = (|| -> anyhow::Result<()> {
        // SQLite ignores changes to foreign_keys while a transaction is active.
        if disable_foreign_keys {
            db.pragma_update(None, "foreign_keys", false)?;
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (version, step) in (to..=current_version).zip(pending) {
            to = version;
            (step.apply)(&tx)?;
        }
        if disable_foreign_keys {
            let has_violation = tx.prepare("PRAGMA foreign_key_check")?.exists([])?;
            anyhow::ensure!(!has_violation, "foreign key check found a violation");
        }
        if found_version == 0 {
            tx.pragma_update(None, "application_id", METHEUS_APP_ID)?;
        }
        tx.pragma_update(None, "user_version", current_version)?;
        tx.commit()?;
        Ok(())
    })();
    let restore = disable_foreign_keys.then(|| db.pragma_update(None, "foreign_keys", true));
    if let Err(cause) = result {
        // Transaction::drop ignores rollback errors. Confirm the transaction ended
        // and the original version is visible before discarding the snapshot.
        if let Some(path) = &backup_path
            && db.is_autocommit()
            && db
                .pragma_query_value(None, "user_version", |row| row.get::<_, i32>(0))
                .ok()
                == Some(found_version)
            && backup::remove(path)
        {
            backup_path = None;
        }
        return Err(OpenError::MigrationFailed {
            from: to - 1,
            to,
            backup_path,
            cause,
        });
    }
    restore.transpose()?;
    Ok(())
}

fn schema_is_empty(db: &Connection) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM sqlite_schema)",
        [],
        |row| row.get(0),
    )
}
