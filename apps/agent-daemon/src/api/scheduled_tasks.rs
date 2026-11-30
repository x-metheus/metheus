use axum::Json;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get};
use serde::Deserialize;
use tokio::sync::oneshot;
use uuid::Uuid;

use super::{
    ApiError, BOT_NOT_FOUND, ConversationCommand, Daemon, Problem, UNAVAILABLE, store_error,
};
use crate::store::scheduled_tasks::Plan;

pub(super) fn routes() -> Router<Daemon> {
    Router::new()
        .route("/bots/{bot}/scheduled-tasks", get(list))
        .route(
            "/bots/{bot}/scheduled-tasks/{id}",
            delete(remove).patch(toggle),
        )
}

async fn list(
    State(daemon): State<Daemon>,
    Path(bot): Path<Uuid>,
) -> Result<Json<Vec<Plan>>, ApiError> {
    if !daemon.store.bot_exists(bot).await.map_err(store_error)? {
        return Err(BOT_NOT_FOUND);
    }
    daemon
        .store
        .scheduled_plans(Some(bot))
        .await
        .map(Json)
        .map_err(store_error)
}

async fn remove(
    State(daemon): State<Daemon>,
    Path((bot, id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let (reply, result) = oneshot::channel();
    daemon
        .conversations
        .send(ConversationCommand::DeleteScheduled { bot, id, reply })
        .map_err(|_| UNAVAILABLE)?;
    status(result.await.map_err(|_| UNAVAILABLE)??)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Toggle {
    enabled: bool,
}

async fn toggle(
    State(daemon): State<Daemon>,
    Path((bot, id)): Path<(Uuid, Uuid)>,
    Json(Toggle { enabled }): Json<Toggle>,
) -> Result<StatusCode, ApiError> {
    let (reply, result) = oneshot::channel();
    daemon
        .conversations
        .send(ConversationCommand::ToggleScheduled {
            bot,
            id,
            enabled,
            reply,
        })
        .map_err(|_| UNAVAILABLE)?;
    status(result.await.map_err(|_| UNAVAILABLE)??)
}

fn status(found: bool) -> Result<StatusCode, ApiError> {
    if found {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError(
            StatusCode::NOT_FOUND,
            Problem::new("scheduled_task_not_found", "Scheduled Task not found"),
        ))
    }
}
