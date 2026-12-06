//! SQLite schema initialization and compatibility checks for the Agent Daemon.

use std::path::Path;
use std::time::Duration;
use std::{error, fmt};

use rusqlite::{Connection, OpenFlags, TransactionBehavior};

// "MTHS" in the SQLite file header. This marker is shared by all released schemas.
const METHEUS_APP_ID: i32 = 0x4D54_4853;
const CURRENT_VERSION: i32 = 1;
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub(crate) enum OpenError {
    SchemaTooNew {
        found_version: i32,
        supported_version: i32,
    },
    SchemaUnversioned {
        application_id: i32,
        found_version: i32,
    },
    OpenFailed(anyhow::Error),
}

impl OpenError {
    /// Stable diagnostic code for daemon startup logs.
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::SchemaTooNew { .. } => "database_schema_too_new",
            Self::SchemaUnversioned { .. } => "database_schema_unversioned",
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
            Self::OpenFailed(_) => f.write_str("failed to open the database"),
        }
    }
}

impl error::Error for OpenError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::OpenFailed(cause) => Some(cause.as_ref()),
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
pub(crate) fn open(path: &Path) -> Result<Connection, OpenError> {
    initialize(Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE,
    )?)
}

#[cfg(test)]
pub(super) fn open_in_memory() -> Result<Connection, OpenError> {
    initialize(Connection::open_in_memory()?)
}

fn initialize(mut db: Connection) -> Result<Connection, OpenError> {
    db.busy_timeout(BUSY_TIMEOUT)?;
    db.pragma_update(None, "foreign_keys", true)?;
    db.pragma_update(None, "synchronous", "FULL")?;

    // Read through SQLite so that committed changes in a WAL are visible.
    let application_id = db.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let found_version = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    match (application_id, found_version) {
        (METHEUS_APP_ID, CURRENT_VERSION) => {}
        (METHEUS_APP_ID, found_version) if found_version > CURRENT_VERSION => {
            return Err(OpenError::SchemaTooNew {
                found_version,
                supported_version: CURRENT_VERSION,
            });
        }
        (0, 0) if schema_is_empty(&db)? => {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute_batch(include_str!("schema/v1.sql"))?;
            tx.pragma_update(None, "application_id", METHEUS_APP_ID)?;
            tx.pragma_update(None, "user_version", 1)?;
            tx.commit()?;
        }
        _ => {
            return Err(OpenError::SchemaUnversioned {
                application_id,
                found_version,
            });
        }
    }
    Ok(db)
}

fn schema_is_empty(db: &Connection) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM sqlite_schema)",
        [],
        |row| row.get(0),
    )
}
