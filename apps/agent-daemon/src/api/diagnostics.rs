//! Paired-device diagnostics for this Agent Daemon process.

use std::env::consts;

use axum::{Extension, Json, Router, routing::get};
use metheus_logging::os_version;
use metheus_protocol::PROTOCOL_VERSION;
use metheus_protocol::diagnostics::DaemonDiagnostics;

use super::{Daemon, DiagnosticsSource};
use crate::BUILD_VERSION;

pub(super) fn routes(source: DiagnosticsSource) -> Router<Daemon> {
    let os_version = os_version();
    Router::new()
        .route("/diagnostics", get(read))
        .layer(Extension(source))
        .layer(Extension(os_version))
}

async fn read(
    Extension(DiagnosticsSource {
        started_at,
        diagnostics,
    }): Extension<DiagnosticsSource>,
    Extension(os_version): Extension<Option<String>>,
) -> Json<DaemonDiagnostics> {
    Json(DaemonDiagnostics {
        build_version: metheus_logging::diagnostic_version(BUILD_VERSION).into(),
        protocol_version: PROTOCOL_VERSION,
        os: consts::OS.into(),
        os_version,
        arch: consts::ARCH.into(),
        uptime_seconds: u32::try_from(started_at.elapsed().as_secs()).unwrap_or(u32::MAX),
        recent_errors: diagnostics.recent_errors(),
        last_panic: diagnostics.last_panic(),
    })
}
