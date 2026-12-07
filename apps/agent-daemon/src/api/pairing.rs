//! Operator pairing and revocable, per-device authorization.

use std::{collections::HashMap, sync::Arc, time::SystemTime};

use axum::{
    Extension, Json, Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures::{StreamExt, stream};
use metheus_daemon_instance::{Health, PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER, SERVICE};
use ring::digest::Digest;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tokio::sync::{Mutex, watch};
use uuid::Uuid;

use super::{
    ApiError, Daemon, DaemonProblem,
    request::{RequestJson, RequestPath},
    store_error,
};
use crate::managed_session::ManagedBootId;
use crate::store::{Device, Store};
use crate::{random_secret, token_digest as hash};

const PAIRING_TTL_SECS: u64 = 600;
const DEVICE_NAME_MAX_BYTES: u32 = 120;

#[derive(Clone)]
pub(super) struct Pairing {
    store: Store,
    operator: Digest,
    instance_id: Uuid,
    sessions: Arc<Mutex<HashMap<Uuid, watch::Sender<()>>>>,
}

#[derive(Clone, Copy)]
pub(super) struct PairedDevice(pub(super) Uuid);

#[derive(Clone, Copy)]
pub(super) enum Access {
    Conversation,
    Settings,
    Device,
    Operator,
}

impl Pairing {
    pub(super) fn new(store: Store, operator: Digest, instance_id: Uuid) -> Self {
        Self {
            store,
            operator,
            instance_id,
            sessions: Arc::default(),
        }
    }

    pub(super) fn protect(&self, routes: Router<Daemon>, access: Access) -> Router<Daemon> {
        routes.route_layer(middleware::from_fn_with_state(
            (self.clone(), access),
            authorize,
        ))
    }

    pub(super) fn routes(&self) -> Router<Daemon> {
        self.protect(
            Router::new()
                .route("/api/pairing/codes", post(issue))
                .route("/api/devices/paired", get(devices))
                .route("/api/devices/paired/{id}/revoke", post(revoke)),
            Access::Operator,
        )
        .route("/api/pairing/exchange", post(exchange))
        .route("/health", get(health))
        .route_layer(middleware::from_fn(no_store))
    }
}

async fn authorize(
    State((pairing, access)): State<(Pairing, Access)>,
    mut request: Request,
    next: Next,
) -> Response {
    if let Some(provided) = bearer(request.headers()) {
        if !matches!(access, Access::Device)
            && bool::from(pairing.operator.as_ref().ct_eq(provided.as_ref()))
        {
            return uncached(next.run(request).await);
        }
        if !matches!(access, Access::Operator) {
            let mut sessions = pairing.sessions.lock().await;
            match pairing.store.authenticate_device(provided).await {
                Ok(Some(device)) => {
                    let mut versions = request.headers().get_all(PROTOCOL_VERSION_HEADER).iter();
                    let version = versions
                        .next()
                        .and_then(|value| value.to_str().ok())
                        .and_then(|value| value.parse::<u32>().ok());
                    if version != Some(PROTOCOL_VERSION) || versions.next().is_some() {
                        return uncached(
                            (
                                StatusCode::CONFLICT,
                                Json(ProtocolMismatch {
                                    code: "protocol_version_mismatch",
                                    message: "the desktop and Agent Daemon protocol versions must match",
                                    protocol_version: PROTOCOL_VERSION,
                                }),
                            )
                                .into_response(),
                        );
                    }
                    let mut revoked = sessions
                        .entry(device)
                        .or_insert_with(|| watch::channel(()).0)
                        .subscribe();
                    drop(sessions);
                    request.extensions_mut().insert(PairedDevice(device));
                    let mut response = tokio::select! {
                        biased;
                        _ = revoked.changed() => return denied(access),
                        response = next.run(request) => response,
                    };
                    if response
                        .headers()
                        .get(header::CONTENT_TYPE)
                        .is_some_and(|value| value == "text/event-stream")
                    {
                        let (parts, body) = response.into_parts();
                        response = Response::from_parts(
                            parts,
                            Body::from_stream(stream::unfold(
                                (body.into_data_stream(), revoked),
                                |(mut body, mut revoked)| async move {
                                    tokio::select! {
                                        biased;
                                        _ = revoked.changed() => None,
                                        item = body.next() => item.map(|item| (item, (body, revoked))),
                                    }
                                },
                            )),
                        );
                    }
                    return uncached(response);
                }
                Ok(None) => {}
                Err(error) => return uncached(store_error(error).into_response()),
            }
        }
    }
    denied(access)
}

fn bearer(headers: &HeaderMap) -> Option<Digest> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case("Bearer").then(|| hash(token))
}

