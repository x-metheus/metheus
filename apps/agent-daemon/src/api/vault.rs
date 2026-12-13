//! Write-only Vault Settings and operator recovery routes.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use serde::Deserialize;

use crate::store::vault::{Credential, Input, ProtectionError, WriteError};

use super::request::{RequestJson, RequestPath};
use super::{ApiError, Daemon, DaemonProblem, store_error};

pub(super) fn routes(routes: &mut super::Routes<'_>) {
    use super::{Local, Shared};
    routes.both(
        Shared::Settings,
        "/settings/credential-vault",
        get(list).post(create),
    );
    routes.both(
        Shared::Settings,
        "/settings/credential-vault/{handle}",
        get(read).patch(update).delete(remove),
    );
    routes.local(
        Local::Operator,
        "/api/credential-vault/clear-secret-values",
        post(clear_secret_values),
    );
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClearSecretValues {
    confirm: KeyLossConfirmation,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum KeyLossConfirmation {
    KeyLost,
}

async fn clear_secret_values(
    State(daemon): State<Daemon>,
    RequestJson(ClearSecretValues {
        confirm: KeyLossConfirmation::KeyLost,
    }): RequestJson<ClearSecretValues>,
) -> Result<StatusCode, ApiError> {
    daemon
        .store
        .vault()
        .clear_secret_values()
        .await
        .map_err(store_error)?;
    Ok(StatusCode::NO_CONTENT)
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
    RequestPath(handle): RequestPath<String>,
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
    RequestJson(input): RequestJson<Input>,
) -> Result<(StatusCode, Json<Credential>), ApiError> {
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
    RequestPath(handle): RequestPath<String>,
    RequestJson(input): RequestJson<Input>,
) -> Result<Json<Credential>, ApiError> {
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
    RequestPath(handle): RequestPath<String>,
) -> Result<StatusCode, ApiError> {
    daemon
        .store
        .vault()
        .delete(handle)
        .await
        .map_err(vault_error)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn vault_error(error: anyhow::Error) -> ApiError {
    if let Some(protection) = error.downcast_ref::<ProtectionError>() {
        return (*protection).into();
    }
    match error.downcast::<WriteError>() {
        Ok(error) => error.into(),
        Err(error) => store_error(error),
    }
}

impl From<ProtectionError> for ApiError {
    fn from(error: ProtectionError) -> Self {
        let (_, code, message) = error.diagnostic();
        Self::coded(StatusCode::SERVICE_UNAVAILABLE, code, message)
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
