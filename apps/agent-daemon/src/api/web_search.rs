//! Settings routes for public Web Search providers.

use axum::extract::{State, rejection::JsonRejection};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};

use crate::store::web_search::{Input, Status, Update};

use super::{ApiError, Daemon, Problem, settings_storage_error};

pub(super) fn routes() -> Router<Daemon> {
    Router::new().route("/settings/web-search", get(read).put(write))
}

async fn read(State(daemon): State<Daemon>) -> Result<Json<Status>, ApiError> {
    daemon
        .store
        .web_search_status()
        .await
        .map(Json)
        .map_err(|error| settings_storage_error(&error))
}

async fn write(
    State(daemon): State<Daemon>,
    input: Result<Json<Input>, JsonRejection>,
) -> Result<Json<Status>, ApiError> {
    let Json(input) = input.map_err(|error| {
        ApiError(
            error.status(),
            Problem::new(
                "invalid_settings",
                "expected valid Web Search Settings JSON",
            ),
        )
    })?;
    match daemon
        .store
        .update_web_search(input)
        .await
        .map_err(|error| settings_storage_error(&error))?
    {
        Update::Saved(status) => Ok(Json(status)),
        Update::InvalidKey => Err(ApiError(
            StatusCode::BAD_REQUEST,
            Problem::new(
                "invalid_api_key",
                "Web Search API keys must be printable ASCII",
            ),
        )),
        Update::UnconfiguredDefault => Err(ApiError(
            StatusCode::BAD_REQUEST,
            Problem::new(
                "invalid_default_provider",
                "defaultProvider must have a saved Web Search API key",
            ),
        )),
    }
}
