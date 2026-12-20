use axum::extract::State;
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use super::request::{RequestJson, RequestPath};
use super::{ApiError, Daemon, DaemonProblem, pairing::PairedDevice, store_error};
use crate::approvals::{Decision, Settings};

pub(super) async fn read(State(daemon): State<Daemon>) -> Result<Json<Settings>, ApiError> {
    daemon
        .store
        .bot_permissions()
        .await
        .map(Json)
        .map_err(store_error)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PermissionInput {
    version: Value,
    rules: Value,
}

pub(super) async fn write(
    State(daemon): State<Daemon>,
    RequestJson(input): RequestJson<PermissionInput>,
) -> Result<Json<Settings>, ApiError> {
    let version = serde_json::from_value::<u8>(input.version)
        .ok()
        .filter(|version| *version == 1)
        .ok_or_else(|| {
            ApiError::field(
                StatusCode::BAD_REQUEST,
                DaemonProblem::PermissionRulesInvalid,
                "Use Bot Approval Rule settings version 1.",
                "version",
            )
        })?;
    let rules = permission_rules(input.rules, "rules")?;
    daemon
        .store
        .save_bot_permissions(Settings { version, rules })
        .await
        .map(Json)
        .map_err(store_error)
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
    RequestPath((bot, id)): RequestPath<(Uuid, Uuid)>,
    device: Option<Extension<PairedDevice>>,
    RequestJson(response): RequestJson<Response>,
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
        Err(ApiError::coded(
            StatusCode::CONFLICT,
            DaemonProblem::ApprovalStale,
            "This approval is no longer pending in this Conversation.",
        ))
    }
}
