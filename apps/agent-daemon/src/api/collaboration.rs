//! A device supplies only the action and the version it saw. The writer
//! rechecks the pairing and frozen scope in the transition transaction.

use axum::extract::State;
use axum::http::StatusCode;
use axum::{Extension, Json};
use metheus_protocol::collaboration::{CollaborationAction, CollaborationDecision};
use metheus_protocol::library::SourceLink;
use uuid::Uuid;

use super::request::{RequestJson, RequestPath};
use super::{ApiError, Daemon, DaemonProblem, PairedDevice, store_error};
use crate::store::collaboration::Action;

pub(super) async fn respond(
    State(daemon): State<Daemon>,
    Extension(PairedDevice(desktop)): Extension<PairedDevice>,
    RequestPath((bot, id)): RequestPath<(Uuid, Uuid)>,
    RequestJson(input): RequestJson<CollaborationDecision>,
) -> Result<StatusCode, ApiError> {
    let action = match input.action {
        CollaborationAction::Approve => Action::Approve,
        CollaborationAction::Decline => Action::Decline,
        CollaborationAction::Cancel => Action::Cancel,
        CollaborationAction::CancelGroup => Action::CancelGroup,
    };
    daemon
        .conversations
        .collaboration_action(desktop, bot, id, input.version, action)
        .await?
        .map(|_| StatusCode::ACCEPTED)
        .map_err(|_| unavailable(StatusCode::CONFLICT))
}

pub(super) async fn destination(
    State(daemon): State<Daemon>,
    RequestPath((bot, id)): RequestPath<(Uuid, Uuid)>,
) -> Result<Json<SourceLink>, ApiError> {
    daemon
        .store
        .collaboration_destination(bot, id)
        .await
        .map_err(store_error)?
        .map(Json)
        .ok_or_else(|| unavailable(StatusCode::NOT_FOUND))
}

fn unavailable(status: StatusCode) -> ApiError {
    ApiError::coded(
        status,
        DaemonProblem::CollaborationStale,
        "This Collaboration Request has changed or is no longer available.",
    )
}
