//! Paired-device diagnostics for this Agent Daemon process.

use std::env::consts;

use axum::{Extension, Json, routing::get};
use metheus_logging::os_version;
use metheus_protocol::PROTOCOL_VERSION;
use metheus_protocol::diagnostics::DaemonDiagnostics;

use super::{DiagnosticsSource, Routes, Shared};
use crate::BUILD_VERSION;

pub(super) fn routes(routes: &mut Routes<'_>, source: DiagnosticsSource) {
    routes.both(
        Shared::Device,
        "/diagnostics",
        get(read)
            .route_layer(Extension(source))
            .route_layer(Extension(os_version())),
    );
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
