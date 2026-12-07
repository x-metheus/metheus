use axum::extract::{DefaultBodyLimit, RawQuery};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Html;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use uuid::Uuid;

use super::request::{RequestJson, RequestPath};
use super::{ApiError, Daemon, DaemonProblem, PairedDevice, Problem, store_error};
use crate::mcp::{
    AppDetail, AuthorizationStart, AuthorizationStatus, AuthorizationUnavailable, Permission,
    Registry, SaveInput, SettingsError,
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
    RequestPath(app): RequestPath<Uuid>,
    RequestJson(input): RequestJson<StartAuthorization>,
) -> Result<Json<AuthorizationStart>, ApiError> {
    Ok(Json(
        registry
            .start_authorization(app, input.connection, device_id(device), input.redirect_uri)
            .await?,
    ))
}

async fn authorization_status(
    Extension(registry): Extension<Registry>,
    device: Option<Extension<PairedDevice>>,
    RequestPath(attempt): RequestPath<Uuid>,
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
    RequestPath(attempt): RequestPath<Uuid>,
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
    RequestPath(attempt): RequestPath<Uuid>,
    RequestJson(input): RequestJson<RelayCallback>,
) -> Result<StatusCode, ApiError> {
    let device = device_id(device).ok_or(SettingsError::PairedDeviceRequired)?;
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
    permission: Permission,
}

async fn permissions(
    Extension(registry): Extension<Registry>,
    RequestPath(id): RequestPath<Uuid>,
    RequestJson(input): RequestJson<Permissions>,
) -> Result<Json<AppDetail>, ApiError> {
    Ok(Json(
        registry
            .official_permissions(id, input.permission)
            .await?,
    ))
}

async fn remove_connection(
    Extension(registry): Extension<Registry>,
    RequestPath((app, connection)): RequestPath<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    registry.remove_official_connection(app, connection).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list(Extension(registry): Extension<Registry>) -> Result<Json<Vec<AppDetail>>, ApiError> {
    Ok(Json(registry.list().await?))
}

async fn detail(
    Extension(registry): Extension<Registry>,
    RequestPath(id): RequestPath<Uuid>,
) -> Result<Json<AppDetail>, ApiError> {
    Ok(Json(registry.detail(id).await?))
}

async fn create(
    Extension(registry): Extension<Registry>,
    RequestJson(input): RequestJson<SaveInput>,
) -> Result<(StatusCode, Json<AppDetail>), ApiError> {
    Ok((StatusCode::CREATED, Json(registry.save(None, input).await?)))
}

async fn update(
    Extension(registry): Extension<Registry>,
    RequestPath(id): RequestPath<Uuid>,
    RequestJson(input): RequestJson<SaveInput>,
) -> Result<Json<AppDetail>, ApiError> {
    Ok(Json(registry.save(Some(id), input).await?))
}

async fn remove(
    Extension(registry): Extension<Registry>,
    RequestPath(id): RequestPath<Uuid>,
) -> Result<StatusCode, ApiError> {
    registry.delete(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

impl From<SettingsError> for ApiError {
    fn from(error: SettingsError) -> Self {
        use DaemonProblem as Code;
        use SettingsError as Error;

        let (status, problem, message) = match error {
            Error::InvalidField {
                problem,
                field,
                message,
            } => {
                return Self::field(StatusCode::BAD_REQUEST, problem, message, field);
            }
            Error::Storage(error) => return store_error(error),
            Error::AppNotFound => (
                StatusCode::NOT_FOUND,
                Code::McpAppNotFound,
                "MCP app not found",
            ),
            Error::ConnectionNotFound => (
                StatusCode::NOT_FOUND,
                Code::McpConnectionNotFound,
                "MCP connection not found",
            ),
            Error::AttemptNotFound => (
                StatusCode::NOT_FOUND,
                Code::McpAuthorizationAttemptNotFound,
                "MCP authorization attempt not found",
            ),
            Error::OfficialSettingsManaged => (
                StatusCode::CONFLICT,
                Code::McpOfficialSettingsManaged,
                "Official apps manage their own endpoint and credentials.",
            ),
            Error::PairedDeviceRequired => (
                StatusCode::FORBIDDEN,
                Code::McpPairedDeviceRequired,
                "A paired device is required for MCP authorization.",
            ),
            Error::AuthorizationUnavailable(reason) => {
                let status = match reason {
                    AuthorizationUnavailable::Unconfigured => StatusCode::SERVICE_UNAVAILABLE,
                    AuthorizationUnavailable::Unsupported => StatusCode::NOT_IMPLEMENTED,
                };
                return Self(status, Problem::Coded(reason.problem()));
            }
            Error::OauthConfigurationInvalid(message) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Code::McpOauthConfigurationInvalid,
                message,
            ),
            Error::ConnectionEndpointChanged => (
                StatusCode::CONFLICT,
                Code::McpConnectionEndpointChanged,
                "This connection uses a previous endpoint. Disconnect it before connecting the current app.",
            ),
            Error::CallbackInvalid => (
                StatusCode::BAD_REQUEST,
                Code::McpCallbackInvalid,
                "Invalid or expired MCP authorization response.",
            ),
            Error::AuthorizationInProgress => (
                StatusCode::CONFLICT,
                Code::McpAuthorizationInProgress,
                "An MCP authorization for this connection is already pending.",
            ),
            Error::AuthorizationBusy => (
                StatusCode::SERVICE_UNAVAILABLE,
                Code::McpAuthorizationBusy,
                "Another MCP authorization is starting or there are too many active attempts.",
            ),
            Error::AuthorizationStartFailed => (
                StatusCode::BAD_GATEWAY,
                Code::McpAuthorizationStartFailed,
                "Could not start authorization with the MCP provider.",
            ),
        };
        Self::coded(status, problem, message)
    }
}