fn denied(access: Access) -> Response {
    let (code, message) = match access {
        Access::Conversation | Access::Settings | Access::Device => (
            DaemonProblem::DevicePairingRequired,
            "a valid paired device bearer token is required",
        ),
        Access::Operator => (
            DaemonProblem::DeviceOperatorTokenRequired,
            "a valid Agent Daemon operator bearer token is required",
        ),
    };
    let mut response = ApiError::coded(StatusCode::UNAUTHORIZED, code, message).into_response();
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    uncached(response)
}

fn uncached(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn no_store(request: Request, next: Next) -> Response {
    uncached(next.run(request).await)
}

#[derive(Serialize)]
struct ProtocolMismatch {
    code: &'static str,
    message: &'static str,
    #[serde(rename = "protocolVersion")]
    protocol_version: u32,
}

async fn health(
    State(daemon): State<Daemon>,
    boot: Option<Extension<ManagedBootId>>,
) -> Json<Health> {
    Json(Health {
        service: SERVICE.into(),
        instance_id: daemon.pairing.instance_id,
        protocol_version: PROTOCOL_VERSION,
        managed_boot_id: boot.map(|Extension(boot)| boot.0),
    })
}

#[derive(Deserialize)]
struct Name {
    name: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Issued {
    code: String,
    expires_at: u64,
}

async fn issue(
    State(daemon): State<Daemon>,
    RequestJson(input): RequestJson<Name>,
) -> Result<Json<Issued>, ApiError> {
    let name = input.name.trim();
    if name.is_empty() {
        return Err(ApiError::field(
            StatusCode::BAD_REQUEST,
            DaemonProblem::DeviceNameRequired,
            "Enter a device name.",
            "name",
        ));
    }
    if name.len() > DEVICE_NAME_MAX_BYTES as usize {
        return Err(ApiError::field(
            StatusCode::BAD_REQUEST,
            DaemonProblem::DeviceNameTooLong {
                max_bytes: DEVICE_NAME_MAX_BYTES,
            },
            "Enter a device name of up to 120 bytes.",
            "name",
        ));
    }
    if name.chars().any(char::is_control) {
        return Err(ApiError::field(
            StatusCode::BAD_REQUEST,
            DaemonProblem::DeviceNameInvalid,
            "Device names must not contain control characters.",
            "name",
        ));
    }
    let code = secret::<16>()?;
    let now = now();
    let expires_at = now + PAIRING_TTL_SECS;
    daemon
        .store
        .issue_pairing_code(hash(&code), name.to_owned(), now, expires_at)
        .await
        .map_err(store_error)?;
    Ok(Json(Issued { code, expires_at }))
}

#[derive(Deserialize)]
struct Exchange {
    code: String,
    #[serde(default, rename = "nativeCredentialDigest")]
    native_credential_digest: Option<[u8; 32]>,
}

#[derive(Serialize)]
struct Paired {
    token: String,
    device: Device,
    #[serde(
        rename = "nativeCredentialEnrolled",
        skip_serializing_if = "Option::is_none"
    )]
    native_credential_enrolled: Option<bool>,
}

