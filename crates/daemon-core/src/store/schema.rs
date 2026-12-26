//! Create empty databases atomically. Only the current format is readable.

use std::path::Path;
use std::time::Duration;
use std::{error, fmt};

use ring::rand::{SecureRandom, SystemRandom};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use zeroize::Zeroizing;

#[cfg(test)]
mod tests;

struct Schema {
    application_id: i32,
    version: i32,
    sql: &'static str,
}

const MAIN: Schema = Schema {
    application_id: 0x4D54_4833, // MTH3
    version: 5,
    sql: include_str!("schema/main.sql"),
};
const KNOWLEDGE: Schema = Schema {
    application_id: 0x4D54_4B31, // MTK1
    version: 6,
    sql: include_str!("schema/knowledge.sql"),
};

/// Main database version used by the Daemon startup fixtures.
#[cfg(feature = "test-util")]
pub const CURRENT_SCHEMA_VERSION: i32 = MAIN.version;

#[derive(Debug)]
pub enum OpenError {
    SchemaMismatch {
        application_id: i32,
        found_version: i32,
        supported_version: i32,
    },
    SchemaUnversioned {
        application_id: i32,
        found_version: i32,
    },
    BackupPermissionsFailed(anyhow::Error),
    OpenFailed(anyhow::Error),
}

impl OpenError {
    /// Only a recognized older schema calls for a fresh Daemon Home.
    pub fn requires_rebuild(&self) -> bool {
        matches!(self, Self::SchemaMismatch { found_version, supported_version, .. } if found_version < supported_version)
    }

    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::SchemaMismatch { .. } if self.requires_rebuild() => "database_rebuild_required",
            Self::SchemaMismatch { .. } => "database_schema_too_new",
            Self::SchemaUnversioned { .. } => "database_schema_unversioned",
            Self::BackupPermissionsFailed(_) => "daemon_directory_permissions_failed",
            Self::OpenFailed(_) => "database_open_failed",
        }
    }
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SchemaMismatch {
                application_id,
                found_version,
                supported_version,
            } => write!(
                f,
                "database {application_id:#x} requires schema version {supported_version}, found {found_version}. Use the matching daemon or start with a fresh Daemon Home"
            ),
            Self::SchemaUnversioned {
                application_id,
                found_version,
            } => write!(
                f,
                "unsupported database marker and version (application_id={application_id}, user_version={found_version})"
            ),
            Self::BackupPermissionsFailed(_) => f.write_str("failed to tighten backup permissions"),
            Self::OpenFailed(_) => f.write_str("failed to open the database"),
        }
    }
}

impl error::Error for OpenError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::BackupPermissionsFailed(cause) | Self::OpenFailed(cause) => Some(cause.as_ref()),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for OpenError {
    fn from(cause: rusqlite::Error) -> Self {
        Self::OpenFailed(cause.into())
    }
}

/// Open the main database, initializing it only when empty.
///
/// # Errors
/// Returns [`OpenError`] for an unsupported file or failed initialization.
pub fn open(path: &Path) -> Result<Connection, OpenError> {
    MAIN.open(path)
}

/// Open the private Bot Library database in rollback journal mode.
///
/// # Errors
/// Returns [`OpenError`] for an unsupported file or failed initialization.
pub fn open_knowledge(path: &Path) -> Result<Connection, OpenError> {
    KNOWLEDGE.open(path)
}

#[cfg(any(test, feature = "test-util"))]
pub(crate) fn open_knowledge_in_memory() -> Result<Connection, OpenError> {
    KNOWLEDGE.initialize(Connection::open_in_memory()?, None)
}

#[cfg(test)]
pub(super) fn open_in_memory() -> Result<Connection, OpenError> {
    MAIN.initialize(Connection::open_in_memory()?, None)
}

impl Schema {
    fn open(&self, path: &Path) -> Result<Connection, OpenError> {
        self.initialize(
            Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?,
            Some(path),
        )
    }

    fn initialize(&self, mut db: Connection, path: Option<&Path>) -> Result<Connection, OpenError> {
        // Read committed WAL frames without checkpointing an unrecognized file on close.
        let no_checkpoint = rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE;
        db.set_db_config(no_checkpoint, true)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "secure_delete", true)?;
        db.pragma_update(None, "foreign_keys", true)?;
        db.pragma_update(None, "synchronous", "FULL")?;
        let application_id = db.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let found_version = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
        let empty = application_id == 0
            && found_version == 0
            && !db.prepare("SELECT 1 FROM sqlite_schema")?.exists([])?;
        if !empty {
            if application_id != self.application_id || found_version <= 0 {
                return Err(OpenError::SchemaUnversioned {
                    application_id,
                    found_version,
                });
            }
            if found_version != self.version {
                return Err(OpenError::SchemaMismatch {
                    application_id,
                    found_version,
                    supported_version: self.version,
                });
            }
        }
        db.set_db_config(no_checkpoint, false)?;
        if let Some(path) = path {
            if self.application_id == KNOWLEDGE.application_id {
                let mode: String =
                    db.pragma_update_and_check(None, "journal_mode", "DELETE", |row| row.get(0))?;
                if mode != "delete" {
                    return Err(OpenError::OpenFailed(anyhow::anyhow!(
                        "knowledge.db requires DELETE journal mode"
                    )));
                }
            }
            crate::instance::tighten_database_backup_permissions(
                path.parent().unwrap_or(Path::new(".")),
            )
            .map_err(|cause| OpenError::BackupPermissionsFailed(cause.into()))?;
        }
        if empty {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute_batch(self.sql)?;
            if self.application_id == MAIN.application_id {
                let mut key = Zeroizing::new([0_u8; 32]);
                SystemRandom::new().fill(&mut *key).map_err(|_| {
                    OpenError::OpenFailed(anyhow::anyhow!("generate recovery fingerprint key"))
                })?;
                tx.execute(
                    "INSERT INTO recovery_fingerprint_key VALUES (1, ?1)",
                    [&key[..]],
                )?;
            }
            tx.pragma_update(None, "application_id", self.application_id)?;
            tx.pragma_update(None, "user_version", self.version)?;
            tx.commit()?;
        }
        Ok(db)
    }
}
