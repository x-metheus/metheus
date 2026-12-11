//! Saved OpenAI-compatible Responses connections and model discovery.

mod responses;

use std::fmt;
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, ensure};
use futures::StreamExt;
use reqwest::StatusCode;
use rig_core::completion::ReplayTarget;
use rig_core::error::ProviderError;
use rig_core::http_client::{
    self, Bytes, HttpClientExt, LazyBody, Method, MultipartForm, Request, Response,
    StreamingResponse,
};
use rig_core::model::ModelList;
use rig_core::providers::openai::{OpenAI, OpenAIConfig, wire::Auth};
use rig_core::serve::adapters::ModelAdapter;
use rig_core::wire::Secret;
use rig_reqwest::ReqwestClient;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use self::responses::ResponsesHandler;
use crate::network;

use super::{
    ConfiguredModel, ModelTokenLimits, Provider, Selection, Settings, Source, base_url,
    deserialize_optional_secret, model_connection, valid_header_token, valid_model,
};

const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);

// Match Rig's limit for ChatGPT account model discovery.
pub(crate) const MODEL_LIST_LIMIT_MIB: u32 = 8;
const MODEL_LIST_LIMIT: usize = MODEL_LIST_LIMIT_MIB as usize * 1024 * 1024;

static HTTP: LazyLock<Result<ProviderHttp, reqwest::Error>> = LazyLock::new(|| {
    let client = network::public_service_client_builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(DISCOVERY_TIMEOUT)
        .build()?;
    Ok(ProviderHttp {
        client: ReqwestClient::from(client),
        discovery: None,
    })
});

#[derive(Clone)]
struct ProviderHttp {
    client: ReqwestClient,
    discovery: Option<Arc<ModelLimitDiscovery>>,
}

struct ModelLimitDiscovery {
    model: String,
    limits: OnceLock<ModelTokenLimits>,
}

impl HttpClientExt for ProviderHttp {
    fn send(
        &self,
        request: Request<Bytes>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody>>> + Send + 'static {
        let Self { client, discovery } = self.clone();
        async move {
            if request.method() != Method::GET {
                return client.send(request).await;
            }
            let (parts, mut stream) = client.send_streaming(request).await?.into_parts();
            let success = parts.status.is_success();
            let body: LazyBody = Box::pin(async move {
                let mut body = Vec::new();
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk?;
                    if chunk.len() > MODEL_LIST_LIMIT - body.len() {
                        return Err(http_client::Error::permanent(ModelListTooLarge));
                    }
                    body.extend_from_slice(&chunk);
                }
                if success
                    && let Some(normalized) = normalize_model_list(&body, discovery.as_deref())
                {
                    return Ok(Bytes::from(normalized));
                }
                Ok(Bytes::from(body))
            });
            Ok(Response::from_parts(parts, body))
        }
    }

    fn send_multipart(
        &self,
        request: Request<MultipartForm>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody>>> + Send + 'static {
        self.client.send_multipart(request)
    }

    async fn send_streaming(
        &self,
        request: Request<Bytes>,
    ) -> http_client::Result<StreamingResponse> {
        self.client.send_streaming(request).await
    }
}

// Remove the ProviderHttp model-list normalization once Rig ignores malformed token
// fields per entry and selects the first positive u32 in each precedence list.
// For context, use context_window, context_length, max_context_length, then
// max_model_len. For input, use max_input_tokens. For output, use max_output_tokens,
// max_completion_tokens, then top_provider.max_completion_tokens.
// Keep the MODEL_LIST_LIMIT byte cap enforced when removing the workaround.
fn normalize_model_list(body: &[u8], discovery: Option<&ModelLimitDiscovery>) -> Option<Vec<u8>> {
    let mut reply: Value = serde_json::from_slice(body).ok()?;
    let entries = reply.get_mut("data")?.as_array_mut()?;
    if let Some(discovery) = discovery
        && let Some(entry) = entries
            .iter()
            .find(|entry| entry.get("id").and_then(Value::as_str) == Some(discovery.model.as_str()))
    {
        let read = |field| entry.get(field).and_then(positive_tokens);
        let limits = ModelTokenLimits {
            context_window: read("context_window")
                .or_else(|| read("context_length"))
                .or_else(|| read("max_context_length"))
                .or_else(|| read("max_model_len")),
            max_input_tokens: read("max_input_tokens"),
            max_output_tokens: read("max_output_tokens")
                .or_else(|| read("max_completion_tokens"))
                .or_else(|| {
                    entry
                        .pointer("/top_provider/max_completion_tokens")
                        .and_then(positive_tokens)
                }),
        };
        let _ = discovery.limits.set(limits);
    }

    let mut changed = false;
    for entry in entries.iter_mut().filter_map(Value::as_object_mut) {
        changed |= remove_invalid_counts(
            entry,
            &[
                "context_window",
                "context_length",
                "max_context_length",
                "max_completion_tokens",
            ],
        );
        if let Some(provider) = entry.get_mut("top_provider") {
            if let Some(provider) = provider.as_object_mut() {
                changed |= remove_invalid_counts(provider, &["max_completion_tokens"]);
            } else if !provider.is_null() {
                entry.remove("top_provider");
                changed = true;
            }
        }
    }
    changed.then(|| serde_json::to_vec(&reply).ok()).flatten()
}

