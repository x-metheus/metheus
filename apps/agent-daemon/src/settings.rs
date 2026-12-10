pub(crate) mod providers;

use std::env;

use anyhow::{Context, Result, anyhow, ensure};
use rig_core::catalog::{Catalog, ModelSpec};
use rig_core::completion::{Accepts, ReplayTarget};
use rig_core::driver::{DynModel, Model};
use rig_core::operation::Completion;
use rig_core::providers::anthropic::AnthropicConfig;
use rig_core::providers::openai::OpenAIConfig;
use rig_core::providers::registry::ProviderId;
use rig_core::serve::{ErasedHandler, Serve, adapters::ModelAdapter};
use rig_core::wire::Secret;
use rig_ecs::{effects::Handler, model::Connection as RigConnection};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Deserializer, Serialize};
use url::Url;

use crate::env_or;

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Provider {
    OpenAi,
    Anthropic,
}

impl Provider {
    fn name(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
        }
    }
}

#[derive(Clone, Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename = "ActiveProvider")]
struct Selection {
    provider: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    model: String,
    source: Source,
}

#[derive(Clone, Copy, Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename = "ProviderSource", rename_all = "lowercase")]
pub(crate) enum Source {
    Saved,
    Environment,
}

#[derive(Clone, Copy, Serialize)]
#[cfg_attr(test, derive(specta::Type))]
struct StoredCredentials {
    openai: bool,
    anthropic: bool,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename = "AgentSettings", rename_all = "camelCase")]
pub(crate) struct SettingsStatus {
    active: Option<Selection>,
    stored_credentials: StoredCredentials,
    writable: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SettingsUpdate {
    provider: Provider,
    model: String,
    #[serde(default, deserialize_with = "deserialize_optional_secret")]
    api_key: Option<Secret>,
}

pub(crate) fn deserialize_optional_secret<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Secret>, D::Error> {
    String::deserialize(deserializer).map(|key| Some(Secret::from(key)))
}

pub(crate) enum Update {
    Saved(SettingsStatus),
    ConfirmationRequired,
    InvalidModel,
    InvalidKey,
    CredentialRequired,
}

/// The caller's decision about switching the active selection during work.
#[derive(Debug, Deserialize, Default, Clone, Copy)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SwitchConfirmation {
    #[serde(default)]
    confirm_switch: bool,
}

impl SwitchConfirmation {
    fn required(
        self,
        db: &Connection,
        configured: bool,
        active_executions: usize,
    ) -> rusqlite::Result<bool> {
        if self.confirm_switch {
            return Ok(false);
        }
        if active_executions != 0 {
            return Ok(true);
        }
        // Queued messages can already have a connection before Rig records the Turn start.
        db.query_row(
            "SELECT EXISTS (SELECT 1 FROM conversation_work
                            WHERE status IN ('running', 'waiting') OR (?1 AND status = 'queued'))
                    OR EXISTS (SELECT 1 FROM scheduled_tasks WHERE running = 1)
                    OR EXISTS (SELECT 1 FROM scheduled_precheck_runs)",
            [configured],
            |row| row.get(0),
        )
    }
}

struct ConfiguredModel {
    selection: Selection,
    connection: RigConnection,
}

struct Endpoints {
    openai: Option<String>,
    anthropic: Option<String>,
}

