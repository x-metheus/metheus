//! Frozen update routes for paired devices, independent of protocol compatibility.

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use super::{ApiError, Audience, Daemon, DaemonProblem, Local, RequestJson, Routes, Shared};
use crate::updates::{InstallError, Status, Updates};

pub(super) fn routes(routes: &mut Routes<'_>, audience: Audience, updates: Updates) {
    let status = match audience {
        Audience::Local => get(read),
        Audience::Remote => get(read_remote),
    };
    routes.both(
        Shared::UpdateStatus,
        "/update",
        status.layer(Extension(updates.clone())),
    );
    if updates.enabled() {
        routes.local(
            Local::UpdateInstall,
            "/update/install",
            post(install).layer(Extension(updates)),
        );
    }
}

async fn read_remote(Extension(updates): Extension<Updates>) -> Json<Status> {
    Json(updates.remote_status())
}

async fn read(Extension(updates): Extension<Updates>) -> Json<Status> {
    Json(updates.status())
}

#[derive(Deserialize, Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename = "DaemonUpdateInstallVersion")]
pub(super) struct InstallVersion {
    version: String,
}

async fn install(
    State(daemon): State<Daemon>,
    Extension(updates): Extension<Updates>,
    RequestJson(confirmed): RequestJson<InstallVersion>,
) -> Result<(StatusCode, Json<InstallVersion>), ApiError> {
    let (_response_finished, wait_for_response) = oneshot::channel();
    updates
        .install(
            &confirmed.version,
            daemon.store.shutdown().clone(),
            wait_for_response,
        )
        .await?;
    Ok((StatusCode::ACCEPTED, Json(confirmed)))
}

impl From<InstallError> for ApiError {
    fn from(error: InstallError) -> Self {
        match error {
            InstallError::NotReady => Self::coded(
                StatusCode::CONFLICT,
                DaemonProblem::UpdateNotReady,
                "the requested Agent Daemon update is not ready",
            ),
            InstallError::InProgress => Self::coded(
                StatusCode::CONFLICT,
                DaemonProblem::UpdateInProgress,
                "an Agent Daemon update is already in progress",
            ),
            InstallError::Preflight(_) => Self::coded(
                StatusCode::UNPROCESSABLE_ENTITY,
                DaemonProblem::UpdatePreflightFailed,
                "the Agent Daemon update did not report the expected version",
            ),
            InstallError::CacheRejected(_) | InstallError::Failed(_) => Self::coded(
                StatusCode::INTERNAL_SERVER_ERROR,
                DaemonProblem::UpdateInstallFailed,
                "the Agent Daemon could not install the update",
            ),
        }
    }
}