fn positive_tokens(value: &Value) -> Option<u32> {
    u32::try_from(value.as_u64()?)
        .ok()
        .filter(|&tokens| tokens > 0)
}

fn remove_invalid_counts(entry: &mut Map<String, Value>, fields: &[&str]) -> bool {
    let mut changed = false;
    for field in fields {
        if entry
            .get(*field)
            .is_some_and(|value| !value.is_null() && positive_tokens(value).is_none())
        {
            entry.remove(*field);
            changed = true;
        }
    }
    changed
}

#[derive(Debug)]
struct ModelListTooLarge;

impl fmt::Display for ModelListTooLarge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "model list exceeds the {MODEL_LIST_LIMIT}-byte limit")
    }
}

impl std::error::Error for ModelListTooLarge {}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename = "ProviderAuthentication", rename_all = "camelCase")]
enum Authentication {
    ApiKey,
    None,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DiscoveryInput {
    base_url: String,
    authentication: Authentication,
    #[serde(default, deserialize_with = "deserialize_optional_secret")]
    api_key: Option<Secret>,
    id: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SaveInput {
    name: String,
    model: String,
    base_url: String,
    authentication: Authentication,
    #[serde(default, deserialize_with = "deserialize_optional_secret")]
    api_key: Option<Secret>,
    revision: Option<i64>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename = "ProviderConfiguration", rename_all = "camelCase")]
struct Configuration {
    id: Uuid,
    name: String,
    base_url: String,
    authentication: Authentication,
    model: String,
    has_api_key: bool,
    #[cfg_attr(test, specta(type = specta_typescript::Number))]
    revision: i64,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename = "ProviderConfigurations", rename_all = "camelCase")]
pub(crate) struct Status {
    configurations: Vec<Configuration>,
    current_id: Option<Uuid>,
}

#[derive(Debug)]
pub(crate) enum Error {
    Storage(anyhow::Error),
    NotFound,
    Changed,
    ConfirmationRequired,
    InvalidRevision,
    InvalidName,
    InvalidBaseUrl,
    InvalidKey,
    CredentialRequired,
    UnexpectedKey,
    InvalidModel,
    ModelUnavailable,
    DiscoveryFailed,
    ModelListTooLarge,
    AuthenticationRequired,
    AuthenticationFailed,
    DiscoveryTimeout,
}

impl From<anyhow::Error> for Error {
    fn from(error: anyhow::Error) -> Self {
        Self::Storage(error)
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error.into())
    }
}

pub(crate) struct PreparedSave {
    edit: Option<(Uuid, i64)>,
    name: String,
    model: String,
    client: OpenAI,
}

pub(crate) enum Mutation {
    Save(Box<ValidatedSave>),
    Activate(Uuid),
}

pub(crate) struct ValidatedSave {
    prepared: PreparedSave,
    limits: ModelTokenLimits,
}

impl PreparedSave {
    pub(crate) async fn validate(self) -> Result<Mutation, Error> {
        let discovery = Arc::new(ModelLimitDiscovery {
            model: self.model.clone(),
            limits: OnceLock::new(),
        });
        let http = ProviderHttp {
            discovery: Some(Arc::clone(&discovery)),
            ..provider_http()?
        };
        let client = self.client.config().clone().connect(http);
        if !list_models(&client)
            .await?
            .iter()
            .any(|model| model.id == self.model)
        {
            return Err(Error::ModelUnavailable);
        }
        Ok(Mutation::Save(Box::new(ValidatedSave {
            prepared: self,
            limits: discovery.limits.get().copied().unwrap_or_default(),
        })))
    }
}