impl Endpoints {
    fn connect(
        &self,
        provider: Provider,
        model_id: String,
        source: Source,
        key: Secret,
    ) -> ConfiguredModel {
        let (model, accepts): (DynModel<Completion>, Accepts) = match provider {
            Provider::OpenAi => {
                let mut config = OpenAIConfig::new(key);
                if let Some(url) = &self.openai {
                    config = config.with_base_url(url);
                }
                let model = config.client().chat(&model_id);
                let accepts = model.wire.accepts(&model_id);
                (model.into(), accepts)
            }
            Provider::Anthropic => {
                let mut config = AnthropicConfig::new(key);
                if let Some(url) = &self.anthropic {
                    config = config.with_base_url(url);
                }
                let mut wire = config.completion(&model_id);
                // Rig supplies catalog limits. Messages requires a limit for gateway aliases too.
                wire.default_max_tokens.get_or_insert(1024);
                let accepts = wire.accepts(&model_id);
                (Model::new(wire, rig_reqwest::shared()).into(), accepts)
            }
        };
        ConfiguredModel {
            connection: model_connection(
                provider,
                &model_id,
                accepts,
                ModelTokenLimits::default(),
                |label| ModelAdapter::<Completion>::new(label, model),
            ),
            selection: Selection {
                provider: provider.name(),
                name: None,
                model: model_id,
                source,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ModelTokenLimits {
    context_window: Option<u32>,
    max_input_tokens: Option<u32>,
    max_output_tokens: Option<u32>,
}

fn model_connection<H: Serve + 'static>(
    provider: Provider,
    model_id: &str,
    accepts: Accepts,
    limits: ModelTokenLimits,
    handler: impl FnOnce(String) -> H,
) -> RigConnection {
    let provider = ProviderId::catalog(provider.name()).expect("built-in Rig provider");
    let known = Catalog::builtin().get(provider, model_id);
    // Rig's bare spec disables tools. Use the provider wire capabilities for gateway aliases.
    let mut spec = ModelSpec::new(provider, model_id)
        .with_tools(accepts.tools && known.as_ref().is_none_or(|known| known.spec.tools));
    spec.input.image = known
        .as_ref()
        .map_or(accepts.user_images, |known| known.spec.input.image);
    if let Some(known) = known {
        spec.context_window = known.spec.context_window;
        spec.max_input_tokens = known.spec.max_input_tokens;
        spec.max_output_tokens = known.spec.max_output_tokens;
    }
    // An advertised input capacity describes this connection, even if an alias matches the catalog.
    if limits.context_window.is_some() || limits.max_input_tokens.is_some() {
        spec.context_window = limits.context_window;
        spec.max_input_tokens = limits.max_input_tokens;
    }
    spec.max_output_tokens = limits.max_output_tokens.or(spec.max_output_tokens);
    let handler = handler(spec.reference());
    RigConnection {
        spec: spec.into(),
        handler: Handler(ErasedHandler::new(handler)),
    }
}

pub(crate) struct Settings {
    endpoints: Endpoints,
    active: Option<ConfiguredModel>,
    stored_credentials: StoredCredentials,
}

impl Settings {
    pub(crate) fn load(db: &Connection) -> Result<Self> {
        let endpoints = Endpoints {
            openai: endpoint("OPENAI_BASE_URL")?,
            anthropic: endpoint("ANTHROPIC_BASE_URL")?,
        };
        let saved = db
            .query_row(
                "SELECT provider, model FROM model_settings WHERE id = 1",
                [],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        let active = if let Some(custom) = providers::restore_current(db)? {
            Some(custom)
        } else if let Some((provider, model)) = saved {
            let provider = match provider.as_str() {
                "openai" => Provider::OpenAi,
                "anthropic" => Provider::Anthropic,
                _ => anyhow::bail!("saved Settings reference an unknown provider"),
            };
            let key =
                read_key(db, provider)?.context("saved Settings have no provider credential")?;
            Some(endpoints.connect(provider, model, Source::Saved, key))
        } else {
            bootstrap(&endpoints)?
        };
        let stored_credentials = db.query_row(
            "SELECT EXISTS (SELECT 1 FROM provider_credentials WHERE provider = 'openai'),
                    EXISTS (SELECT 1 FROM provider_credentials WHERE provider = 'anthropic')",
            [],
            |row| {
                Ok(StoredCredentials {
                    openai: row.get(0)?,
                    anthropic: row.get(1)?,
                })
            },
        )?;
        Ok(Self {
            endpoints,
            active,
            stored_credentials,
        })
    }

    pub(crate) fn status(&self) -> SettingsStatus {
        SettingsStatus {
            active: self.active.as_ref().map(|active| active.selection.clone()),
            stored_credentials: self.stored_credentials,
            writable: true,
        }
    }

    pub(crate) fn connection(&self) -> Option<RigConnection> {
        self.active.as_ref().map(|active| active.connection.clone())
    }

    #[cfg(test)]
    pub(crate) fn install_test_model(&mut self, handler: impl Serve + 'static) {
        let provider = Provider::OpenAi;
        let model = "test-reviewer";
        self.active = Some(ConfiguredModel {
            selection: Selection {
                provider: provider.name(),
                name: None,
                model: model.into(),
                source: Source::Environment,
            },
            connection: model_connection(
                provider,
                model,
                Accepts::TEXT,
                ModelTokenLimits::default(),
                |_| handler,
            ),
        });
    }

    pub(crate) fn update(
        &mut self,
        db: &mut Connection,
        update: SettingsUpdate,
        confirmation: SwitchConfirmation,
        active_executions: usize,
    ) -> Result<Update> {
        let SettingsUpdate {
            provider,
            model,
            api_key,
        } = update;
        if !valid_model(&model) {
            return Ok(Update::InvalidModel);
        }
        let transaction = db.transaction()?;
        let key = if let Some(key) = api_key {
            if !valid_header_token(key.expose()) {
                return Ok(Update::InvalidKey);
            }
            transaction.execute(
                "INSERT INTO provider_credentials (provider, api_key) VALUES (?1, ?2)
                 ON CONFLICT(provider) DO UPDATE SET api_key = excluded.api_key",
                params![provider.name(), key.expose()],
            )?;
            key
        } else {
            let Some(key) = read_key(&transaction, provider)? else {
                return Ok(Update::CredentialRequired);
            };
            key
        };
        let changes_selection = self.active.as_ref().is_none_or(|active| {
            active.selection.provider != provider.name() || active.selection.model != model
        });
        if changes_selection
            && confirmation.required(&transaction, self.active.is_some(), active_executions)?
        {
            return Ok(Update::ConfirmationRequired);
        }
        let active = self.endpoints.connect(provider, model, Source::Saved, key);
        transaction.execute(
            "INSERT INTO model_settings (id, provider, model) VALUES (1, ?1, ?2)
             ON CONFLICT(id) DO UPDATE SET provider = excluded.provider, model = excluded.model",
            params![provider.name(), active.selection.model],
        )?;
        transaction.execute("DELETE FROM current_provider_configuration", [])?;
        transaction.commit()?;
        self.active = Some(active);
        match provider {
            Provider::OpenAi => self.stored_credentials.openai = true,
            Provider::Anthropic => self.stored_credentials.anthropic = true,
        }
        Ok(Update::Saved(self.status()))
    }
}

fn bootstrap(endpoints: &Endpoints) -> Result<Option<ConfiguredModel>> {
    let key = env_or("OPENAI_API_KEY", "")?;
    if key.trim().is_empty() {
        return Ok(None);
    }
    ensure!(
        valid_header_token(&key),
        "OPENAI_API_KEY must be a nonempty HTTP token"
    );
    let model = env_or("METHEUS_AGENT_MODEL", "gpt-4.1-mini")?;
    ensure!(
        valid_model(&model),
        "METHEUS_AGENT_MODEL must be nonempty with no surrounding whitespace or control characters"
    );
    Ok(Some(endpoints.connect(
        Provider::OpenAi,
        model,
        Source::Environment,
        Secret::from(key),
    )))
}

fn endpoint(name: &str) -> Result<Option<String>> {
    let Some(value) = env::var_os(name) else {
        return Ok(None);
    };
    let value = value
        .into_string()
        .map_err(|_| anyhow!("{name} must be valid UTF-8"))?;
    Ok(Some(base_url(name, &value)?))
}

fn base_url(name: &str, value: &str) -> Result<String> {
    let url =
        Url::parse(value).map_err(|_| anyhow!("{name} must be an absolute HTTP(S) base URL"))?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "{name} must be an absolute HTTP(S) base URL without credentials, query, or fragment"
    );
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

fn valid_model(model: &str) -> bool {
    !model.is_empty() && model.trim() == model && !model.chars().any(char::is_control)
}

pub(crate) fn valid_header_token(token: &str) -> bool {
    !token.is_empty() && token.bytes().all(|byte| byte.is_ascii_graphic())
}

fn read_key(db: &Connection, provider: Provider) -> Result<Option<Secret>> {
    let key: Option<String> = db
        .query_row(
            "SELECT api_key FROM provider_credentials WHERE provider = ?1",
            [provider.name()],
            |row| row.get(0),
        )
        .optional()?;
    key.map(|key| {
        ensure!(valid_header_token(&key), "invalid saved provider API key");
        Ok(Secret::from(key))
    })
    .transpose()
}
