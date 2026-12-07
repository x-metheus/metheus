//! Settings routes for custom Responses provider configurations.

use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Serialize;
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::settings::SwitchConfirmation;
use crate::settings::providers::{
    DiscoveryInput, Error, MODEL_LIST_LIMIT_MIB, Mutation, SaveInput, Status, discover,
};

use super::{
    ApiError, ConversationCommand, Daemon, DaemonProblem, SETTINGS_STORAGE_FAILED,
    SWITCH_CONFIRMATION_REQUIRED, settings_request_invalid, settings_storage_error,
};

pub(super) fn routes() -> Router<Daemon> {
    Router::new()
        .route("/settings/providers", get(read).post(create))
        .route("/settings/providers/models", post(models))
        .route("/settings/providers/{id}", put(edit))
        .route("/settings/providers/{id}/activate", post(activate))
}

async fn read(State(daemon): State<Daemon>) -> Result<Json<Status>, ApiError> {
    Ok(Json(daemon.store.provider_status().await?))
}

async fn create(
    State(daemon): State<Daemon>,
    confirmation: Result<Query<SwitchConfirmation>, QueryRejection>,
    input: Result<Json<SaveInput>, JsonRejection>,
) -> Result<Json<Status>, ApiError> {
    save(daemon, None, switch_confirmation(confirmation)?, input).await
}

async fn edit(
    State(daemon): State<Daemon>,
    id: Result<Path<Uuid>, PathRejection>,
    confirmation: Result<Query<SwitchConfirmation>, QueryRejection>,
    input: Result<Json<SaveInput>, JsonRejection>,
) -> Result<Json<Status>, ApiError> {
    save(
        daemon,
        Some(configuration_id(id)?),
        switch_confirmation(confirmation)?,
        input,
    )
    .await
}

async fn save(
    daemon: Daemon,
    id: Option<Uuid>,
    confirmation: SwitchConfirmation,
    input: Result<Json<SaveInput>, JsonRejection>,
) -> Result<Json<Status>, ApiError> {
    let prepared = daemon
        .store
        .prepare_provider_save(id, settings_input(input)?)
        .await?;
    let mutation = prepared.validate().await?;
    mutate(&daemon, mutation, confirmation).await
}

async fn activate(
    State(daemon): State<Daemon>,
    id: Result<Path<Uuid>, PathRejection>,
    confirmation: Result<Query<SwitchConfirmation>, QueryRejection>,
) -> Result<Json<Status>, ApiError> {
    mutate(
        &daemon,
        Mutation::Activate(configuration_id(id)?),
        switch_confirmation(confirmation)?,
    )
    .await
}

fn configuration_id(id: Result<Path<Uuid>, PathRejection>) -> Result<Uuid, ApiError> {
    id.map(|Path(id)| id).map_err(|error| {
        settings_request_invalid(error.status(), "expected a Provider Configuration UUID")
    })
}

pub(super) fn switch_confirmation(
    confirmation: Result<Query<SwitchConfirmation>, QueryRejection>,
) -> Result<SwitchConfirmation, ApiError> {
    confirmation
        .map(|Query(confirmation)| confirmation)
        .map_err(|error| {
            settings_request_invalid(error.status(), "expected a valid confirmSwitch query")
        })
}

async fn mutate(
    daemon: &Daemon,
    mutation: Mutation,
    confirmation: SwitchConfirmation,
) -> Result<Json<Status>, ApiError> {
    let (reply, result) = oneshot::channel();
    daemon
        .conversations
        .send(ConversationCommand::ProviderSettings {
            mutation,
            confirmation,
            reply,
        })
        .map_err(|_| SETTINGS_STORAGE_FAILED)?;
    Ok(Json(result.await.map_err(|_| SETTINGS_STORAGE_FAILED)??))
}

#[derive(Serialize)]
struct Models {
    models: Vec<String>,
}

async fn models(
    State(daemon): State<Daemon>,
    input: Result<Json<DiscoveryInput>, JsonRejection>,
) -> Result<Json<Models>, ApiError> {
    let client = daemon
        .store
        .prepare_provider_discovery(settings_input(input)?)
        .await?;
    Ok(Json(Models {
        models: discover(&client).await?,
    }))
}

fn settings_input<T>(input: Result<Json<T>, JsonRejection>) -> Result<T, ApiError> {
    input.map(|Json(value)| value).map_err(|error| {
        settings_request_invalid(error.status(), "expected valid Provider Settings JSON")
    })
}

impl From<Error> for ApiError {
    fn from(error: Error) -> Self {
        match error {
            Error::Storage(error) => settings_storage_error(&error),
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
