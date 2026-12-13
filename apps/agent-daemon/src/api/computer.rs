//! Control is scoped to a live, paired SSE subscription. A device token alone
//! cannot operate a screen, even if another connection uses the same token.

use std::time::Duration;

use axum::{
    Extension, Json,
    extract::{Request, State},
    http::{Method, StatusCode, Version, header},
    response::{
        IntoResponse, Response,
        sse::{KeepAlive, Sse},
    },
    routing::{get, post},
};
use futures::StreamExt;
use hyper_util::rt::TokioIo;
use metheus_daemon_core::bot_computer::{Action, BotComputerStatus, ControlError};
use metheus_protocol::RFB_UPGRADE;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    ApiError, BOT_NOT_FOUND, BotCapabilities, Daemon, PairedDevice, RequestJson, RequestPath,
    pairing::Revocation, request::RequestQuery, sse_event, store_error,
};

pub(super) fn routes(routes: &mut super::Routes<'_>) {
    use super::Shared::Device;
    routes.both(
        Device,
        "/bots/{bot}/computer/control",
        get(connect).post(change),
    );
    routes.both(Device, "/bots/{bot}/computer/controller", get(connect));
    routes.both(Device, "/bots/{bot}/computer/cancel", post(cancel));
    routes.both(Device, "/bots/{bot}/computer/open", post(open));
    routes.both(Device, "/bots/{bot}/computer/thumbnail", get(thumbnail));
    routes.both(Device, "/bots/{bot}/computer/watch", get(watch));
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelHelp {
    request: Uuid,
}

async fn cancel(
    State(daemon): State<Daemon>,
    RequestPath(bot): RequestPath<Uuid>,
    RequestJson(cancel): RequestJson<CancelHelp>,
) -> Result<StatusCode, ApiError> {
    if !daemon.store.bot_exists(bot).await.map_err(store_error)? {
        return Err(BOT_NOT_FOUND);
    }
    Ok(
        match daemon.computer.cancel_help(bot, cancel.request).await {
            Ok(()) => StatusCode::NO_CONTENT,
            Err(ControlError::Conflict) => StatusCode::CONFLICT,
            Err(ControlError::Unavailable) => StatusCode::SERVICE_UNAVAILABLE,
        },
    )
}

async fn open(
    State(daemon): State<Daemon>,
    RequestPath(bot): RequestPath<Uuid>,
) -> Result<Json<BotCapabilities>, ApiError> {
    if !daemon.store.bot_exists(bot).await.map_err(store_error)? {
        return Err(BOT_NOT_FOUND);
    }
    let (bot_computer, screen) = match daemon.computer.open_screen(bot).await {
        Ok(screen) => (BotComputerStatus::Available, Some(screen)),
        Err(status) => (status, None),
    };
    Ok(Json(BotCapabilities {
        bot_computer,
        screen,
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Watch {
    connection: Option<Uuid>,
    revision: Option<Uuid>,
}

async fn watch(
    State(daemon): State<Daemon>,
    Extension(PairedDevice(device)): Extension<PairedDevice>,
    RequestQuery(query): RequestQuery<Watch>,
    Extension(Revocation(mut revoked)): Extension<Revocation>,
    RequestPath(bot): RequestPath<Uuid>,
    request: Request,
) -> Result<Response, ApiError> {
    let grant = match (query.connection, query.revision) {
        (None, None) => None,
        (Some(connection), Some(revision)) => Some((connection, revision)),
        _ => return Ok(StatusCode::BAD_REQUEST.into_response()),
    };
    let headers = request.headers();
    if request.method() != Method::GET
        || request.version() != Version::HTTP_11
        || !headers
            .get(header::UPGRADE)
            .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(RFB_UPGRADE.as_bytes()))
        || !headers.get_all(header::CONNECTION).iter().any(|v| {
            v.to_str().is_ok_and(|s| {
                s.split(',')
                    .any(|token| token.trim().eq_ignore_ascii_case("upgrade"))
            })
        })
    {
        return Ok(StatusCode::BAD_REQUEST.into_response());
    }
    if !daemon.store.bot_exists(bot).await.map_err(store_error)? {
        return Err(BOT_NOT_FOUND);
    }
    let upgrade = hyper::upgrade::on(request);
    let computer = daemon.computer;
    tokio::spawn(async move {
        tokio::select! {
            biased;
            _ = revoked.changed() => (),
            _ = async {
                if let Ok(stream) = upgrade.await {
                    computer.watch_screen(bot, device, grant, TokioIo::new(stream)).await;
                }
            } => (),
        }
    });
    Ok((
        StatusCode::SWITCHING_PROTOCOLS,
        [
            (header::CONNECTION, "upgrade"),
            (header::UPGRADE, RFB_UPGRADE),
        ],
    )
        .into_response())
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
