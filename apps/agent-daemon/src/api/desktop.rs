//! Paired desktop transport. A connection ID is only valid for its own device.

use std::time::Duration;

use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Extension, Json};
use futures::StreamExt;
use metheus_protocol::target_device::{
    AuthorizationResponse, CHANNEL_PATH, Execution, MAX_RESULT_PAYLOAD_BYTES,
    NATIVE_CONFIRMATION_HEADER, NATIVE_CREDENTIAL_HEADER, Presence, TRUSTED_HTTPS_INGRESS_HEADER,
};
use ring::digest::Digest;
use subtle::ConstantTimeEq;
use uuid::Uuid;

use super::Daemon;
use super::pairing::PairedDevice;
use super::request::{RequestJson, RequestPath, RequestQuery};
use crate::desktop_tools::AuthorizeError;

pub(super) fn routes(routes: &mut super::Routes<'_>) {
    use super::Shared::{DesktopRegistration, Device};
    routes.both(DesktopRegistration, CHANNEL_PATH, get(connect));
    routes.both(Device, "/api/desktop-tools/{session}", delete(disconnect));
    routes.both(
        Device,
        "/api/desktop-tools/{session}/{call}/authorize",
        post(authorize),
    );
    routes.both(
        Device,
        "/api/desktop-tools/{session}/{call}",
        post(result).layer(DefaultBodyLimit::max(MAX_RESULT_PAYLOAD_BYTES)),
    );
}

// The operator's TLS terminator replaces this header with a private shared token.
fn trusted_https(headers: &HeaderMap, ingress: Option<Extension<Digest>>) -> bool {
    let mut proof = headers.get_all(TRUSTED_HTTPS_INGRESS_HEADER).into_iter();
    match (ingress, proof.next(), proof.next()) {
        (Some(Extension(expected)), Some(value), None) => value.to_str().is_ok_and(|value| {
            bool::from(crate::token_digest(value).as_ref().ct_eq(expected.as_ref()))
        }),
        _ => false,
    }
}

async fn native_consent(
    daemon: &Daemon,
    device: Uuid,
    headers: &HeaderMap,
    ingress: Option<Extension<Digest>>,
) -> bool {
    if !trusted_https(headers, ingress) {
        return false;
    }
    let mut proof = headers.get_all(NATIVE_CREDENTIAL_HEADER).into_iter();
    let (Some(value), None) = (proof.next(), proof.next()) else {
        return false;
    };
    let Ok(value) = value.to_str() else {
        return false;
    };
    match daemon
        .store
        .authenticate_native_credential(device, crate::token_digest(value))
        .await
    {
        Ok(authenticated) => authenticated,
        Err(error) => {
            let _ = super::store_error(error);
            false
        }
    }
}

async fn connect(
    State(daemon): State<Daemon>,
    Extension(PairedDevice(device)): Extension<PairedDevice>,
    RequestQuery(presence): RequestQuery<Presence>,
    ingress: Option<Extension<Digest>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let credentials =
        presence.credentials && native_consent(&daemon, device, &headers, ingress).await;
    let events = daemon
        .desktops
        .connect(device, presence.platform, credentials);
    Sse::new(events.map(super::sse_event))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(5)))
}

async fn disconnect(
    State(daemon): State<Daemon>,
    Extension(PairedDevice(device)): Extension<PairedDevice>,
    RequestPath(session): RequestPath<Uuid>,
) -> StatusCode {
    status(daemon.desktops.disconnect(device, session))
}

async fn authorize(
    State(daemon): State<Daemon>,
    Extension(PairedDevice(device)): Extension<PairedDevice>,
    RequestPath((session, call)): RequestPath<(Uuid, Uuid)>,
    ingress: Option<Extension<Digest>>,
    headers: HeaderMap,
) -> Response {
    let native_approved = native_consent(&daemon, device, &headers, ingress).await;
    let confirmation_headers = headers.get_all(NATIVE_CONFIRMATION_HEADER);
    let mut confirmation = confirmation_headers.iter();
    let confirmation = match (confirmation.next(), confirmation.next()) {
        (None, None) => None,
        (Some(value), None) => {
            let Some(id) = value
                .to_str()
                .ok()
                .and_then(|value| Uuid::parse_str(value).ok())
            else {
                return StatusCode::NOT_FOUND.into_response();
            };
            Some(id)
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let outcome = match daemon
        .desktops
        .authorize(device, session, call, native_approved, confirmation)
        .await
    {
        Ok(None) => AuthorizationResponse::Authorized,
        Ok(Some(payload)) => AuthorizationResponse::Credentials(payload),
        Err(AuthorizeError::Unavailable) => AuthorizationResponse::Unavailable,
        Err(AuthorizeError::CredentialsChanged) => AuthorizationResponse::Conflict,
        Err(AuthorizeError::VaultProtection(error)) => {
            let super::ApiError(_, problem) = error.into();
            AuthorizationResponse::VaultProtection(problem)
        }
    };
    let status = StatusCode::from_u16(outcome.status_code()).expect("native authorization status");
    match outcome {
        AuthorizationResponse::Credentials(payload) => (status, Json(payload)).into_response(),
        AuthorizationResponse::VaultProtection(problem) => (status, Json(problem)).into_response(),
        _ => status.into_response(),
    }
}

async fn result(
    State(daemon): State<Daemon>,
    Extension(PairedDevice(device)): Extension<PairedDevice>,
    RequestPath((session, call)): RequestPath<(Uuid, Uuid)>,
    RequestJson(execution): RequestJson<Execution>,
) -> StatusCode {
    status(daemon.desktops.result(device, session, call, execution))
}

fn status(found: bool) -> StatusCode {
    if found {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}
