use axum::extract::rejection::JsonRejection;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Extension, Json, Router};
use serde::Deserialize;
use uuid::Uuid;

use super::{ApiError, Daemon, Problem, SETTINGS_STORAGE_FAILED};
use crate::mcp::{AppDetail, Permission, Registry, SaveInput, SettingsError};

pub(super) fn routes() -> Router<Daemon> {
    Router::new()
        .route("/settings/mcp", get(list).post(create))
        .route(
            "/settings/mcp/{id}",
            get(detail).put(update).patch(permissions).delete(remove),
        )
        .route(
            "/settings/mcp/{id}/connections/{connection}",
            axum::routing::delete(remove_connection),
        )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Permissions {
    read_permission: Permission,
    write_permission: Permission,
}

async fn permissions(
    Extension(registry): Extension<Registry>,
    Path(id): Path<Uuid>,
    input: Result<Json<Permissions>, JsonRejection>,
) -> Result<Json<AppDetail>, ApiError> {
    let Json(input) = input.map_err(|_| SettingsError::Invalid("Invalid MCP tool permissions."))?;
    Ok(Json(
        registry
            .official_permissions(id, input.read_permission, input.write_permission)
            .await?,
    ))
}

async fn remove_connection(
    Extension(registry): Extension<Registry>,
    Path((app, connection)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    registry.remove_official_connection(app, connection).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list(Extension(registry): Extension<Registry>) -> Result<Json<Vec<AppDetail>>, ApiError> {
    Ok(Json(registry.list().await?))
}

async fn detail(
    Extension(registry): Extension<Registry>,
    Path(id): Path<Uuid>,
) -> Result<Json<AppDetail>, ApiError> {
    Ok(Json(registry.detail(id).await?))
}

async fn create(
    Extension(registry): Extension<Registry>,
    input: Result<Json<SaveInput>, JsonRejection>,
) -> Result<(StatusCode, Json<AppDetail>), ApiError> {
    let Json(input) = input.map_err(|_| SettingsError::Invalid("Invalid Custom MCP settings."))?;
    Ok((StatusCode::CREATED, Json(registry.save(None, input).await?)))
}

async fn update(
    Extension(registry): Extension<Registry>,
    Path(id): Path<Uuid>,
    input: Result<Json<SaveInput>, JsonRejection>,
) -> Result<Json<AppDetail>, ApiError> {
    let Json(input) = input.map_err(|_| SettingsError::Invalid("Invalid Custom MCP settings."))?;
    Ok(Json(registry.save(Some(id), input).await?))
}

async fn remove(
    Extension(registry): Extension<Registry>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    registry.delete(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

impl From<SettingsError> for ApiError {
    fn from(error: SettingsError) -> Self {
        match error {
            SettingsError::Invalid(message) => Self(
                StatusCode::BAD_REQUEST,
                Problem::new("invalid_mcp_settings", message),
            ),
            SettingsError::Missing => Self(
                StatusCode::NOT_FOUND,
                Problem::new("mcp_not_found", "MCP app not found"),
            ),
            SettingsError::Storage => SETTINGS_STORAGE_FAILED,
        }
    }
}
