//! Agent Daemon log destination selection.

use std::path::PathBuf;
use std::time::{Duration, Instant};

pub(super) fn init(directory: Option<std::io::Result<PathBuf>>) {
    metheus_logging::install_panic_hook();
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

pub(crate) fn failure(error_code: &str, message: &str, error: &anyhow::Error) {
    let sqlite_code = error
        .downcast_ref::<rusqlite::Error>()
        .and_then(rusqlite::Error::sqlite_error_code);
    let io_kind = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<std::io::Error>())
        .map(std::io::Error::kind);
    tracing::error!(error_code, ?sqlite_code, ?io_kind, "{message}");
}
