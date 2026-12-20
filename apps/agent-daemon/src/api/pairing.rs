//! Operator pairing and revocable, per-device authorization.

use std::{collections::HashMap, io, sync::Arc, time::SystemTime};

use axum::{
    Json,
    body::Body,
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{MethodRouter, get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures::{StreamExt, stream};
use metheus_daemon_instance::generate_token;
use metheus_protocol::{
    Health, MIN_CLIENT_PROTOCOL_VERSION, PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER, SERVICE,
};
use ring::digest::Digest;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::json;
use subtle::ConstantTimeEq;
use tokio::sync::{Mutex, watch};
use uuid::Uuid;

use super::{
    ApiError, Daemon, DaemonProblem, Local, Routes, Shared,
    request::{self, RequestJson, RequestPath},
    store_error,
};
use crate::store::{Device, Store};
use crate::token_digest as hash;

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

#[derive(Clone)]
pub(super) struct Revocation(pub(super) watch::Receiver<()>);

#[derive(Clone, Copy)]
pub(super) enum Access {
    Conversation,
    Settings,
    Device,
    Update,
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

    pub(super) fn protect(
        &self,
        routes: MethodRouter<Daemon>,
        access: Access,
    ) -> MethodRouter<Daemon> {
        // Authenticate unsupported methods (including OPTIONS) before Axum's 405 fallback.
        routes.layer(middleware::from_fn_with_state(
            (self.clone(), access),
            authorize,
        ))
    }
}

pub(super) fn routes(routes: &mut Routes<'_>) {
    routes.local(Local::Operator, "/api/pairing/codes", post(issue));
    routes.local(Local::Operator, "/api/devices/paired", get(devices));
    routes.local(Local::Operator, "/api/devices/targets", get(targets));
    routes.local(
        Local::Operator,
        "/api/devices/targets/{id}/operations",
        post(set_operations),
    );
    routes.local(
        Local::Operator,
        "/api/devices/paired/{id}/revoke",
        post(revoke),
    );
    routes.both(
        Shared::PairingExchange,
        "/api/pairing/exchange",
        post(exchange),
    );
    routes.both(Shared::Health, "/health", get(health));
}

async fn authorize(
    State((pairing, access)): State<(Pairing, Access)>,
    mut request: Request,
    next: Next,
) -> Response {
    if let Some(provided) = request::bearer_token(request.headers()).map(hash) {
        if !matches!(access, Access::Device | Access::Update)
            && bool::from(pairing.operator.as_ref().ct_eq(provided.as_ref()))
        {
            return uncached(next.run(request).await);
        }
        if !matches!(access, Access::Operator) {
            let mut sessions = pairing.sessions.lock().await;
            let authenticated = match access {
                Access::Update => pairing.store.authenticate_update_device(provided).await,
                _ => pairing.store.authenticate_device(provided).await,
            };
            match authenticated {
                Ok(Some(device)) => {
                    let mut versions = request.headers().get_all(PROTOCOL_VERSION_HEADER).iter();
                    let version = versions
                        .next()
                        .and_then(|value| value.to_str().ok())
                        .and_then(|value| value.parse::<u32>().ok());
                    if !matches!(access, Access::Update)
                        && (!version.is_some_and(|version| {
                            version == PROTOCOL_VERSION && version >= MIN_CLIENT_PROTOCOL_VERSION
                        }) || versions.next().is_some())
                    {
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
                    // Upgraded connections outlive the HTTP response body.
                    request.extensions_mut().insert(Revocation(revoked.clone()));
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

fn denied(access: Access) -> Response {
    let (code, message) = match access {
        Access::Conversation | Access::Settings | Access::Device | Access::Update => (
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

pub(super) async fn no_store(request: Request, next: Next) -> Response {
    uncached(next.run(request).await)
}

#[cfg(test)]
pub(super) fn register_response_types(types: specta::Types) -> specta::Types {
    types
        .register::<Health>()
        .register::<ProtocolMismatch>()
        .register::<Issued>()
        .register::<Paired>()
        .register::<Devices>()
}

#[derive(Serialize)]
#[cfg_attr(test, derive(specta::Type))]
struct ProtocolMismatch {
    code: &'static str,
    message: &'static str,
    #[serde(rename = "protocolVersion")]
    protocol_version: u32,
}

async fn health(State(daemon): State<Daemon>) -> Json<Health> {
    Json(Health {
        service: SERVICE.into(),
        instance_id: daemon.pairing.instance_id,
        protocol_version: PROTOCOL_VERSION,
    })
}

#[derive(Deserialize)]
struct Name {
    name: String,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename = "PairingCode", rename_all = "camelCase")]
struct Issued {
    code: String,
    #[cfg_attr(test, specta(type = specta_typescript::Number))]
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
    if metheus_daemon_core::execution_target::is_reserved_target_name(name) {
        return Err(ApiError::field(
            StatusCode::BAD_REQUEST,
            DaemonProblem::DeviceNameInvalid,
            "That target name is reserved for the Agent Daemon.",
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
    let code = pairing_secret(generate_pairing_code())?;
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
    #[serde(default, rename = "localInstanceId")]
    local_instance_id: Option<Uuid>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename = "PairingExchange")]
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
    let token = pairing_secret(generate_token())?;
    if input
        .local_instance_id
        .is_some_and(|id| id != daemon.pairing.instance_id)
    {
        return Err(ApiError::field(
            StatusCode::UNAUTHORIZED,
            DaemonProblem::PairingCodeRejected,
            "the local Agent Daemon identity does not match",
            "localInstanceId",
        ));
    }
    let device = daemon
        .store
        .exchange_pairing_code_for_target(
            hash(input.code.trim()),
            hash(&token),
            input.native_credential_digest,
            now(),
            input.local_instance_id,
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

async fn targets(State(daemon): State<Daemon>) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    let targets = daemon
        .desktops
        .target_snapshot_with_settings()
        .await
        .map_err(|_| {
            ApiError::coded(
                StatusCode::INTERNAL_SERVER_ERROR,
                DaemonProblem::StorageFailed,
                "could not read Target Device settings",
            )
        })?;
    Ok(Json(
        targets
            .into_iter()
            .map(|target| {
                json!({
                    "id": target.id,
                    "name": target.name,
                    "account": target.account,
                    "accessibleScope": target.accessible_scope,
                    "operationsEnabled": target.enabled,
                    "online": target.online,
                    "local": target.local,
                    "platform": target.platform,
                })
            })
            .collect(),
    ))
}

#[derive(Deserialize)]
struct OperationsUpdate {
    enabled: bool,
}

async fn set_operations(
    State(daemon): State<Daemon>,
    RequestPath(device): RequestPath<Uuid>,
    RequestJson(input): RequestJson<OperationsUpdate>,
) -> Result<StatusCode, ApiError> {
    daemon
        .desktops
        .set_operations_enabled(device, input.enabled)
        .await
        .map_err(|_| {
            ApiError::coded(
                StatusCode::INTERNAL_SERVER_ERROR,
                DaemonProblem::StorageFailed,
                "could not read Target Device settings",
            )
        })?;
    Ok(StatusCode::NO_CONTENT)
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
        daemon.computer.disconnect_device(device);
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
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename = "PairedDevices")]
struct Devices {
    devices: Vec<Device>,
}

fn now() -> u64 {
    SystemTime::UNIX_EPOCH
        .elapsed()
        .unwrap_or_default()
        .as_secs()
}

fn generate_pairing_code() -> io::Result<String> {
    let mut bytes = zeroize::Zeroizing::new([0; 16]);
    SystemRandom::new()
        .fill(bytes.as_mut())
        .map_err(|_| io::Error::other("system_random_unavailable"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes.as_ref()))
}

fn pairing_secret(secret: io::Result<String>) -> Result<String, ApiError> {
    secret.map_err(|error| {
        tracing::error!(error_code = "request_pairing_secret_failed", %error, "Could not generate a pairing secret");
        ApiError::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            DaemonProblem::RequestPairingSecretFailed,
            "could not generate a secure secret for pairing",
        )
    })
}
