//! Agent Daemon log destination selection.

use std::path::PathBuf;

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

pub(crate) fn failure(error_code: &str, message: &str, error: &anyhow::Error) {
    let reason = error
        .downcast_ref::<crate::settings::CredentialFailure>()
        .map(tracing::field::display);
    let sqlite_code = error
        .downcast_ref::<rusqlite::Error>()
        .and_then(rusqlite::Error::sqlite_error_code);
    let io_kind = error
        .downcast_ref::<std::io::Error>()
        .map(std::io::Error::kind);
    tracing::error!(error_code, reason, ?sqlite_code, ?io_kind, "{message}");
}
