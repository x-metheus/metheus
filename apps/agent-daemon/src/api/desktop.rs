//! Paired desktop transport. A connection ID is only valid for its own device.

use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Extension, Router};
use ring::digest::Digest;
use serde::Deserialize;
use subtle::ConstantTimeEq;
use uuid::Uuid;

use super::Daemon;
use super::pairing::PairedDevice;
use super::request::{RequestJson, RequestPath, RequestQuery};
use crate::desktop_tools::{AuthorizeError, Execution, Platform};

pub(super) fn routes() -> Router<Daemon> {
    Router::new()
        .route("/api/desktop-tools", get(connect))
        .route("/api/desktop-tools/{session}", delete(disconnect))
        .route(
            "/api/desktop-tools/{session}/{call}/authorize",
            post(authorize),
        )
        .route(
            "/api/desktop-tools/{session}/{call}",
            post(result).layer(DefaultBodyLimit::max(6 * 1024 * 1024)),
        )
}

#[derive(Deserialize)]
struct Presence {
    platform: Option<Platform>,
    #[serde(default)]
    credentials: bool,
}

// The operator's TLS terminator replaces this header with a private shared token.
fn trusted_https(headers: &HeaderMap, ingress: Option<Extension<Digest>>) -> bool {
    let mut proof = headers
        .get_all("x-metheus-desktop-https-ingress")
        .into_iter();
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
    let mut proof = headers.get_all("x-metheus-native-credential").into_iter();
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
    daemon
        .desktops
        .connect(device, presence.platform, credentials)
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
    let confirmation_headers = headers.get_all("x-metheus-native-confirmation");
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
    match daemon
        .desktops
        .authorize(device, session, call, native_approved, confirmation)
        .await
    {
        Ok(None) => StatusCode::NO_CONTENT.into_response(),
        Ok(Some(payload)) => {
            ([(header::CONTENT_TYPE, "application/json")], payload).into_response()
        }
        Err(AuthorizeError::Unavailable) => StatusCode::NOT_FOUND.into_response(),
        Err(AuthorizeError::CredentialsChanged) => StatusCode::CONFLICT.into_response(),
        Err(AuthorizeError::VaultProtection(error)) => super::ApiError::from(error).into_response(),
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
