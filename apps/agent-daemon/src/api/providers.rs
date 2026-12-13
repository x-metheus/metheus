//! Settings routes for custom Responses provider configurations.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post, put};
use metheus_agent::providers::{MODEL_LIST_LIMIT_MIB, discover, validate_save};
use serde::Serialize;
use uuid::Uuid;

use crate::settings::SwitchConfirmation;
use crate::settings::providers::{DiscoveryInput, Error, Mutation, SaveInput, Status};

use super::request::{RequestJson, RequestPath, RequestQuery};
use super::{ApiError, Daemon, DaemonProblem, SWITCH_CONFIRMATION_REQUIRED, store_error};

pub(super) fn routes(routes: &mut super::Routes<'_>) {
    use super::Shared::Settings;
    routes.both(Settings, "/settings/providers", get(read).post(create));
    routes.both(Settings, "/settings/providers/models", post(models));
    routes.both(Settings, "/settings/providers/{id}", put(edit));
    routes.both(
        Settings,
        "/settings/providers/{id}/activate",
        post(activate),
    );
}

async fn read(State(daemon): State<Daemon>) -> Result<Json<Status>, ApiError> {
    Ok(Json(daemon.store.provider_status().await?))
}

async fn create(
    State(daemon): State<Daemon>,
    RequestQuery(confirmation): RequestQuery<SwitchConfirmation>,
    RequestJson(input): RequestJson<SaveInput>,
) -> Result<Json<Status>, ApiError> {
    save(daemon, None, confirmation, input).await
}

async fn edit(
    State(daemon): State<Daemon>,
    RequestPath(id): RequestPath<Uuid>,
    RequestQuery(confirmation): RequestQuery<SwitchConfirmation>,
    RequestJson(input): RequestJson<SaveInput>,
) -> Result<Json<Status>, ApiError> {
    save(daemon, Some(id), confirmation, input).await
}

async fn save(
    daemon: Daemon,
    id: Option<Uuid>,
    confirmation: SwitchConfirmation,
    input: SaveInput,
) -> Result<Json<Status>, ApiError> {
    let prepared = daemon.store.prepare_provider_save(id, input).await?;
    let validated = validate_save(prepared).await?;
    mutate(&daemon, Mutation::Save(Box::new(validated)), confirmation).await
}

async fn activate(
    State(daemon): State<Daemon>,
    RequestPath(id): RequestPath<Uuid>,
    RequestQuery(confirmation): RequestQuery<SwitchConfirmation>,
) -> Result<Json<Status>, ApiError> {
    mutate(&daemon, Mutation::Activate(id), confirmation).await
}

async fn mutate(
    daemon: &Daemon,
    mutation: Mutation,
    confirmation: SwitchConfirmation,
) -> Result<Json<Status>, ApiError> {
    Ok(Json(
        daemon
            .conversations
            .mutate_provider(mutation, confirmation)
            .await??,
    ))
}

#[derive(Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename = "ProviderModels")]
pub(super) struct Models {
    models: Vec<String>,
}

async fn models(
    State(daemon): State<Daemon>,
    RequestJson(input): RequestJson<DiscoveryInput>,
) -> Result<Json<Models>, ApiError> {
    let target = daemon.store.prepare_provider_discovery(input).await?;
    Ok(Json(Models {
        models: discover(&target).await?,
    }))
}

impl From<Error> for ApiError {
    fn from(error: Error) -> Self {
        match error {
            Error::Storage(error) => store_error(error),
            Error::ConfirmationRequired => SWITCH_CONFIRMATION_REQUIRED,
            Error::NotFound => Self::coded(
                StatusCode::NOT_FOUND,
                DaemonProblem::ProviderConfigurationNotFound,
                "Provider Configuration not found",
            ),
            Error::Changed => Self::coded(
                StatusCode::CONFLICT,
                DaemonProblem::ProviderConfigurationChanged,
                "the Provider Configuration has changed; reload it and try again",
            ),
            Error::InvalidRevision => Self::field(
                StatusCode::BAD_REQUEST,
                DaemonProblem::ProviderRevisionInvalid,
                "include the saved configuration revision when editing and omit it when creating",
                "revision",
            ),
            Error::InvalidName => Self::field(
                StatusCode::BAD_REQUEST,
                DaemonProblem::ProviderNameInvalid,
                "name must be nonempty and contain no control characters",
                "name",
            ),
            Error::InvalidBaseUrl => Self::field(
                StatusCode::BAD_REQUEST,
                DaemonProblem::ProviderBaseUrlInvalid,
                "baseUrl must be an absolute HTTP(S) URL without credentials, query, or fragment",
                "baseUrl",
            ),
            Error::InvalidKey => Self::field(
                StatusCode::BAD_REQUEST,
                DaemonProblem::ProviderApiKeyInvalid,
                "apiKey must be nonempty printable ASCII without whitespace",
                "apiKey",
            ),
            Error::CredentialRequired => Self::field(
                StatusCode::BAD_REQUEST,
                DaemonProblem::ProviderApiKeyRequired,
                "supply apiKey for this provider",
                "apiKey",
            ),
            Error::UnexpectedKey => Self::field(
                StatusCode::BAD_REQUEST,
                DaemonProblem::ProviderApiKeyMustBeOmitted,
                "omit apiKey when using no authentication",
                "apiKey",
            ),
            Error::InvalidModel => Self::field(
                StatusCode::BAD_REQUEST,
                DaemonProblem::ProviderModelInvalid,
                "model must be nonempty with no surrounding whitespace or control characters",
                "model",
            ),
            Error::ModelUnavailable => Self::field(
                StatusCode::BAD_REQUEST,
                DaemonProblem::ProviderModelNotListed,
                "the provider did not list the selected model",
                "model",
            ),
            Error::DiscoveryFailed => Self::coded(
                StatusCode::BAD_GATEWAY,
                DaemonProblem::ProviderDiscoveryFailed,
                "the custom provider could not list models",
            ),
            Error::ModelListTooLarge => Self::coded(
                StatusCode::BAD_GATEWAY,
                DaemonProblem::ProviderModelListTooLarge {
                    max_mib: MODEL_LIST_LIMIT_MIB,
                },
                "the custom provider returned a model list above the size limit",
            ),
            Error::AuthenticationRequired => Self::field(
                StatusCode::BAD_GATEWAY,
                DaemonProblem::ProviderApiKeyRequired,
                "the custom provider requires an API key to list models",
                "apiKey",
            ),
            Error::AuthenticationFailed => Self::field(
                StatusCode::BAD_GATEWAY,
                DaemonProblem::ProviderApiKeyRejected,
                "the custom provider rejected authentication",
                "apiKey",
            ),
            Error::DiscoveryTimeout => Self::coded(
                StatusCode::GATEWAY_TIMEOUT,
                DaemonProblem::ProviderDiscoveryFailed,
                "the custom provider timed out while listing models",
            ),
        }
    }
}
