//! Control is scoped to a live, paired SSE subscription. A device token alone
//! cannot operate a screen, even if another connection uses the same token.

use std::time::Duration;

use axum::{
    Extension, Router,
    extract::State,
    http::StatusCode,
    response::{
        IntoResponse, Response,
        sse::{KeepAlive, Sse},
    },
    routing::get,
};
use futures::StreamExt;
use metheus_daemon_core::bot_computer::{Action, ControlError};
use serde::Deserialize;
use uuid::Uuid;

use super::{
    ApiError, BOT_NOT_FOUND, Daemon, PairedDevice, RequestJson, RequestPath, sse_event, store_error,
};

pub(super) fn routes() -> Router<Daemon> {
    Router::new().route("/bots/{bot}/computer/control", get(connect).post(change))
}

async fn connect(
    State(daemon): State<Daemon>,
    Extension(PairedDevice(device)): Extension<PairedDevice>,
    RequestPath(bot): RequestPath<Uuid>,
) -> Result<Response, ApiError> {
    if !daemon.store.bot_exists(bot).await.map_err(store_error)? {
        return Err(BOT_NOT_FOUND);
    }
    let Some(events) = daemon.computer.connect(bot, device) else {
        return Ok(StatusCode::NOT_FOUND.into_response());
    };
    Ok(Sse::new(events.map(sse_event))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(5)))
        .into_response())
}

#[derive(Deserialize)]
struct Change {
    connection: Uuid,
    revision: Uuid,
    #[serde(flatten)]
    action: Action,
}

async fn change(
    State(daemon): State<Daemon>,
    Extension(PairedDevice(device)): Extension<PairedDevice>,
    RequestPath(bot): RequestPath<Uuid>,
    RequestJson(change): RequestJson<Change>,
) -> Result<StatusCode, ApiError> {
    if !daemon.store.bot_exists(bot).await.map_err(store_error)? {
        return Err(BOT_NOT_FOUND);
    }
    let success = match change.action {
        Action::Input { .. } => StatusCode::NO_CONTENT,
        Action::Takeover | Action::Handback => StatusCode::ACCEPTED,
    };
    Ok(
        match daemon
            .computer
            .change(
                bot,
                device,
                change.connection,
                change.revision,
                change.action,
            )
            .await
        {
            Ok(()) => success,
            Err(ControlError::Conflict) => StatusCode::CONFLICT,
            Err(ControlError::Unavailable) => StatusCode::SERVICE_UNAVAILABLE,
        },
    )
}
