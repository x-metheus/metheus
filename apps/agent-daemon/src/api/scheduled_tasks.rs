use axum::Json;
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
use crate::store::scheduled_tasks::ScheduledTasksList;

pub(super) fn routes(routes: &mut super::Routes<'_>) {
    use super::Shared::Conversation;
    routes.both(Conversation, "/bots/{bot}/scheduled-tasks", get(list));
    routes.both(
        Conversation,
        "/bots/{bot}/scheduled-tasks/{id}",
        delete(remove).patch(toggle),
    );
    routes.both(
        Conversation,
        "/bots/{bot}/scheduled-tasks/failures/{run}",
        delete(dismiss_failure),
    );
}

async fn list(
    State(daemon): State<Daemon>,
    RequestPath(bot): RequestPath<Uuid>,
) -> Result<Json<ScheduledTasksList>, ApiError> {
    if !daemon.store.bot_exists(bot).await.map_err(store_error)? {
        return Err(BOT_NOT_FOUND);
    }
    daemon
        .store
        .scheduled_tasks_list(bot)
        .await
        .map(Json)
        .map_err(store_error)
}

async fn dismiss_failure(
    State(daemon): State<Daemon>,
    RequestPath((bot, run)): RequestPath<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    if !daemon.store.bot_exists(bot).await.map_err(store_error)? {
        return Err(BOT_NOT_FOUND);
    }
    daemon
        .store
        .dismiss_scheduled_run_failure(bot, run)
        .await
        .map_err(store_error)?;
    Ok(StatusCode::NO_CONTENT)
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
