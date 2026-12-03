//! Paired desktop transport. A connection ID is only valid for its own device.

use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use uuid::Uuid;

use super::Daemon;
use super::pairing::PairedDevice;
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

async fn connect(
    State(daemon): State<Daemon>,
    Extension(PairedDevice(device)): Extension<PairedDevice>,
    Query(presence): Query<Presence>,
) -> impl IntoResponse {
    daemon
        .desktops
        .connect(device, presence.platform, presence.credentials)
}

async fn disconnect(
    State(daemon): State<Daemon>,
    Extension(PairedDevice(device)): Extension<PairedDevice>,
    Path(session): Path<Uuid>,
) -> StatusCode {
    status(daemon.desktops.disconnect(device, session))
}

async fn authorize(
    State(daemon): State<Daemon>,
    Extension(PairedDevice(device)): Extension<PairedDevice>,
    Path((session, call)): Path<(Uuid, Uuid)>,
) -> Response {
    match daemon.desktops.authorize(device, session, call).await {
        Ok(None) => StatusCode::NO_CONTENT.into_response(),
        Ok(Some(payload)) => {
            ([(header::CONTENT_TYPE, "application/json")], payload).into_response()
        }
        Err(AuthorizeError::Unavailable) => StatusCode::NOT_FOUND.into_response(),
        Err(AuthorizeError::CredentialsChanged) => StatusCode::CONFLICT.into_response(),
    }
}

async fn result(
    State(daemon): State<Daemon>,
    Extension(PairedDevice(device)): Extension<PairedDevice>,
    Path((session, call)): Path<(Uuid, Uuid)>,
    Json(execution): Json<Execution>,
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
