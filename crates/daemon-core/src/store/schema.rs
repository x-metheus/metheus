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

// MTH3 starts a new sequence. MTH2 files predate the dual-database ownership model.
const METHEUS_APP_ID: i32 = 0x4D54_4833;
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
        apply: |tx| Ok(tx.execute_batch(include_str!("schema/v2.sql"))?),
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
    Migration {
        apply: |tx| {
            tx.execute_batch(
                "CREATE TABLE paired_device_credentials (
                     device BLOB NOT NULL REFERENCES paired_devices(id) ON DELETE CASCADE,
                     digest BLOB UNIQUE NOT NULL,
                     created_at INTEGER NOT NULL,
                     PRIMARY KEY (device, digest)
                 );
                 INSERT INTO paired_device_credentials (device, digest, created_at)
                 SELECT id, digest, created_at FROM paired_devices;
                 CREATE TABLE target_device_settings (
                     device BLOB PRIMARY KEY NOT NULL CHECK (length(device) = 16),
                     operations_enabled INTEGER NOT NULL DEFAULT 1 CHECK (operations_enabled IN (0, 1)),
                     account TEXT,
                     accessible_scope TEXT
                 ) STRICT;",
            )?;
            Ok(())
        },
        disable_foreign_keys: false,
    },
    Migration {
        apply: |tx| Ok(tx.execute_batch(include_str!("schema/v5.sql"))?),
        disable_foreign_keys: false,
    },
];

const KNOWLEDGE_MIGRATIONS: &[Migration] = &[
    Migration {
        apply: |tx| Ok(tx.execute_batch(include_str!("schema/knowledge_v1.sql"))?),
        disable_foreign_keys: false,
    },
    Migration {
        apply: |tx| Ok(tx.execute_batch(include_str!("schema/knowledge_v2.sql"))?),
        disable_foreign_keys: false,
    },
    Migration {
        apply: |tx| Ok(tx.execute_batch(include_str!("schema/knowledge_v3.sql"))?),
        disable_foreign_keys: false,
    },
    Migration {
        apply: |tx| Ok(tx.execute_batch(include_str!("schema/knowledge_v4.sql"))?),
        disable_foreign_keys: false,
    },
];

#[derive(Clone, Copy)]
struct Schema {
    application_id: i32,
    minimum_version: i32,
    backup_path: fn(&Path) -> PathBuf,
    staging: &'static str,
}

const MAIN: Schema = Schema {
    application_id: METHEUS_APP_ID,
    minimum_version: MIGRATIONS.len() as i32,
    backup_path: crate::instance::database_backup_path,
    staging: ".metheus.sqlite3.pre-upgrade.tmp",
};
const KNOWLEDGE: Schema = Schema {
    application_id: 0x4D54_4B31, // MTK1
    minimum_version: KNOWLEDGE_MIGRATIONS.len() as i32,
    backup_path: crate::instance::knowledge_backup_path,
    staging: ".knowledge.db.pre-upgrade.tmp",
};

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
    MAIN.open(path, MIGRATIONS)
}

/// Opens the private Bot Library database in rollback journal mode.
///
/// # Errors
/// Returns [`OpenError`] if the file is incompatible or cannot be opened or upgraded.
pub fn open_knowledge(path: &Path) -> Result<Connection, OpenError> {
    KNOWLEDGE.open(path, KNOWLEDGE_MIGRATIONS)
}

#[cfg(any(test, feature = "test-util"))]
pub(crate) fn open_knowledge_in_memory() -> Result<Connection, OpenError> {
    let mut db = Connection::open_in_memory()?;
    KNOWLEDGE.initialize(&mut db, None, KNOWLEDGE_MIGRATIONS)?;
    Ok(db)
}

#[cfg(test)]
pub(super) fn open_in_memory() -> Result<Connection, OpenError> {
    let mut db = Connection::open_in_memory()?;
    MAIN.initialize(&mut db, None, MIGRATIONS)?;
    Ok(db)
}

impl Schema {
    fn open(self, path: &Path, migrations: &[Migration]) -> Result<Connection, OpenError> {
        let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        self.initialize(&mut db, Some(path), migrations)?;
        Ok(db)
    }

    fn initialize(
        self,
        db: &mut Connection,
        path: Option<&Path>,
        migrations: &[Migration],
    ) -> Result<(), OpenError> {
        // Even a failed pragma read must not checkpoint an unrecognized WAL on close.
        let no_checkpoint = rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE;
        db.set_db_config(no_checkpoint, true)?;
        db.pragma_update(None, "secure_delete", true)?;
        let current_version =
            i32::try_from(migrations.len()).expect("migration count fits user_version");
        db.busy_timeout(BUSY_TIMEOUT)?;
        db.pragma_update(None, "foreign_keys", true)?;
        db.pragma_update(None, "synchronous", "FULL")?;

        // Read through SQLite so that committed changes in a WAL are visible.
        let application_id = db.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let found_version = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if application_id == self.application_id && found_version > current_version {
            return Err(OpenError::SchemaTooNew {
                found_version,
                supported_version: current_version,
            });
        }
        if (application_id != self.application_id || found_version < self.minimum_version)
            && !(application_id == 0 && found_version == 0 && schema_is_empty(db)?)
        {
            return Err(OpenError::SchemaUnversioned {
                application_id,
                found_version,
            });
        }
        db.set_db_config(no_checkpoint, false)?;
        if self.application_id == KNOWLEDGE.application_id && path.is_some() {
            let mode: String =
                db.pragma_update_and_check(None, "journal_mode", "DELETE", |row| row.get(0))?;
            if mode != "delete" {
                return Err(OpenError::OpenFailed(anyhow::anyhow!(
                    "knowledge.db requires DELETE journal mode"
                )));
            }
        }

        let backup_path = match path {
            Some(path) if 0 < found_version && found_version < current_version => {
                Some(backup::create(db, path, self).map_err(OpenError::BackupFailed)?)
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
        self.migrate(db, pending, found_version, current_version, backup_path)
    }

    fn migrate(
        self,
        db: &mut Connection,
        pending: &[Migration],
        found_version: i32,
        current_version: i32,
        backup_path: Option<PathBuf>,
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
                tx.pragma_update(None, "application_id", self.application_id)?;
            }
            tx.pragma_update(None, "user_version", current_version)?;
            tx.commit()?;
            Ok(())
        })();
        let restore = disable_foreign_keys.then(|| db.pragma_update(None, "foreign_keys", true));
        if let Err(cause) = result {
            // Only a successful startup can retire either database's snapshot.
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
}

fn schema_is_empty(db: &Connection) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM sqlite_schema)",
        [],
        |row| row.get(0),
    )
}