struct Saved {
    name: String,
    base_url: String,
    model: String,
    api_key: Option<Secret>,
    revision: i64,
    limits: ModelTokenLimits,
}

impl Saved {
    fn read(db: &Connection, id: Uuid) -> rusqlite::Result<Option<Self>> {
        db.query_row(
            "SELECT name, base_url, model, api_key, revision,
                    context_window, max_input_tokens, max_output_tokens
             FROM provider_configurations WHERE id = ?1",
            [id.as_bytes()],
            |row| {
                Ok(Self {
                    name: row.get(0)?,
                    base_url: row.get(1)?,
                    model: row.get(2)?,
                    api_key: row.get::<_, Option<String>>(3)?.map(Secret::from),
                    revision: row.get(4)?,
                    limits: ModelTokenLimits {
                        context_window: row.get(5)?,
                        max_input_tokens: row.get(6)?,
                        max_output_tokens: row.get(7)?,
                    },
                })
            },
        )
        .optional()
    }

    fn connect(self, id: Uuid) -> anyhow::Result<ConfiguredModel> {
        Ok(responses_connection(
            client(self.base_url, self.api_key)?,
            self.name,
            self.model,
            id,
            self.revision,
            self.limits,
        ))
    }
}

fn current_id(db: &Connection) -> rusqlite::Result<Option<Uuid>> {
    db.query_row(
        "SELECT configuration_id FROM current_provider_configuration WHERE slot = 1",
        [],
        |row| Ok(Uuid::from_bytes(row.get(0)?)),
    )
    .optional()
}

pub(super) fn restore_current(db: &Connection) -> anyhow::Result<Option<ConfiguredModel>> {
    current_id(db)?
        .map(|id| {
            Saved::read(db, id)?
                .context("saved Settings reference an unknown provider configuration")?
                .connect(id)
        })
        .transpose()
}

