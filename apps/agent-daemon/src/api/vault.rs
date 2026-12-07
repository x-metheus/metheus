//! Paired Settings routes for write-only Vault Credentials.

use axum::extract::{Path, State, rejection::JsonRejection};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};

use crate::store::vault::{Credential, Input, WriteError};

use super::{ApiError, Daemon, DaemonProblem, Problem, settings_storage_error};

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
    match error.downcast::<WriteError>() {
        Ok(error) => error.into(),
        Err(error) => settings_storage_error(&error),
    }
}

impl From<WriteError> for ApiError {
    fn from(error: WriteError) -> Self {
        let message = error.message();
        let (code, field) = match error {
            WriteError::HostInvalid => (DaemonProblem::VaultHostInvalid, "allowedHosts"),
            WriteError::HostsRequired => (DaemonProblem::VaultHostsRequired, "allowedHosts"),
            WriteError::KindRequired => (DaemonProblem::VaultKindRequired, "kind"),
            WriteError::KindImmutable => (DaemonProblem::VaultKindImmutable, "kind"),
            WriteError::NameRequired => (DaemonProblem::VaultNameRequired, "name"),
            WriteError::FieldNameInvalid { index } => {
                return Self::field(
                    StatusCode::BAD_REQUEST,
                    DaemonProblem::VaultFieldNameInvalid,
                    message,
                    &format!("fields.{index}.name"),
                );
            }
            WriteError::FieldNameDuplicate { index } => {
                return Self::field(
                    StatusCode::BAD_REQUEST,
                    DaemonProblem::VaultFieldNameDuplicate,
                    message,
                    &format!("fields.{index}.name"),
                );
            }
            WriteError::FieldRequired { name } => {
                return Self::field(
                    StatusCode::BAD_REQUEST,
                    DaemonProblem::VaultFieldRequired,
                    message,
                    &format!("fields.{name}.value"),
                );
            }
            WriteError::MetadataTooLarge => {
                return Self::coded(
                    StatusCode::BAD_REQUEST,
                    DaemonProblem::VaultMetadataTooLarge,
                    message,
                );
            }
            WriteError::NotFound => {
                return Self::coded(
                    StatusCode::NOT_FOUND,
                    DaemonProblem::VaultCredentialNotFound,
                    message,
                );
            }
            WriteError::StaleRevision => {
                return Self::coded(
                    StatusCode::CONFLICT,
                    DaemonProblem::VaultRevisionConflict,
                    message,
                );
            }
        };
        Self::field(StatusCode::BAD_REQUEST, code, message, field)
    }
}
