//! Write-only capture for authenticated paired clients.

use axum::extract::{Path, State, rejection::JsonRejection};
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Extension, Json, Router};
use uuid::Uuid;

use super::{ApiError, Daemon, Problem, pairing::PairedDevice, vault::vault_error};
use crate::credential_requests::Resolution;
use crate::store::vault::normalize_allowed_hosts;

pub(super) fn routes() -> Router<Daemon> {
    Router::new()
        .route("/bots/{bot}/credential-requests/{id}", post(resolve))
        .route("/credential-requests/host-bindings", post(host_bindings))
}

async fn host_bindings(
    input: Result<Json<Vec<String>>, JsonRejection>,
) -> Result<Json<Vec<String>>, ApiError> {
    let Json(hosts) = input.map_err(|error| {
        ApiError(
            error.status(),
            Problem::new(
                "invalid_credential_bindings",
                "Expected a list of host bindings.",
            ),
        )
    })?;
    normalize_allowed_hosts(hosts)
        .map(Json)
        .map_err(|error| vault_error(error.into()))
}

async fn resolve(
    State(daemon): State<Daemon>,
    Path((bot, id)): Path<(Uuid, Uuid)>,
    Extension(PairedDevice(device)): Extension<PairedDevice>,
    input: Result<Json<Resolution>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    // A deserialization error can quote submitted secret values.
    let Json(resolution) = input.map_err(|error| {
        ApiError(
            error.status(),
            Problem::new(
                "invalid_credential_resolution",
                "Expected a valid credential request decision.",
            ),
        )
    })?;
    if daemon
        .store
        .resolve_credential_request(bot, id, device, resolution)
        .await
        .map_err(vault_error)?
    {
        Ok(StatusCode::ACCEPTED)
    } else {
        Err(ApiError(
            StatusCode::CONFLICT,
            Problem::new(
                "credential_request_stale",
                "This credential request is no longer pending in this Conversation.",
            ),
        ))
    }
}
