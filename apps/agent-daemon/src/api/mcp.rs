use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Path, RawQuery};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Html;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use uuid::Uuid;

use super::{ApiError, Daemon, PairedDevice, Problem, SETTINGS_STORAGE_FAILED};
use crate::mcp::{
    AppDetail, AuthorizationStart, AuthorizationStatus, Permission, Registry, SaveInput,
    SettingsError,
};

const CALLBACK_BODY_LIMIT: usize = 16 * 1024;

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
        .merge(
            Router::new()
                .route(
                    "/settings/mcp/{id}/authorization",
                    post(start_authorization),
                )
                .route(
                    "/settings/mcp/authorization/{attempt}",
                    get(authorization_status).delete(cancel_authorization),
                )
                .route(
                    "/settings/mcp/authorization/{attempt}/callback",
                    post(relay_callback),
                )
                .layer(DefaultBodyLimit::max(CALLBACK_BODY_LIMIT)),
        )
}

pub(super) fn browser_routes() -> Router<Daemon> {
    Router::new().route("/mcp/oauth/callback", get(browser_callback))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StartAuthorization {
    connection: Option<Uuid>,
    redirect_uri: Option<String>,
}

async fn start_authorization(
    Extension(registry): Extension<Registry>,
    device: Option<Extension<PairedDevice>>,
    Path(app): Path<Uuid>,
    input: Result<Json<StartAuthorization>, JsonRejection>,
) -> Result<Json<AuthorizationStart>, ApiError> {
    let Json(input) =
        input.map_err(|_| SettingsError::Invalid("Invalid MCP authorization request."))?;
    Ok(Json(
        registry
            .start_authorization(app, input.connection, device_id(device), input.redirect_uri)
            .await?,
    ))
}

async fn authorization_status(
    Extension(registry): Extension<Registry>,
    device: Option<Extension<PairedDevice>>,
    Path(attempt): Path<Uuid>,
) -> Result<Json<AuthorizationStatus>, ApiError> {
    Ok(Json(
        registry
            .authorization_status(attempt, device_id(device))
            .await?,
    ))
}

async fn cancel_authorization(
    Extension(registry): Extension<Registry>,
    device: Option<Extension<PairedDevice>>,
    Path(attempt): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    registry
        .cancel_authorization(attempt, device_id(device))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RelayCallback {
    query: String,
}

async fn relay_callback(
    Extension(registry): Extension<Registry>,
    device: Option<Extension<PairedDevice>>,
    Path(attempt): Path<Uuid>,
    input: Result<Json<RelayCallback>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    let Json(input) =
        input.map_err(|_| SettingsError::Invalid("Invalid MCP authorization response."))?;
    let device = device_id(device).ok_or(SettingsError::Invalid("A paired device is required."))?;
    registry
        .relay_callback(attempt, device, input.query)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn browser_callback(
    Extension(registry): Extension<Registry>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> (
    StatusCode,
    [(header::HeaderName, &'static str); 3],
    Html<&'static str>,
) {
    let mut hosts = headers.get_all(header::HOST).iter();
    let host = hosts.next().and_then(|host| host.to_str().ok());
    let (status, body) = match (query, host) {
        (Some(query), Some(host))
            if query.len() <= CALLBACK_BODY_LIMIT && hosts.next().is_none() =>
        {
            match registry.browser_callback(&query, host).await {
                Ok(()) => (
                    StatusCode::OK,
                    "Authorization response received. Return to Metheus to see the result.",
                ),
                Err(_) => (
                    StatusCode::BAD_REQUEST,
                    "This authorization response could not be used. Return to Metheus and try again.",
                ),
            }
        }
        _ => (
            StatusCode::BAD_REQUEST,
            "Invalid authorization response. Return to Metheus and try again.",
        ),
    };
    (
        status,
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; frame-ancestors 'none'",
            ),
        ],
        Html(body),
    )
}

fn device_id(device: Option<Extension<PairedDevice>>) -> Option<Uuid> {
    device.map(|Extension(PairedDevice(id))| id)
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
