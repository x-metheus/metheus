//! Control is scoped to a live, paired SSE subscription. A device token alone
//! cannot operate a screen, even if another connection uses the same token.

use std::time::Duration;

use axum::{
    Extension, Json, Router,
    extract::State,
    http::StatusCode,
    response::{
        IntoResponse, Response,
        sse::{KeepAlive, Sse},
    },
    routing::{get, post},
};
use futures::StreamExt;
use metheus_daemon_core::bot_computer::{Action, BotComputerStatus, ControlError, ControlFeed};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    ApiError, BOT_NOT_FOUND, BotCapabilities, Daemon, PairedDevice, RequestJson, RequestPath,
    sse_event, store_error,
};

pub(super) fn routes() -> Router<Daemon> {
    Router::new()
        .route(
            "/bots/{bot}/computer/control",
            get(connect)
                .post(change)
                .layer(Extension(ControlFeed::Status)),
        )
        .route(
            "/bots/{bot}/computer/controller",
            get(connect).layer(Extension(ControlFeed::WithFrames)),
        )
        .route("/bots/{bot}/computer/cancel", post(cancel))
        .route("/bots/{bot}/computer/open", post(open))
        .route("/bots/{bot}/computer/thumbnail", get(thumbnail))
        .route("/bots/{bot}/computer/watch", get(watch))
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Cancel {
    Open(super::QueuedOpen),
    Help { request: Uuid },
}

async fn cancel(
    State(daemon): State<Daemon>,
    RequestPath(bot): RequestPath<Uuid>,
    Extension(PairedDevice(device)): Extension<PairedDevice>,
    RequestJson(cancel): RequestJson<Cancel>,
) -> Result<StatusCode, ApiError> {
    if !daemon.store.bot_exists(bot).await.map_err(store_error)? {
        return Err(BOT_NOT_FOUND);
    }
    let result = match cancel {
        Cancel::Help { request } => daemon.computer.cancel_help(bot, request).await,
        Cancel::Open(ticket) => daemon.computer.cancel_open(bot, device, ticket).await,
    };
    Ok(match result {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(ControlError::Conflict) => StatusCode::CONFLICT,
        Err(ControlError::Unavailable) => StatusCode::SERVICE_UNAVAILABLE,
    })
}

async fn open(
    State(daemon): State<Daemon>,
    Extension(PairedDevice(device)): Extension<PairedDevice>,
    RequestPath(bot): RequestPath<Uuid>,
) -> Result<Json<BotCapabilities>, ApiError> {
    if !daemon.store.bot_exists(bot).await.map_err(store_error)? {
        return Err(BOT_NOT_FOUND);
    }
    let (bot_computer, screen, queue) = match daemon.computer.open_for_device(bot, device).await {
        Ok((screen, queue)) => (BotComputerStatus::Available, Some(screen), queue),
        Err(status) => (status, None, None),
    };
    Ok(Json(BotCapabilities {
        bot_computer,
        screen,
        queue,
    }))
}

#[derive(Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub(super) struct BotScreenPreview {
    bot_computer: BotComputerStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    jpeg: Option<String>,
}

async fn thumbnail(
    State(daemon): State<Daemon>,
    RequestPath(bot): RequestPath<Uuid>,
) -> Result<Json<BotScreenPreview>, ApiError> {
    if !daemon.store.bot_exists(bot).await.map_err(store_error)? {
        return Err(BOT_NOT_FOUND);
    }
    let (bot_computer, jpeg) = match daemon.computer.thumbnail(bot).await {
        Ok(jpeg) => (BotComputerStatus::Available, Some(jpeg)),
        Err(status) => (status, None),
    };
    Ok(Json(BotScreenPreview { bot_computer, jpeg }))
}

async fn watch(
    State(daemon): State<Daemon>,
    RequestPath(bot): RequestPath<Uuid>,
) -> Result<Response, ApiError> {
    if !daemon.store.bot_exists(bot).await.map_err(store_error)? {
        return Err(BOT_NOT_FOUND);
    }
    // This connection never enters the controller registry. The paired SSE
    // middleware drops its body (and private viewer socket) on revocation.
    let frames = daemon.computer.watch_screen(bot);
    Ok(Sse::new(frames.map(sse_event)).into_response())
}

async fn connect(
    State(daemon): State<Daemon>,
    Extension(feed): Extension<ControlFeed>,
    Extension(PairedDevice(device)): Extension<PairedDevice>,
    RequestPath(bot): RequestPath<Uuid>,
) -> Result<Response, ApiError> {
    if !daemon.store.bot_exists(bot).await.map_err(store_error)? {
        return Err(BOT_NOT_FOUND);
    }
    let Some(events) = daemon.computer.connect_feed(bot, device, feed) else {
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
        Action::Input { .. } | Action::Event { .. } => StatusCode::NO_CONTENT,
        Action::Assist { .. } | Action::Takeover | Action::Reopen | Action::Handback => {
            StatusCode::ACCEPTED
        }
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