async fn exchange(
    State(daemon): State<Daemon>,
    RequestJson(input): RequestJson<Exchange>,
) -> Result<Json<Paired>, ApiError> {
    let token = secret::<32>()?;
    let device = daemon
        .store
        .exchange_pairing_code(
            hash(input.code.trim()),
            hash(&token),
            input.native_credential_digest,
            now(),
        )
        .await
        .map_err(store_error)?;
    let device = device.ok_or_else(|| {
        ApiError::field(
            StatusCode::UNAUTHORIZED,
            DaemonProblem::PairingCodeRejected,
            "the pairing code is invalid or expired",
            "code",
        )
    })?;
    Ok(Json(Paired {
        token,
        device,
        native_credential_enrolled: input.native_credential_digest.map(|_| true),
    }))
}

async fn devices(State(daemon): State<Daemon>) -> Result<Json<Devices>, ApiError> {
    Ok(Json(Devices {
        devices: daemon.store.paired_devices().await.map_err(store_error)?,
    }))
}

async fn revoke(
    State(daemon): State<Daemon>,
    RequestPath(device): RequestPath<Uuid>,
) -> Result<StatusCode, ApiError> {
    // Once requested, revocation closes live subscriptions even if the operator disconnects.
    let revoked = tokio::spawn(async move {
        let mut sessions = daemon.pairing.sessions.lock().await;
        let revoked = daemon.store.revoke_device(device, now()).await?;
        daemon.desktops.disconnect_device(device);
        sessions.remove(&device);
        Ok(revoked)
    })
    .await
    .map_err(|error| store_error(error.into()))?
    .map_err(store_error)?;
    if revoked {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::coded(
            StatusCode::NOT_FOUND,
            DaemonProblem::DeviceNotFound,
            "active paired device not found",
        ))
    }
}

#[derive(Serialize)]
struct Devices {
    devices: Vec<Device>,
}

fn now() -> u64 {
    SystemTime::UNIX_EPOCH
        .elapsed()
        .unwrap_or_default()
        .as_secs()
}

fn secret<const BYTES: usize>() -> Result<String, ApiError> {
    random_secret::<BYTES>().map_err(|error| {
        tracing::error!(code = "request_pairing_secret_failed", %error, "Could not generate a pairing secret");
        ApiError::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            DaemonProblem::RequestPairingSecretFailed,
            "could not generate a secure secret for pairing",
        )
    })
}

pub(super) async fn cors(request: Request, next: Next) -> Response {
    let origin = request
        .headers()
        .get(header::ORIGIN)
        .filter(|value| {
            matches!(
                value.as_bytes(),
                b"tauri://localhost"
                    | b"http://tauri.localhost"
                    | b"https://tauri.localhost"
                    | b"http://127.0.0.1:7322"
                    | b"http://localhost:7322"
            )
        })
        .cloned();
    let preflight = request.method() == axum::http::Method::OPTIONS
        && request
            .headers()
            .contains_key(header::ACCESS_CONTROL_REQUEST_METHOD);
    let mut response = if preflight {
        if origin.is_some() {
            StatusCode::NO_CONTENT
        } else {
            StatusCode::FORBIDDEN
        }
        .into_response()
    } else {
        next.run(request).await
    };
    let headers = response.headers_mut();
    headers.append(header::VARY, HeaderValue::from_static("Origin"));
    if let Some(origin) = origin {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        if preflight {
            headers.insert(
                header::ACCESS_CONTROL_ALLOW_METHODS,
                HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE"),
            );
            headers.insert(
                header::ACCESS_CONTROL_ALLOW_HEADERS,
                HeaderValue::from_static(
                    "authorization, content-type, last-event-id, x-metheus-protocol-version",
                ),
            );
            headers.insert(
                "access-control-allow-private-network",
                HeaderValue::from_static("true"),
            );
        }
    }
    response
}
