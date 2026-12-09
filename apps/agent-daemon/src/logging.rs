//! Agent Daemon log destination selection.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use metheus_daemon_instance::DaemonHomeError;

use crate::store::InvalidTimelineItem;
use crate::store::schema::{BackupOperation, OpenError};

pub(super) fn init(
    directory: Option<std::io::Result<PathBuf>>,
    diagnostics: &metheus_logging::Diagnostics,
) {
    let (file, error) = match directory {
        Some(Ok(directory)) => (Some(directory.join("agent-daemon.log")), None),
        Some(Err(error)) => (None, Some(error.kind())),
        None => (None, None),
    };
    metheus_logging::init(
        env!("CARGO_CRATE_NAME"),
        metheus_logging::Destination {
            file: file.as_deref(),
            always_stderr: false,
        },
        diagnostics,
    );
    if let Some(kind) = error {
        tracing::warn!(
            error_code = "log_open_failed",
            ?kind,
            "runtime log file unavailable"
        );
    }
}

/// Time an ordering barrier or direct store call on the Agent schedule.
pub(crate) fn agent_wait<T>(operation: &'static str, wait: impl FnOnce() -> T) -> T {
    const SLOW_WAIT: Duration = Duration::from_millis(100);
    let start = Instant::now();
    let result = wait();
    let elapsed = start.elapsed();
    if elapsed > SLOW_WAIT {
        tracing::warn!(
            code = "agent_slow_wait",
            operation,
            elapsed_ms = elapsed.as_millis() as u64,
            "Synchronous wait on the Agent schedule exceeded 100 ms"
        );
    }
    result
}

pub(super) fn startup_failure(error: &anyhow::Error) {
    const MESSAGE: &str = "Agent Daemon startup failed";
    if let Some(open_error) = error.downcast_ref::<OpenError>() {
        let error_code = open_error.code();
        match open_error {
            OpenError::SchemaTooNew {
                found_version,
                supported_version,
            } => tracing::error!(error_code, found_version, supported_version, "{MESSAGE}"),
            OpenError::SchemaUnversioned {
                application_id,
                found_version,
            } => tracing::error!(error_code, application_id, found_version, "{MESSAGE}"),
            OpenError::MigrationFailed {
                from,
                to,
                backup_path,
                cause,
            } => {
                let (sqlite_code, io_kind) = cause_codes(cause);
                tracing::error!(
                    error_code,
                    from,
                    to,
                    backup_path = backup_path
                        .as_ref()
                        .map(|path| tracing::field::display(path.display())),
                    ?sqlite_code,
                    ?io_kind,
                    "{MESSAGE}"
                );
            }
            OpenError::BackupFailed(cause) | OpenError::BackupPermissionsFailed(cause) => {
                let operation = cause
                    .downcast_ref::<BackupOperation>()
                    .map(|operation| operation.0);
                let (sqlite_code, io_kind) = cause_codes(cause);
                tracing::error!(error_code, operation, ?sqlite_code, ?io_kind, "{MESSAGE}");
            }
            OpenError::OpenFailed(_) => failure(error_code, MESSAGE, error),
        }
        return;
    }
    let error_code = error
        .downcast_ref::<DaemonHomeError>()
        .map(DaemonHomeError::code)
        .or_else(|| error.downcast_ref::<&str>().copied())
        .unwrap_or("startup_failed");
    failure(error_code, MESSAGE, error);
}

pub(crate) fn failure(error_code: &str, message: &str, error: &anyhow::Error) {
    let (sqlite_code, io_kind) = cause_codes(error);
    // Raw database diagnostics can include submitted values. Log typed causes and static context.
    let sqlite_reason = error.chain().find_map(|cause| {
        use rusqlite::Error;
        match cause.downcast_ref::<Error>()? {
            Error::FromSqlConversionFailure(..) | Error::InvalidColumnType(..) => {
                Some("unexpected stored value type")
            }
            Error::ToSqlConversionFailure(..) => Some("could not encode a stored value"),
            Error::IntegralValueOutOfRange(..) => Some("stored integer out of range"),
            Error::Utf8Error(..) => Some("stored text is not UTF-8"),
            Error::QueryReturnedNoRows => Some("expected row missing"),
            _ => None,
        }
    });
    let json_kind = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<serde_json::Error>())
        .map(serde_json::Error::classify);
    let worker_cause = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<tokio::task::JoinError>())
        .map(|error| {
            if error.is_panic() {
                "panicked"
            } else {
                "cancelled"
            }
        });
    let invalid_timeline_position = error
        .downcast_ref::<InvalidTimelineItem>()
        .map(|error| error.position);
    let context = error.downcast_ref::<&'static str>();
    tracing::error!(
        error_code,
        ?sqlite_code,
        ?sqlite_reason,
        ?io_kind,
        ?json_kind,
        ?worker_cause,
        ?invalid_timeline_position,
        ?context,
        "{message}"
    );
}

fn cause_codes(error: &anyhow::Error) -> (Option<rusqlite::ErrorCode>, Option<std::io::ErrorKind>) {
    let sqlite_code = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<rusqlite::Error>())
        .and_then(rusqlite::Error::sqlite_error_code);
    let io_kind = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<std::io::Error>())
        .map(std::io::Error::kind);
    (sqlite_code, io_kind)
}
