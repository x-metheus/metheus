//! Saved OpenAI-compatible Responses configurations and discovery inputs.

use anyhow::{Context, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::agent::providers::connect_responses;
use crate::ephemeral_credentials::SecretValue;

use super::{
    ConfiguredModel, ModelTokenLimits, Selection, Settings, Source, base_url,
    deserialize_optional_secret, valid_header_token, valid_model,
};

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
    api_key: Option<SecretValue>,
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
    api_key: Option<SecretValue>,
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

/// Normalized provider endpoint and the credential selected for it.
#[derive(Debug)]
pub(crate) struct DiscoveryTarget {
    base_url: String,
    api_key: Option<SecretValue>,
}

impl DiscoveryTarget {
    fn new(base_url: String, api_key: Option<SecretValue>) -> anyhow::Result<Self> {
        if let Some(key) = &api_key {
            ensure!(
                valid_header_token(key.expose()),
                "invalid saved provider API key"
            );
        }
        Ok(Self { base_url, api_key })
    }

    pub(crate) fn base_url(&self) -> &str {
        &self.base_url
    }

    pub(crate) fn api_key(&self) -> Option<&SecretValue> {
        self.api_key.as_ref()
    }
}

/// Candidate configuration and expected revision captured before network validation.
#[derive(Debug)]
pub(crate) struct PreparedSave {
    edit: Option<(Uuid, i64)>,
    name: String,
    model: String,
    target: DiscoveryTarget,
}

impl PreparedSave {
    pub(crate) fn model(&self) -> &str {
        &self.model
    }

    pub(crate) fn target(&self) -> &DiscoveryTarget {
        &self.target
    }

    pub(crate) fn validated(self, limits: ModelTokenLimits) -> ValidatedSave {
        ValidatedSave {
            prepared: self,
            limits,
        }
    }
}

pub(crate) enum Mutation {
    Save(Box<ValidatedSave>),
    Activate(Uuid),
}

/// Candidate configuration with the selected model's discovered token limits.
#[derive(Debug)]
pub(crate) struct ValidatedSave {
    prepared: PreparedSave,
    limits: ModelTokenLimits,
}

struct Saved {
    name: String,
    base_url: String,
    model: String,
    api_key: Option<SecretValue>,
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
                    api_key: row.get::<_, Option<String>>(3)?.map(SecretValue::from),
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
        let target = DiscoveryTarget::new(self.base_url, self.api_key)?;
        responses_connection(
            &target,
            self.name,
            self.model,
            id,
            self.revision,
            self.limits,
        )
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

pub(crate) fn prepare_discovery(
    db: &Connection,
    input: DiscoveryInput,
) -> Result<DiscoveryTarget, Error> {
    prepare_target(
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
    let target = prepare_target(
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
        target,
    })
}

fn prepare_target(
    db: &Connection,
    id: Option<Uuid>,
    url: &str,
    authentication: Authentication,
    key: Option<SecretValue>,
    expected_revision: Option<i64>,
) -> Result<DiscoveryTarget, Error> {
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
    Ok(DiscoveryTarget::new(base_url, key)?)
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
                            target,
                        },
                    limits,
                } = *save;
                let id = edit.map_or_else(Uuid::new_v4, |(id, _)| id);
                let api_key = target.api_key().map(SecretValue::expose);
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
                            target.base_url(),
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
                            id.as_bytes(), name, target.base_url(), model, api_key,
                            limits.context_window, limits.max_input_tokens, limits.max_output_tokens,
                        ],
                    )?;
                    if self.active.is_none() {
                        select(&transaction, id)?;
                    }
                    0
                };
                if current_id(&transaction)? == Some(id) {
                    Some(responses_connection(
                        &target, name, model, id, revision, limits,
                    )?)
                } else {
                    None
                }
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

fn responses_connection(
    target: &DiscoveryTarget,
    name: String,
    model: String,
    id: Uuid,
    revision: i64,
    limits: ModelTokenLimits,
) -> anyhow::Result<ConfiguredModel> {
    Ok(ConfiguredModel {
        connection: connect_responses(target, &model, id, revision, limits)?,
        selection: Selection {
            provider: "custom",
            name: Some(name),
            model,
            source: Source::Saved,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::{Authentication, Error, ModelTokenLimits, Mutation, SaveInput};
    use crate::agent::providers::validate_save;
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
        let edit = validate_save(edit).await.unwrap();
        settings
            .mutate_provider(
                &mut db,
                Mutation::Save(Box::new(edit)),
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
        let create = validate_save(create).await.unwrap();
        let saved = settings
            .mutate_provider(
                &mut db,
                Mutation::Save(Box::new(create)),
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
        let edit = validate_save(edit).await.unwrap();
        restored
            .mutate_provider(
                &mut db,
                Mutation::Save(Box::new(edit)),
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
