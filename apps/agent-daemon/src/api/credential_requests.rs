//! Write-only capture for authenticated paired clients.

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use uuid::Uuid;

use super::request::{RequestJson, RequestPath, RequestQuery};
use super::{
    ApiError, BOT_NOT_FOUND, Daemon, DaemonProblem, pairing::PairedDevice, store_error,
    vault::vault_error,
};
use crate::credential_requests::{CAPTURE_NAME_LIMIT, CaptureError, Event, Resolution};
use crate::store::vault::normalize_allowed_hosts;

pub(super) fn routes() -> Router<Daemon> {
    Router::new()
        .route("/bots/{bot}/credential-requests", get(pending))
        .route("/bots/{bot}/credential-requests/{id}", post(resolve))
        .route("/credential-requests/host-bindings", post(host_bindings))
        .route("/credential-recoveries", get(recoveries))
}

async fn recoveries(
    State(daemon): State<Daemon>,
) -> Result<impl axum::response::IntoResponse, ApiError> {
    let entries = daemon
        .store
        .pending_credential_recoveries()
        .await
        .map_err(store_error)?;
    Ok(Json(entries))
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum RequestFilter {
    Pending,
}

#[derive(Deserialize)]
struct PendingQuery {
    status: RequestFilter,
}

async fn pending(
    State(daemon): State<Daemon>,
    RequestPath(bot): RequestPath<Uuid>,
    RequestQuery(PendingQuery {
        status: RequestFilter::Pending,
    }): RequestQuery<PendingQuery>,
) -> Result<Json<Vec<Event>>, ApiError> {
    daemon
        .store
        .pending_credential_requests(bot)
        .await
        .map_err(store_error)?
        .map(Json)
        .ok_or(BOT_NOT_FOUND)
}

async fn host_bindings(
    RequestJson(hosts): RequestJson<Vec<String>>,
) -> Result<Json<Vec<String>>, ApiError> {
    Ok(Json(normalize_allowed_hosts(hosts)?))
}

async fn resolve(
    State(daemon): State<Daemon>,
    RequestPath((bot, id)): RequestPath<(Uuid, Uuid)>,
    Extension(PairedDevice(device)): Extension<PairedDevice>,
    RequestJson(resolution): RequestJson<Resolution>,
) -> Result<StatusCode, ApiError> {
    if daemon
        .store
        .resolve_credential_request(bot, id, device, resolution)
        .await
        .map_err(capture_error)?
    {
        Ok(StatusCode::ACCEPTED)
    } else {
        Err(ApiError::coded(
            StatusCode::CONFLICT,
            DaemonProblem::CredentialRequestStale,
            "This Credential Request is no longer pending in this Conversation.",
        ))
    }
}

fn capture_error(error: anyhow::Error) -> ApiError {
    match error.downcast::<CaptureError>() {
        Ok(error) => error.into(),
        Err(error) => vault_error(error),
    }
}

impl From<CaptureError> for ApiError {
    fn from(error: CaptureError) -> Self {
        let message = error.message();
        let (code, field) = match error {
            CaptureError::FieldRequired { name } => {
                return Self::field(
                    StatusCode::BAD_REQUEST,
                    DaemonProblem::VaultFieldRequired,
                    message,
                    &format!("fields.{name}"),
                );
            }
            CaptureError::FieldsUnexpected => {
                (DaemonProblem::CredentialRequestFieldsUnexpected, "fields")
            }
            CaptureError::NameTooLong => (
                DaemonProblem::CredentialRequestNameTooLong {
                    max_chars: CAPTURE_NAME_LIMIT,
                },
                "name",
            ),
            CaptureError::SelectionNotFound | CaptureError::SelectionChanged => {
                let status = match error {
                    CaptureError::SelectionNotFound => StatusCode::NOT_FOUND,
                    _ => StatusCode::CONFLICT,
                };
                return Self::field(
                    status,
                    DaemonProblem::CredentialRequestSelectionChanged,
                    message,
                    "handle",
                );
            }
            CaptureError::SelectionIncompatible => (
                DaemonProblem::CredentialRequestSelectionIncompatible,
                "handle",
            ),
            CaptureError::SelectionHostsInvalid => (
                DaemonProblem::CredentialRequestSelectionHostsInvalid,
                "handle",
            ),
            CaptureError::ScopeUnavailable => {
                return Self::field(
                    StatusCode::CONFLICT,
                    DaemonProblem::CredentialRequestOneTimeUnavailable,
                    message,
                    "persistence",
                );
            }
        };
        Self::field(StatusCode::BAD_REQUEST, code, message, field)
    }
}
