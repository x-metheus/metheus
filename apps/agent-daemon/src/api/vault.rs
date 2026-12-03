//! Paired Settings routes for write-only Vault Credentials.

use axum::extract::{Path, State, rejection::JsonRejection};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};

use crate::store::vault::{Credential, Input, WriteError};

use super::{ApiError, Daemon, Problem, SETTINGS_STORAGE_FAILED};

pub(super) fn routes() -> Router<Daemon> {
    Router::new()
        .route("/settings/credential-vault", get(list).post(create))
        .route(
            "/settings/credential-vault/{handle}",
            get(read).patch(update).delete(remove),
        )
}

async fn list(State(daemon): State<Daemon>) -> Result<Json<Vec<Credential>>, ApiError> {
    daemon
        .store
        .vault()
        .list()
        .await
        .map(Json)
        .map_err(vault_error)
}

async fn read(
    State(daemon): State<Daemon>,
    Path(handle): Path<String>,
) -> Result<Json<Credential>, ApiError> {
    daemon
        .store
        .vault()
        .get(handle)
        .await
        .map(Json)
        .map_err(vault_error)
}

async fn create(
    State(daemon): State<Daemon>,
    input: Result<Json<Input>, JsonRejection>,
) -> Result<(StatusCode, Json<Credential>), ApiError> {
    let Json(input) = input.map_err(invalid_input)?;
    let saved = daemon
        .store
        .vault()
        .create(input)
        .await
        .map_err(vault_error)?;
    Ok((StatusCode::CREATED, Json(saved)))
}

async fn update(
    State(daemon): State<Daemon>,
    Path(handle): Path<String>,
    input: Result<Json<Input>, JsonRejection>,
) -> Result<Json<Credential>, ApiError> {
    let Json(input) = input.map_err(invalid_input)?;
    daemon
        .store
        .vault()
        .update(handle, input)
        .await
        .map(Json)
        .map_err(vault_error)
}

async fn remove(
    State(daemon): State<Daemon>,
    Path(handle): Path<String>,
) -> Result<StatusCode, ApiError> {
    daemon
        .store
        .vault()
        .delete(handle)
        .await
        .map_err(vault_error)?;
    Ok(StatusCode::NO_CONTENT)
}

fn invalid_input(error: JsonRejection) -> ApiError {
    ApiError(
        error.status(),
        Problem::new(
            "invalid_vault_input",
            "Expected a valid Vault Credential Settings object.",
        ),
    )
}

pub(super) fn vault_error(error: anyhow::Error) -> ApiError {
    match error.downcast_ref::<WriteError>() {
        Some(WriteError::Invalid(code, message)) => {
            ApiError(StatusCode::BAD_REQUEST, Problem::new(code, message))
        }
        Some(WriteError::NotFound) => ApiError(
            StatusCode::NOT_FOUND,
            Problem::new("vault_credential_not_found", "Vault Credential not found."),
        ),
        Some(WriteError::StaleRevision) => ApiError(
            StatusCode::CONFLICT,
            Problem::new(
                "vault_revision_conflict",
                "This credential changed. Reopen it to load the latest version.",
            ),
        ),
        None => {
            tracing::error!(
                code = "settings_storage_failed",
                "Credential Vault storage operation failed"
            );
            SETTINGS_STORAGE_FAILED
        }
    }
}