pub(crate) fn status(db: &Connection) -> rusqlite::Result<Status> {
    let mut query = db.prepare_cached(
        "SELECT id, name, base_url, model, api_key IS NOT NULL, revision
         FROM provider_configurations ORDER BY name COLLATE NOCASE, id",
    )?;
    let configurations = query
        .query_map([], |row| {
            let has_api_key = row.get(4)?;
            Ok(Configuration {
                id: Uuid::from_bytes(row.get(0)?),
                name: row.get(1)?,
                base_url: row.get(2)?,
                model: row.get(3)?,
                authentication: if has_api_key {
                    Authentication::ApiKey
                } else {
                    Authentication::None
                },
                has_api_key,
                revision: row.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Status {
        configurations,
        current_id: current_id(db)?,
    })
}

pub(crate) fn prepare_discovery(db: &Connection, input: DiscoveryInput) -> Result<OpenAI, Error> {
    prepare_client(
        db,
        input.id,
        &input.base_url,
        input.authentication,
        input.api_key,
        None,
    )
}

pub(crate) fn prepare_save(
    db: &Connection,
    id: Option<Uuid>,
    input: SaveInput,
) -> Result<PreparedSave, Error> {
    if id.is_some() != input.revision.is_some()
        || input.revision.is_some_and(|revision| revision < 0)
    {
        return Err(Error::InvalidRevision);
    }
    let name = input.name.trim();
    if name.is_empty() || name.chars().any(char::is_control) {
        return Err(Error::InvalidName);
    }
    if !valid_model(&input.model) {
        return Err(Error::InvalidModel);
    }
    let client = prepare_client(
        db,
        id,
        &input.base_url,
        input.authentication,
        input.api_key,
        input.revision,
    )?;
    Ok(PreparedSave {
        edit: id.zip(input.revision),
        name: name.to_owned(),
        model: input.model,
        client,
    })
}

fn prepare_client(
    db: &Connection,
    id: Option<Uuid>,
    url: &str,
    authentication: Authentication,
    key: Option<Secret>,
    expected_revision: Option<i64>,
) -> Result<OpenAI, Error> {
    let base_url = base_url("baseUrl", url).map_err(|_| Error::InvalidBaseUrl)?;
    let saved = id
        .map(|id| Saved::read(db, id)?.ok_or(Error::NotFound))
        .transpose()?;
    if let Some(expected) = expected_revision
        && !saved
            .as_ref()
            .is_some_and(|saved| saved.revision == expected)
    {
        return Err(Error::Changed);
    }
    let key = match (authentication, key) {
        (Authentication::None, None) => None,
        (Authentication::None, Some(_)) => return Err(Error::UnexpectedKey),
        (Authentication::ApiKey, Some(key)) if valid_header_token(key.expose()) => Some(key),
        (Authentication::ApiKey, Some(_)) => return Err(Error::InvalidKey),
        (Authentication::ApiKey, None) => Some(
            saved
                .filter(|saved| saved.base_url == base_url)
                .and_then(|saved| saved.api_key)
                .ok_or(Error::CredentialRequired)?,
        ),
    };
    Ok(client(base_url, key)?)
}

impl Settings {
    pub(crate) fn mutate_provider(
        &mut self,
        db: &mut Connection,
        mutation: Mutation,
        confirmation: super::SwitchConfirmation,
        active_executions: usize,
    ) -> Result<Status, Error> {
        let transaction = db.transaction()?;
        let previous_id = current_id(&transaction)?;
        let active = match mutation {
            Mutation::Save(save) => {
                let ValidatedSave {
                    prepared:
                        PreparedSave {
                            edit,
                            name,
                            model,
                            client,
                        },
                    limits,
                } = *save;
                let id = edit.map_or_else(Uuid::new_v4, |(id, _)| id);
                let config = client.config();
                let api_key = (!config.api_key.is_empty()).then_some(config.api_key.expose());
                let revision = if let Some((_, revision)) = edit {
                    let next_revision = revision
                        .checked_add(1)
                        .context("Provider Configuration revision exhausted")?;
                    // Discovery ran outside the transaction, so the revision must still match.
                    let changed = transaction.execute(
                        "UPDATE provider_configurations
                         SET name = ?2, base_url = ?3, model = ?4, api_key = ?5, revision = ?7,
                             context_window = ?8, max_input_tokens = ?9, max_output_tokens = ?10
                         WHERE id = ?1 AND revision = ?6",
                        params![
                            id.as_bytes(),
                            name,
                            config.base_url,
                            model,
                            api_key,
                            revision,
                            next_revision,
                            limits.context_window,
                            limits.max_input_tokens,
                            limits.max_output_tokens,
                        ],
                    )?;
                    if changed == 0 {
                        return Err(Error::Changed);
                    }
                    next_revision
                } else {
                    transaction.execute(
                        "INSERT INTO provider_configurations
                         (id, name, base_url, model, api_key, context_window, max_input_tokens, max_output_tokens)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                        params![
                            id.as_bytes(), name, config.base_url, model, api_key,
                            limits.context_window, limits.max_input_tokens, limits.max_output_tokens,
                        ],
                    )?;
                    if self.active.is_none() {
                        select(&transaction, id)?;
                    }
                    0
                };
                (current_id(&transaction)? == Some(id))
                    .then(|| responses_connection(client, name, model, id, revision, limits))
            }
            Mutation::Activate(id) => {
                let saved = Saved::read(&transaction, id)?.ok_or(Error::NotFound)?;
                let active = saved.connect(id)?;
                select(&transaction, id)?;
                Some(active)
            }
        };
        if let Some(next) = &active {
            let changes_selection = previous_id != current_id(&transaction)?
                || self
                    .active
                    .as_ref()
                    .is_none_or(|active| active.selection.model != next.selection.model);
            if changes_selection
                && confirmation.required(&transaction, self.active.is_some(), active_executions)?
            {
                return Err(Error::ConfirmationRequired);
            }
        }
        let status = status(&transaction)?;
        transaction.commit()?;
        if let Some(active) = active {
            self.active = Some(active);
        }
        Ok(status)
    }
}

fn select(db: &Connection, id: Uuid) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO current_provider_configuration (slot, configuration_id) VALUES (1, ?1)
         ON CONFLICT(slot) DO UPDATE SET configuration_id = excluded.configuration_id",
        [id.as_bytes()],
    )?;
    Ok(())
}

fn provider_http() -> anyhow::Result<ProviderHttp> {
    HTTP.as_ref()
        .cloned()
        .map_err(|_| anyhow::anyhow!("could not initialize custom provider transport"))
}

fn client(base_url: String, key: Option<Secret>) -> anyhow::Result<OpenAI> {
    let config = match key {
        Some(key) => {
            ensure!(
                valid_header_token(key.expose()),
                "invalid saved provider API key"
            );
            OpenAIConfig::new(key)
        }
        None => OpenAIConfig::new("").with_auth(Auth::OptionalBearer),
    };
    Ok(config.with_base_url(base_url).connect(provider_http()?))
}

async fn list_models(client: &OpenAI) -> Result<ModelList, Error> {
    let started = Instant::now();
    let result = tokio::time::timeout(DISCOVERY_TIMEOUT, client.list_models()).await;
    let duration_ms = started.elapsed().as_millis().try_into().unwrap_or(u64::MAX);
    match result {
        Ok(Ok(models)) => {
            tracing::info!(
                duration_ms,
                model_count = models.len(),
                "Provider models listed"
            );
            Ok(models)
        }
        Ok(Err(error)) => Err(discovery_error(
            &error,
            !client.config().api_key.is_empty(),
            duration_ms,
        )),
        Err(_) => {
            tracing::warn!(
                duration_ms,
                code = "provider_discovery_timeout",
                "Provider model discovery timed out"
            );
            Err(Error::DiscoveryTimeout)
        }
    }
}

pub(crate) async fn discover(client: &OpenAI) -> Result<Vec<String>, Error> {
    let mut models: Vec<_> = list_models(client)
        .await?
        .into_iter()
        .map(|model| model.id)
        .filter(|id| valid_model(id))
        .collect();
    models.sort_unstable();
    models.dedup();
    Ok(models)
}

fn discovery_error(error: &ProviderError, supplied_key: bool, duration_ms: u64) -> Error {
    let status = error.provider_response_status();
    let (failure, code) = if matches!(error, ProviderError::InvalidAuthentication(_))
        || matches!(
            status,
            Some(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
        ) {
        let failure = if supplied_key {
            Error::AuthenticationFailed
        } else {
            Error::AuthenticationRequired
        };
        (failure, "provider_authentication_failed")
    } else if matches!(error, ProviderError::Http(error)
        if matches!(&**error, http_client::Error::Permanent(cause) if cause.is::<ModelListTooLarge>()))
    {
        (Error::ModelListTooLarge, "provider_model_list_too_large")
    } else {
        (Error::DiscoveryFailed, "provider_discovery_failed")
    };
    tracing::warn!(
        duration_ms,
        upstream_status = ?status.map(|status| status.as_u16()),
        code,
        "Provider model discovery failed"
    );
    failure
}

fn responses_connection(
    client: OpenAI,
    name: String,
    model_id: String,
    id: Uuid,
    revision: i64,
    limits: ModelTokenLimits,
) -> ConfiguredModel {
    let model = client.responses(&model_id);
    let accepts = model.wire.accepts(&model_id);
    ConfiguredModel {
        connection: model_connection(Provider::OpenAi, &model_id, accepts, limits, |label| {
            ResponsesHandler::new(ModelAdapter::new(label, model), id, revision)
        }),
        selection: Selection {
            provider: "custom",
            name: Some(name),
            model: model_id,
            source: Source::Saved,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{Authentication, Error, ModelTokenLimits, Mutation, SaveInput};
    use crate::settings::Settings;
    use crate::store::schema;
    use axum::{Json, Router, extract::Path, http::HeaderMap, routing::get};
    use rusqlite::params;
    use serde_json::json;
    use uuid::Uuid;

    fn assert_limits(settings: &Settings, model: &str, limits: ModelTokenLimits) {
        let spec = settings.connection().expect("active model").spec;
        assert_eq!(spec.id, model);
        assert_eq!(spec.context_window, limits.context_window);
        assert_eq!(spec.max_input_tokens, limits.max_input_tokens);
        assert_eq!(spec.max_output_tokens, limits.max_output_tokens);
        assert_eq!(
            spec.input_limit(),
            limits.max_input_tokens.or(limits.context_window)
        );
        assert_eq!(spec.output_limit(), limits.max_output_tokens);
    }

    #[tokio::test]
    async fn custom_limits_follow_saved_models_across_edits_and_restart() {
        const SAVED_MODEL: &str = "saved-alias";
        const FRESH_MODEL: &str = "new-alias";
        const VLLM_MODEL: &str = "local/vllm-model";
        const KEY: &str = "test-fixture-provider-key";
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let saved_base_url = format!("{base_url}/saved");
        let app = Router::new().route(
            "/{service}/models",
            get(|Path(service): Path<String>, headers: HeaderMap| async move {
                let auth = headers.get("authorization").map(|value| value.to_str().unwrap());
                match service.as_str() {
                    "saved" => assert_eq!(auth, Some(format!("Bearer {KEY}").as_str())),
                    "fresh" => assert_eq!(auth, None),
                    _ => panic!("unexpected fixture provider: {service}"),
                }
                Json(json!({"data": [
                    {"id": SAVED_MODEL, "context_window": "invalid", "context_length": 114_688,
                     "max_input_tokens": -5, "max_output_tokens": 0, "max_completion_tokens": 4_096},
                    {"id": FRESH_MODEL, "context_window": 196_608, "context_length": 300_000,
                     "max_input_tokens": 131_072, "max_output_tokens": 32_768, "max_completion_tokens": 8_192},
                    {"id": VLLM_MODEL, "object": "model", "owned_by": "vllm", "max_model_len": 8_192}
                ]}))
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut db = schema::open(file.path()).unwrap();
        let saved_id = Uuid::new_v4();
        db.execute(
            "INSERT INTO provider_configurations (id, name, base_url, model, api_key)
             VALUES (?1, 'Saved provider', ?2, ?3, ?4)",
            params![saved_id.as_bytes(), saved_base_url, SAVED_MODEL, KEY],
        )
        .unwrap();
        super::select(&db, saved_id).unwrap();
        let mut settings = Settings::load(&db).unwrap();
        assert_limits(&settings, SAVED_MODEL, ModelTokenLimits::default());

        let saved_edit = SaveInput {
            name: "Saved provider".into(),
            model: SAVED_MODEL.into(),
            base_url: saved_base_url,
            authentication: Authentication::ApiKey,
            api_key: None,
            revision: Some(0),
        };
        let edit = super::prepare_save(&db, Some(saved_id), saved_edit).unwrap();
        settings
            .mutate_provider(
                &mut db,
                edit.validate().await.unwrap(),
                Default::default(),
                0,
            )
            .unwrap();
        let saved_limits = ModelTokenLimits {
            context_window: Some(114_688),
            max_input_tokens: None,
            max_output_tokens: Some(4_096),
        };
        assert_limits(&settings, SAVED_MODEL, saved_limits);

        let fresh = SaveInput {
            name: "New provider".into(),
            model: FRESH_MODEL.into(),
            base_url: format!("{base_url}/fresh"),
            authentication: Authentication::None,
            api_key: None,
            revision: None,
        };
        let create = super::prepare_save(&db, None, fresh).unwrap();
        let saved = settings
            .mutate_provider(
                &mut db,
                create.validate().await.unwrap(),
                Default::default(),
                0,
            )
            .unwrap();
        let fresh_id = saved
            .configurations
            .iter()
            .find(|config| config.model == FRESH_MODEL)
            .unwrap()
            .id;
        assert_limits(&settings, SAVED_MODEL, saved_limits);
        assert!(matches!(
            settings.mutate_provider(&mut db, Mutation::Activate(fresh_id), Default::default(), 1),
            Err(Error::ConfirmationRequired)
        ));
        settings
            .mutate_provider(&mut db, Mutation::Activate(fresh_id), Default::default(), 0)
            .unwrap();
        let fresh_limits = ModelTokenLimits {
            context_window: Some(196_608),
            max_input_tokens: Some(131_072),
            max_output_tokens: Some(32_768),
        };
        assert_limits(&settings, FRESH_MODEL, fresh_limits);

        drop(settings);
        drop(db);
        let mut db = schema::open(file.path()).unwrap();
        let mut restored = Settings::load(&db).unwrap();
        assert_limits(&restored, FRESH_MODEL, fresh_limits);
        restored
            .mutate_provider(&mut db, Mutation::Activate(saved_id), Default::default(), 0)
            .unwrap();
        assert_limits(&restored, SAVED_MODEL, saved_limits);

        let vllm_edit = SaveInput {
            name: "vLLM provider".into(),
            model: VLLM_MODEL.into(),
            base_url: format!("{base_url}/fresh"),
            authentication: Authentication::None,
            api_key: None,
            revision: Some(1),
        };
        let edit = super::prepare_save(&db, Some(saved_id), vllm_edit).unwrap();
        restored
            .mutate_provider(
                &mut db,
                edit.validate().await.unwrap(),
                Default::default(),
                0,
            )
            .unwrap();
        assert_limits(
            &restored,
            VLLM_MODEL,
            ModelTokenLimits {
                context_window: Some(8_192),
                ..Default::default()
            },
        );
        server.abort();
    }
}
