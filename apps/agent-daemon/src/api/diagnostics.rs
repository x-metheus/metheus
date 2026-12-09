//! Paired-device diagnostics for this Agent Daemon process.

use std::{env::consts, time::Instant};

use axum::{Extension, Json, Router, routing::get};
use metheus_daemon_instance::{PROTOCOL_VERSION, os_version};
use metheus_protocol::diagnostics::DaemonDiagnostics;

use super::Daemon;

const BUILD_VERSION: &str = match option_env!("METHEUS_DAEMON_BUILD_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

pub(super) fn routes(started_at: Instant) -> Router<Daemon> {
    let os_version = os_version();
    Router::new().route(
        "/diagnostics",
        get(read)
            .layer(Extension(started_at))
            .layer(Extension(os_version)),
    )
}

async fn read(
    Extension(started_at): Extension<Instant>,
    Extension(os_version): Extension<Option<String>>,
) -> Json<DaemonDiagnostics> {
    Json(DaemonDiagnostics {
        build_version: BUILD_VERSION.into(),
        protocol_version: PROTOCOL_VERSION,
        os: consts::OS.into(),
        os_version,
        arch: consts::ARCH.into(),
        uptime_seconds: u32::try_from(started_at.elapsed().as_secs()).unwrap_or(u32::MAX),
        recent_errors: Vec::new(),
        last_panic: None,
    })
}
