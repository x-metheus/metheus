//! SQLite schema migrations and compatibility checks for the Agent Daemon.

use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{error, fmt};

use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};

use super::vault::{
    FieldCipher, KeySource, encrypt_legacy_values, finish_legacy_wal_cleanup, load_legacy_cipher,
};

mod backup;
pub(crate) use backup::BackupOperation;
#[cfg(test)]
mod tests;
mod v4;

// "MTHS" in the SQLite file header. This marker is shared by all released schemas.
const METHEUS_APP_ID: i32 = 0x4D54_4853;
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const VAULT_ENCRYPTION_VERSION: i32 = 8;

#[derive(Clone, Copy)]
struct Migration {
    // SQL scripts and Rust hooks run in the supplied transaction. Only the runner
    // manages transactions and sets user_version, application_id, and foreign_keys.
    apply: fn(&Transaction<'_>, Option<&FieldCipher>) -> anyhow::Result<()>,
    disable_foreign_keys: bool,
}

// Entry n advances the schema to version n + 1. Append new steps here.
const MIGRATIONS: &[Migration] = &[
    Migration {
        apply: |tx, _| {
            tx.execute_batch(include_str!("schema/v1.sql"))?;
            Ok(())
        },
        disable_foreign_keys: false,
    },
    Migration {
        apply: |tx, _| {
            tx.execute_batch(include_str!("schema/v2.sql"))?;
            Ok(())
        },
        disable_foreign_keys: false,
    },
    Migration {
        // Precheck Run input can now hold a failure finding. Older daemons would rerun
        // the Precheck instead of resuming the Action. Existing input needs no rewrite.
        apply: |_, _| Ok(()),
        disable_foreign_keys: false,
    },
    Migration {
        apply: |tx, _| v4::migrate(tx),
        disable_foreign_keys: false,
    },
    Migration {
        apply: |tx, _| {
            tx.execute_batch(include_str!("schema/v5_turn_retries.sql"))?;
            Ok(())
        },
        disable_foreign_keys: false,
    },
    Migration {
        apply: |tx, _| {
            tx.execute_batch(include_str!("schema/v6_optional_scheduled_task_names.sql"))?;
            Ok(())
        },
        disable_foreign_keys: false,
    },
    Migration {
        apply: |tx, _| {
            let required: bool = tx.query_row(
                r#"SELECT "notnull" FROM pragma_table_info('scheduled_run_failures') WHERE name = 'failed_at'"#,
                [],
                |row| row.get(0),
            )?;
            if required {
                tx.execute_batch(include_str!("schema/v6_optional_scheduled_task_names.sql"))?;
            }
            tx.execute(
                "DELETE FROM completed_effect_receipts AS receipt WHERE owner_kind = 'scheduled_run'
                 AND NOT EXISTS (SELECT 1 FROM scheduled_tasks WHERE bot_id = receipt.bot_id AND active_run = receipt.owner_id)
                 AND NOT EXISTS (SELECT 1 FROM scheduled_precheck_runs WHERE bot_id = receipt.bot_id AND id = receipt.owner_id)",
                [],
            )?;
            Ok(())
        },
        disable_foreign_keys: false,
    },
    Migration {
        apply: encrypt_legacy_values,
        disable_foreign_keys: false,
    },
    Migration {
        apply: |tx, _| super::mcp::migrate_directory(tx),
        disable_foreign_keys: false,
    },
    Migration {
        apply: |tx, _| {
            tx.execute_batch(include_str!("schema/v10_card_requests.sql"))?;
            Ok(())
        },
        disable_foreign_keys: false,
    },
    Migration {
        apply: |tx, _| {
            let populated: bool =
                tx.query_row("SELECT EXISTS(SELECT 1 FROM card_requests)", [], |row| {
                    row.get(0)
                })?;
            anyhow::ensure!(
                !populated,
                "This development database contains incompatible card requests. Reinitialize it manually to use decision groups."
            );
            tx.execute_batch(include_str!("schema/v11_card_decisions.sql"))?;
            Ok(())
        },
        disable_foreign_keys: false,
    },
    Migration {
        apply: |tx, _| {
            tx.execute_batch(include_str!("schema/v12_bot_card_revisions.sql"))?;
            Ok(())
        },
        disable_foreign_keys: false,
    },
    Migration {
        apply: |tx, _| {
            tx.execute_batch(include_str!("schema/v13_card_response_receipts.sql"))?;
            Ok(())
        },
        disable_foreign_keys: false,
    },
    Migration {
        apply: |tx, _| {
            tx.execute_batch(
                "CREATE TABLE bot_computer_pauses (
                bot_id BLOB PRIMARY KEY NOT NULL REFERENCES bots(id) ON DELETE CASCADE
            ) STRICT;",
            )?;
            Ok(())
        },
        disable_foreign_keys: false,
    },
    Migration {
        apply: |tx, _| {
            tx.execute_batch(include_str!("schema/v15_computer_help.sql"))?;
            Ok(())
        },
        disable_foreign_keys: false,
    },
    Migration {
        apply: |tx, _| {
            tx.execute_batch(
                "ALTER TABLE bot_computer_pauses ADD COLUMN handed_back INTEGER NOT NULL
                 DEFAULT 0 CHECK (handed_back IN (0, 1))",
            )?;
            Ok(())
        },
        disable_foreign_keys: false,
    },
    Migration {
        apply: |tx, _| {
            tx.execute_batch(
                "ALTER TABLE bots ADD COLUMN avatar TEXT;
                 DROP INDEX conversation_live_events;
                 CREATE INDEX conversation_live_events ON conversation_events(id)
                     WHERE name IN ('device_notification', 'credential_request', 'bot');",
            )?;
            Ok(())
        },
        disable_foreign_keys: false,
    },
    Migration {
        apply: |tx, _| {
            tx.execute_batch(include_str!("schema/v18_question_inputs.sql"))?;
            Ok(())
        },
        disable_foreign_keys: true,
    },
    Migration {
        apply: |tx, _| {
            tx.execute_batch(
                "ALTER TABLE bots ADD COLUMN position INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE bots ADD COLUMN pin_position INTEGER;
                 WITH ordered AS (
                     SELECT id, row_number() OVER (ORDER BY name COLLATE NOCASE, id) AS position
                     FROM bots
                 )
                 UPDATE bots SET position = ordered.position FROM ordered WHERE bots.id = ordered.id;",
            )?;
            Ok(())
        },
        disable_foreign_keys: false,
    },
    Migration {
        apply: |tx, _| {
            tx.execute_batch(
                "CREATE TABLE spaces (
                     position INTEGER PRIMARY KEY,
                     id BLOB NOT NULL UNIQUE,
                     name TEXT NOT NULL
                 );
                 ALTER TABLE bots ADD COLUMN space BLOB REFERENCES spaces(id);",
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
    PrivateComputerSchema {
        found_version: i32,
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
            Self::PrivateComputerSchema { .. } => "database_private_computer_schema",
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
            Self::PrivateComputerSchema { found_version } => write!(
                f,
                "unsupported private Bot Computer schema {found_version}. Use a separate daemon home or restore a compatible backup"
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
pub fn open_with_key(path: &Path, source: &KeySource) -> Result<Connection, OpenError> {
    let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    initialize_with_key(&mut db, Some(path), MIGRATIONS, source)?;
    Ok(db)
}

#[cfg(any(test, feature = "test-util"))]
pub fn open(path: &Path) -> Result<Connection, OpenError> {
    open_with_key(path, &KeySource::Unavailable)
}

#[cfg(test)]
pub(super) fn open_in_memory() -> Result<Connection, OpenError> {
    let mut db = Connection::open_in_memory()?;
    initialize(&mut db, None, MIGRATIONS)?;
    Ok(db)
}

#[cfg(test)]
fn initialize(
    db: &mut Connection,
    path: Option<&Path>,
    migrations: &[Migration],
) -> Result<(), OpenError> {
    initialize_with_key(db, path, migrations, &KeySource::Unavailable)
}

fn initialize_with_key(
    db: &mut Connection,
    path: Option<&Path>,
    migrations: &[Migration],
    source: &KeySource,
) -> Result<(), OpenError> {
    let current_version =
        i32::try_from(migrations.len()).expect("migration count fits user_version");
    db.busy_timeout(BUSY_TIMEOUT)?;
    db.pragma_update(None, "foreign_keys", true)?;
    db.pragma_update(None, "synchronous", "FULL")?;

    // Read through SQLite so that committed changes in a WAL are visible.
    let application_id = db.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let found_version = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    match (application_id, found_version) {
        (METHEUS_APP_ID, found_version) if found_version > current_version => {
            return Err(OpenError::SchemaTooNew {
                found_version,
                supported_version: current_version,
            });
        }
        (METHEUS_APP_ID, 1..) => {}
        (0, 0) if schema_is_empty(db)? => {}
        _ => {
            return Err(OpenError::SchemaUnversioned {
                application_id,
                found_version,
            });
        }
    }

    // Private Bot Computer builds used the same versions as the card migrations.
    // Reject them before WAL cleanup, backups or any migration can change the home.
    if (10..=12).contains(&found_version)
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'bot_computer_pauses')",
            [],
            |row| row.get::<_, bool>(0),
        )?
    {
        // Even a read-only inspection on this writable connection would otherwise
        // checkpoint a crash-left WAL when SQLite closes the last connection.
        db.set_db_config(
            rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
            true,
        )?;
        return Err(OpenError::PrivateComputerSchema { found_version });
    }

    if found_version >= VAULT_ENCRYPTION_VERSION {
        finish_legacy_wal_cleanup(db).map_err(|cause| OpenError::MigrationFailed {
            from: VAULT_ENCRYPTION_VERSION - 1,
            to: VAULT_ENCRYPTION_VERSION,
            backup_path: None,
            cause,
        })?;
    }

    let backup_path = match path {
        Some(path) if 0 < found_version && found_version < current_version => {
            Some(backup::create(db, path, found_version).map_err(OpenError::BackupFailed)?)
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
    for (to, migration) in (1..=current_version).zip(migrations).skip(completed) {
        let result = apply_migration(db, migration, to, source).and_then(|()| {
            if to == VAULT_ENCRYPTION_VERSION {
                finish_legacy_wal_cleanup(db)?;
            }
            Ok(())
        });
        if let Err(cause) = result {
            return Err(OpenError::MigrationFailed {
                from: to - 1,
                to,
                backup_path,
                cause,
            });
        }
    }
    if let Some(directory) = backup_path.as_deref().and_then(Path::parent)
        && let Err(error) = backup::prune(directory)
    {
        tracing::warn!(
            error_code = "database_backup_prune_failed",
            backup_directory = %directory.display(),
            kind = ?error.kind(),
            "Could not prune automatic database backups"
        );
    }
    Ok(())
}

fn apply_migration(
    db: &mut Connection,
    migration: &Migration,
    to: i32,
    source: &KeySource,
) -> anyhow::Result<()> {
    if !migration.disable_foreign_keys {
        return apply_in_transaction(db, migration, to, source);
    }

    // SQLite ignores changes to foreign_keys while a transaction is active.
    let result = db
        .pragma_update(None, "foreign_keys", false)
        .map_err(anyhow::Error::from)
        .and_then(|()| apply_in_transaction(db, migration, to, source));
    // The transaction has committed or been dropped and rolled back before restoration.
    let restore = db.pragma_update(None, "foreign_keys", true);
    result.and(restore.map_err(anyhow::Error::from))
}

fn apply_in_transaction(
    db: &mut Connection,
    migration: &Migration,
    to: i32,
    source: &KeySource,
) -> anyhow::Result<()> {
    let cipher = if to == VAULT_ENCRYPTION_VERSION {
        load_legacy_cipher(db, source)?
    } else {
        None
    };
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    (migration.apply)(&tx, cipher.as_ref())?;
    if migration.disable_foreign_keys {
        let has_violation = tx.prepare("PRAGMA foreign_key_check")?.exists([])?;
        anyhow::ensure!(!has_violation, "foreign key check found a violation");
    }
    if to == 1 {
        tx.pragma_update(None, "application_id", METHEUS_APP_ID)?;
    }
    tx.pragma_update(None, "user_version", to)?;
    tx.commit()?;
    Ok(())
}

fn schema_is_empty(db: &Connection) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM sqlite_schema)",
        [],
        |row| row.get(0),
    )
}
