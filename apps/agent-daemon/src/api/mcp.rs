use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use uuid::Uuid;

use super::{ApiError, Daemon, Problem, SETTINGS_STORAGE_FAILED};
use crate::mcp::{
    AppDetail, CALLBACK, Callback, FlowStatus, Permission, Registry, SaveInput, SettingsError,
    Start,
};

pub(super) fn routes() -> Router<Daemon> {
    Router::new()
        .route("/settings/mcp", get(list).post(create))
        .route(
            "/settings/mcp/{id}",
            get(detail).put(update).patch(permissions).delete(remove),
        )
        .route("/settings/mcp/{id}/oauth", post(begin_oauth))
        .route("/settings/mcp/{id}/oauth/{flow}", get(oauth_status))
        .route(
            "/settings/mcp/{id}/connections/{connection}",
            axum::routing::delete(remove_connection),
        )
        .route(
            "/settings/mcp/{id}/connections/{connection}/refresh",
            post(refresh_connection),
        )
}

pub(super) fn callback_route() -> Router<Daemon> {
    Router::new().route(CALLBACK, get(oauth_callback))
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OAuthStart {
    callback_url: String,
    connection_id: Option<Uuid>,
}

async fn begin_oauth(
    Extension(registry): Extension<Registry>,
    Path(id): Path<Uuid>,
    input: Result<Json<OAuthStart>, JsonRejection>,
) -> Result<Json<Start>, ApiError> {
    let Json(input) =
        input.map_err(|_| SettingsError::Invalid("Invalid MCP authorization request."))?;
    Ok(Json(
        registry
            .start_oauth(id, input.connection_id, &input.callback_url)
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

async fn refresh_connection(
    Extension(registry): Extension<Registry>,
    Path((app, connection)): Path<(Uuid, Uuid)>,
) -> Result<Json<AppDetail>, ApiError> {
    Ok(Json(
        registry
            .refresh_official_connection(app, connection)
            .await?,
    ))
}

async fn oauth_status(
    Extension(registry): Extension<Registry>,
    Path((app, flow)): Path<(Uuid, Uuid)>,
) -> Result<Json<FlowStatus>, ApiError> {
    Ok(Json(registry.oauth_status(app, flow).await?))
}

async fn oauth_callback(
    Extension(registry): Extension<Registry>,
    query: Result<Query<Callback>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let status = match query {
        Ok(Query(callback)) => registry.oauth_callback(callback).await,
        Err(_) => FlowStatus::Pending,
    };
    let (code, message) = status.response();
    (
        code,
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        message,
    )
        .into_response()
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
            SettingsError::Unavailable(message) => Self(
                StatusCode::SERVICE_UNAVAILABLE,
                Problem::new("mcp_authorization_unavailable", message),
            ),
            SettingsError::Storage => SETTINGS_STORAGE_FAILED,
        }
    }
}
