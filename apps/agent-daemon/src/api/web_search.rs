//! Settings routes for public Web Search providers.

use axum::extract::{State, rejection::JsonRejection};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};

use crate::store::web_search::{Input, Provider, Status, Update};

use super::{ApiError, Daemon, DaemonProblem, settings_request_invalid, settings_storage_error};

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
        settings_request_invalid(error.status(), "expected valid Web Search Settings JSON")
    })?;
    match daemon
        .store
        .update_web_search(input)
        .await
        .map_err(|error| settings_storage_error(&error))?
    {
        Update::Saved(status) => Ok(Json(status)),
        Update::InvalidKey(provider) => Err(ApiError::field(
            StatusCode::BAD_REQUEST,
            DaemonProblem::WebSearchApiKeyInvalid,
            "Web Search API keys must be nonempty printable ASCII without whitespace",
            match provider {
                Provider::Brave => "braveApiKey",
                Provider::Tavily => "tavilyApiKey",
            },
        )),
        Update::UnconfiguredDefault => Err(ApiError::field(
            StatusCode::BAD_REQUEST,
            DaemonProblem::WebSearchDefaultProviderUnconfigured,
            "defaultProvider must have a saved Web Search API key",
            "defaultProvider",
        )),
    }
}
