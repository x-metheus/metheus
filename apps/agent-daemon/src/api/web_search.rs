//! Settings routes for public Web Search providers.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;

use crate::store::web_search::{Input, Provider, Status, Update};

use super::{ApiError, Daemon, DaemonProblem, request::RequestJson, store_error};

pub(super) fn routes(routes: &mut super::Routes<'_>) {
    routes.both(
        super::Shared::Settings,
        "/settings/web-search",
        get(read).put(write),
    );
}

async fn read(State(daemon): State<Daemon>) -> Result<Json<Status>, ApiError> {
    daemon
        .store
        .web_search_status()
        .await
        .map(Json)
        .map_err(store_error)
}

async fn write(
    State(daemon): State<Daemon>,
    RequestJson(input): RequestJson<Input>,
) -> Result<Json<Status>, ApiError> {
    match daemon
        .store
        .update_web_search(input)
        .await
        .map_err(store_error)?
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
