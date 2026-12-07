use axum::extract::{Path, State, rejection::JsonRejection};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use super::{
    ApiError, Daemon, DaemonProblem, Problem, pairing::PairedDevice, settings_storage_error,
    store_error,
};
use crate::approvals::{Decision, Mode, Settings};

pub(super) async fn read(State(daemon): State<Daemon>) -> Result<Json<Settings>, ApiError> {
    daemon
        .store
        .bot_permissions()
        .await
        .map(Json)
        .map_err(|error| settings_storage_error(&error))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PermissionInput {
    #[serde(default)]
    mode: Value,
    #[serde(default)]
    always_ask: Value,
    #[serde(default)]
    allow_without_asking: Value,
}

pub(super) async fn write(
    State(daemon): State<Daemon>,
    input: Result<Json<PermissionInput>, JsonRejection>,
) -> Result<Json<Settings>, ApiError> {
    let Json(input) = input.map_err(|_| {
        ApiError(
            StatusCode::BAD_REQUEST,
            Problem::new(
                "invalid_bot_permissions",
                "Provide a mode and nonempty rules in each list.",
            ),
        )
    })?;
    let mode: Mode = serde_json::from_value(input.mode).map_err(|_| {
        ApiError::field(
            StatusCode::BAD_REQUEST,
            DaemonProblem::PermissionModeInvalid,
            "Select automatic review or run all.",
            "mode",
        )
    })?;
    let always_ask = permission_rules(input.always_ask, "alwaysAsk")?;
    let allow_without_asking = permission_rules(input.allow_without_asking, "allowWithoutAsking")?;
    daemon
        .store
        .save_bot_permissions(Settings::new(mode, always_ask, allow_without_asking))
        .await
        .map(Json)
        .map_err(|error| settings_storage_error(&error))
}

fn permission_rules(value: Value, field: &'static str) -> Result<Vec<String>, ApiError> {
    serde_json::from_value::<Vec<String>>(value)
        .ok()
        .filter(|rules| rules.iter().all(|rule| !rule.trim().is_empty()))
        .ok_or_else(|| {
            ApiError::field(
                StatusCode::BAD_REQUEST,
                DaemonProblem::PermissionRulesInvalid,
                "Provide a list containing only nonempty rules.",
                field,
            )
        })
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
