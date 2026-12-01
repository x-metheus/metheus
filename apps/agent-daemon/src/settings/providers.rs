//! Saved OpenAI-compatible Responses connections and model discovery.

mod responses;

use std::fmt;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use anyhow::Context;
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
use ring::aead;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use self::responses::ResponsesHandler;

use super::{
    ConfiguredModel, ModelTokenLimits, Provider, Selection, Settings, Source, base_url,
    deserialize_key, model_connection, open_key, seal_key, valid_header_token, valid_model,
};

const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);

// Match Rig's limit for ChatGPT account model discovery.
const MODEL_LIST_LIMIT: usize = 8 * 1024 * 1024;

static HTTP: LazyLock<Result<ProviderHttp, reqwest::Error>> = LazyLock::new(|| {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(DISCOVERY_TIMEOUT)
        .build()?;
    Ok(ProviderHttp(ReqwestClient::from(client)))
});

#[derive(Clone)]
struct ProviderHttp(ReqwestClient);

impl HttpClientExt for ProviderHttp {
    fn send(
        &self,
        request: Request<Bytes>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody>>> + Send + 'static {
        let http = self.0.clone();
        async move {
            if request.method() != Method::GET {
                return http.send(request).await;
            }
            let (parts, mut stream) = http.send_streaming(request).await?.into_parts();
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
                if success && let Some(normalized) = normalize_model_list(&body) {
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
        self.0.send_multipart(request)
    }

    async fn send_streaming(
        &self,
        request: Request<Bytes>,
    ) -> http_client::Result<StreamingResponse> {
        self.0.send_streaming(request).await
    }
}

// Rig 0.47.1 reads the output ceiling under max_completion_tokens.
fn normalize_model_list(body: &[u8]) -> Option<Vec<u8>> {
    let mut reply: serde_json::Value = serde_json::from_slice(body).ok()?;
    let mut changed = false;
    for entry in reply.get_mut("data")?.as_array_mut()? {
        let Some(entry) = entry.as_object_mut() else {
            continue;
        };
        if entry
            .get("max_completion_tokens")
            .is_none_or(serde_json::Value::is_null)
            && let Some(output) = entry
                .get("max_output_tokens")
                .and_then(serde_json::Value::as_u64)
            && let Ok(output @ 1..) = u32::try_from(output)
        {
            entry.insert("max_completion_tokens".into(), output.into());
            changed = true;
        }
    }
    changed.then(|| serde_json::to_vec(&reply).ok()).flatten()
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
#[serde(rename_all = "camelCase")]
enum Authentication {
    ApiKey,
    None,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DiscoveryInput {
    base_url: String,
    authentication: Authentication,
    #[serde(default, deserialize_with = "deserialize_key")]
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
    #[serde(default, deserialize_with = "deserialize_key")]
    api_key: Option<Secret>,
    revision: Option<i64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Configuration {
    id: Uuid,
    name: String,
    base_url: String,
    authentication: Authentication,
    model: String,
    has_api_key: bool,
    revision: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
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

pub(crate) struct ValidatedSave(PreparedSave, ModelTokenLimits);

impl PreparedSave {
    pub(crate) async fn validate(self) -> Result<Mutation, Error> {
        let model = list_models(&self.client)
            .await?
            .into_iter()
            .find(|model| model.id == self.model)
            .ok_or(Error::ModelUnavailable)?;
        let limits = ModelTokenLimits {
            context_window: model.context_length.filter(|&tokens| tokens > 0),
            max_output_tokens: model.max_output_tokens.filter(|&tokens| tokens > 0),
        };
        Ok(Mutation::Save(Box::new(ValidatedSave(self, limits))))
    }
}

struct Saved {
    name: String,
    base_url: String,
    model: String,
    sealed_key: Option<Vec<u8>>,
    revision: i64,
    limits: ModelTokenLimits,
}

impl Saved {
    fn read(db: &Connection, id: Uuid) -> rusqlite::Result<Option<Self>> {
        db.query_row(
            "SELECT name, base_url, model, sealed_key, revision, context_window, max_output_tokens
             FROM provider_configurations WHERE id = ?1",
            [id.as_bytes()],
            |row| Ok(Self {
                name: row.get(0)?,
                base_url: row.get(1)?,
                model: row.get(2)?,
                sealed_key: row.get(3)?,
                revision: row.get(4)?,
                limits: ModelTokenLimits {
                    context_window: row.get(5)?,
                    max_output_tokens: row.get(6)?,
                },
            }),
        ).optional()
    }

    fn credential(
        &mut self,
        id: Uuid,
        master_key: &aead::LessSafeKey,
    ) -> anyhow::Result<Option<Secret>> {
        self.sealed_key
            .take()
            .map(|sealed| {
                open_key(master_key, &credential_identity(id, &self.base_url), sealed)
            })
            .transpose()
    }

    fn connect(
        mut self,
        id: Uuid,
        master_key: &aead::LessSafeKey,
    ) -> anyhow::Result<ConfiguredModel> {
        let key = self.credential(id, master_key)?;
        Ok(responses_connection(
            client(self.base_url, key)?,
            self.name,
            self.model,
            id,
            self.revision,
            self.limits,
        ))
    }
}

pub(crate) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS provider_configurations (
            id BLOB PRIMARY KEY NOT NULL,
            name TEXT NOT NULL,
            base_url TEXT NOT NULL,
            model TEXT NOT NULL,
            sealed_key BLOB,
            context_window INTEGER,
            max_output_tokens INTEGER,
            revision INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS current_provider_configuration (
            slot INTEGER PRIMARY KEY CHECK (slot = 1),
            configuration_id BLOB NOT NULL REFERENCES provider_configurations(id)
        );",
    )
}

fn current_id(db: &Connection) -> rusqlite::Result<Option<Uuid>> {
    db.query_row(
        "SELECT configuration_id FROM current_provider_configuration WHERE slot = 1",
        [],
        |row| Ok(Uuid::from_bytes(row.get(0)?)),
    )
    .optional()
}

pub(super) fn restore_current(
    db: &Connection,
    master_key: &aead::LessSafeKey,
) -> anyhow::Result<Option<ConfiguredModel>> {
    current_id(db)?
        .map(|id| {
            Saved::read(db, id)?
                .context("saved Settings reference an unknown provider configuration")?
                .connect(id, master_key)
        })
        .transpose()
}

pub(crate) fn status(db: &Connection) -> rusqlite::Result<Status> {
    let mut query = db.prepare_cached(
        "SELECT id, name, base_url, model, sealed_key IS NOT NULL, revision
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

impl Settings {
    pub(crate) fn prepare_discovery(
        &self,
        db: &Connection,
        input: DiscoveryInput,
    ) -> Result<OpenAI, Error> {
        self.prepare_client(
            db,
            input.id,
            &input.base_url,
            input.authentication,
            input.api_key,
            None,
        )
    }

    pub(crate) fn prepare_save(
        &self,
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
        let client = self.prepare_client(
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
        &self,
        db: &Connection,
        id: Option<Uuid>,
        url: &str,
        authentication: Authentication,
        key: Option<Secret>,
        expected_revision: Option<i64>,
    ) -> Result<OpenAI, Error> {
        let base_url = base_url("baseUrl", url).map_err(|_| Error::InvalidBaseUrl)?;
        let mut saved = id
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
            (Authentication::ApiKey, None) => {
                let (Some(id), Some(saved)) = (
                    id,
                    saved.as_mut().filter(|saved| saved.base_url == base_url),
                ) else {
                    return Err(Error::CredentialRequired);
                };
                Some(
                    saved
                        .credential(id, &self.master_key)?
                        .ok_or(Error::CredentialRequired)?,
                )
            }
        };
        Ok(client(base_url, key)?)
    }

    pub(crate) fn mutate_provider(
        &mut self,
        db: &mut Connection,
        mutation: Mutation,
        confirmation: super::SwitchConfirmation,
    ) -> Result<Status, Error> {
        let master_key = &self.master_key;
        let transaction = db.transaction()?;
        let previous_id = current_id(&transaction)?;
        let active = match mutation {
            Mutation::Save(save) => {
                let ValidatedSave(
                    PreparedSave {
                        edit,
                        name,
                        model,
                        client,
                    },
                    limits,
                ) = *save;
                let id = edit.map_or_else(Uuid::new_v4, |(id, _)| id);
                let config = client.config();
                let sealed_key = if config.api_key.is_empty() {
                    None
                } else {
                    Some(seal_key(
                        master_key,
                        &credential_identity(id, &config.base_url),
                        &config.api_key,
                    )?)
                };
                let revision = if let Some((_, revision)) = edit {
                    let next_revision = revision
                        .checked_add(1)
                        .context("Provider Configuration revision exhausted")?;
                    // Discovery ran outside the transaction, so the revision must still match.
                    let changed = transaction.execute(
                        "UPDATE provider_configurations
                         SET name = ?2, base_url = ?3, model = ?4, sealed_key = ?5, revision = ?7,
                             context_window = ?8, max_output_tokens = ?9
                         WHERE id = ?1 AND revision = ?6",
                        params![
                            id.as_bytes(),
                            name,
                            config.base_url,
                            model,
                            sealed_key,
                            revision,
                            next_revision,
                            limits.context_window,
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
                         (id, name, base_url, model, sealed_key, context_window, max_output_tokens)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        params![
                            id.as_bytes(), name, config.base_url, model, sealed_key,
                            limits.context_window, limits.max_output_tokens,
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
                let active = saved.connect(id, master_key)?;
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
            if changes_selection && confirmation.required(&transaction, self.active.is_some())? {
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

fn credential_identity(id: Uuid, base_url: &str) -> String {
    format!("custom:{id}:{base_url}")
}

fn client(base_url: String, key: Option<Secret>) -> anyhow::Result<OpenAI> {
    let http = HTTP
        .as_ref()
        .map_err(|_| anyhow::anyhow!("could not initialize custom provider transport"))?;
    let config = match key {
        Some(key) => OpenAIConfig::new(key),
        None => OpenAIConfig::new("").with_auth(Auth::OptionalBearer),
    };
    Ok(config.with_base_url(base_url).connect(http.clone()))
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
        Ok(Err(error)) => Err(discovery_error(&error, duration_ms)),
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

fn discovery_error(error: &ProviderError, duration_ms: u64) -> Error {
    let status = error.provider_response_status();
    let (failure, code) = if matches!(error, ProviderError::InvalidAuthentication(_))
        || matches!(
            status,
            Some(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
        ) {
        (
            Error::AuthenticationFailed,
            "provider_authentication_failed",
        )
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
    use super::*;

    #[tokio::test]
    async fn advertised_token_limits_survive_saving_and_restoring_custom_providers() {
        use axum::{Json, Router, routing::get};
        use serde_json::json;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/models",
            get(|| async {
                Json(json!({"data": [
                    {"id": "gateway-alias", "context_window": 196_608, "max_output_tokens": 32_768}
                ]}))
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut db = Connection::open_in_memory().unwrap();
        crate::store::Store::initialize(&db).unwrap();
        let key = [7; 32];
        let mut settings = Settings::load(&db, &key).unwrap();
        settings.active = None;
        let prepared = settings
            .prepare_save(
                &db,
                None,
                SaveInput {
                    name: "Gateway".into(),
                    model: "gateway-alias".into(),
                    base_url,
                    authentication: Authentication::None,
                    api_key: None,
                    revision: None,
                },
            )
            .unwrap();
        let mutation = prepared.validate().await.unwrap();
        settings
            .mutate_provider(&mut db, mutation, Default::default())
            .unwrap();

        server.abort();
        let restored = Settings::load(&db, &key).unwrap();
        for settings in [settings, restored] {
            let spec = settings.connection().unwrap().spec;
            assert_eq!(spec.input_limit(), Some(196_608));
            assert_eq!(spec.output_limit(), Some(32_768));
        }
    }
}
