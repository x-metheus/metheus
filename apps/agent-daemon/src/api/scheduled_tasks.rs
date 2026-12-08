use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{delete, get};
use serde::Deserialize;
use uuid::Uuid;

use super::{
    ApiError, BOT_NOT_FOUND, Daemon, DaemonProblem,
    request::{RequestJson, RequestPath},
    store_error,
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
    RequestPath(bot): RequestPath<Uuid>,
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
    RequestPath((bot, id)): RequestPath<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    status(daemon.conversations.delete_scheduled(bot, id).await?)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Toggle {
    enabled: bool,
}

async fn toggle(
    State(daemon): State<Daemon>,
    RequestPath((bot, id)): RequestPath<(Uuid, Uuid)>,
    RequestJson(Toggle { enabled }): RequestJson<Toggle>,
) -> Result<StatusCode, ApiError> {
    status(
        daemon
            .conversations
            .toggle_scheduled(bot, id, enabled)
            .await?,
    )
}

fn status(found: bool) -> Result<StatusCode, ApiError> {
    if found {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::coded(
            StatusCode::NOT_FOUND,
            DaemonProblem::ScheduledTaskNotFound,
            "Scheduled Task not found",
        ))
    }
}
