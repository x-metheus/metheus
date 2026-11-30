use axum::extract::{Path, State, rejection::JsonRejection};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::Deserialize;
use uuid::Uuid;

use super::{
    ApiError, Daemon, Problem, pairing::PairedDevice, settings_storage_error, store_error,
};
use crate::approvals::{Decision, Settings};

pub(super) async fn read(State(daemon): State<Daemon>) -> Result<Json<Settings>, ApiError> {
    daemon
        .store
        .bot_permissions()
        .await
        .map(Json)
        .map_err(|error| settings_storage_error(&error))
}

pub(super) async fn write(
    State(daemon): State<Daemon>,
    input: Result<Json<Settings>, JsonRejection>,
) -> Result<Json<Settings>, ApiError> {
    let Json(input) = input
        .ok()
        .filter(|Json(settings)| settings.valid())
        .ok_or(ApiError(
            StatusCode::BAD_REQUEST,
            Problem::new(
                "invalid_bot_permissions",
                "Provide a mode and nonempty rules in each list.",
            ),
        ))?;
    daemon
        .store
        .save_bot_permissions(input)
        .await
        .map(Json)
        .map_err(|error| settings_storage_error(&error))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Response {
    decision: Decision,
}

pub(super) async fn respond(
    State(daemon): State<Daemon>,
    Path((bot, id)): Path<(Uuid, Uuid)>,
    device: Option<Extension<PairedDevice>>,
    Json(response): Json<Response>,
) -> Result<StatusCode, ApiError> {
    let device = device.map(|Extension(PairedDevice(id))| id);
    if daemon
        .store
        .resolve_approval(bot, id, response.decision, device)
        .await
        .map_err(store_error)?
    {
        Ok(StatusCode::ACCEPTED)
    } else {
        Err(ApiError(
            StatusCode::CONFLICT,
            Problem::new(
                "approval_stale",
                "This approval is no longer pending in this Conversation.",
            ),
        ))
    }
}
