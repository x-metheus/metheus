//! SQLite-backed Web Search credentials and default provider selection.

use std::env;

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use zeroize::Zeroizing;

use super::Store;
use crate::settings::Source;

/// A supported public Web Search provider.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Provider {
    Brave,
    Tavily,
}

impl Provider {
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Brave => "brave",
            Self::Tavily => "tavily",
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Input {
    default_provider: Option<Provider>,
    #[serde(default)]
    brave_api_key: KeyUpdate,
    #[serde(default)]
    tavily_api_key: KeyUpdate,
}

#[derive(Default)]
enum KeyUpdate {
    #[default]
    Preserve,
    Remove,
    Replace(Zeroizing<String>),
}

impl<'de> Deserialize<'de> for KeyUpdate {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match Option::<String>::deserialize(deserializer)? {
            Some(key) if !key.is_empty() => Self::Replace(Zeroizing::new(key)),
            _ => Self::Remove,
        })
    }
}

impl KeyUpdate {
    fn valid(&self) -> bool {
        match self {
            Self::Replace(key) => valid_key(key),
            Self::Preserve | Self::Remove => true,
        }
    }

    fn apply(self, key: &mut Option<Zeroizing<String>>) {
        match self {
            Self::Preserve => {}
            Self::Remove => *key = None,
            Self::Replace(value) => *key = Some(value),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Status {
    default_provider: Option<Provider>,
    source: Option<Source>,
    brave: ProviderStatus,
    tavily: ProviderStatus,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProviderStatus {
    has_api_key: bool,
    source: Option<Source>,
}

pub(crate) enum Update {
    Saved(Status),
    InvalidKey,
    UnconfiguredDefault,
}

#[derive(Default)]
pub(crate) struct Configuration {
    pub(crate) default_provider: Option<Provider>,
    brave: Option<Zeroizing<String>>,
    tavily: Option<Zeroizing<String>>,
}

impl Configuration {
    pub(crate) fn key(&self, provider: Provider) -> Option<&str> {
        match provider {
            Provider::Brave => self.brave.as_ref(),
            Provider::Tavily => self.tavily.as_ref(),
        }
        .map(|key| key.as_str())
    }

    fn first_configured(&self) -> Option<Provider> {
        [Provider::Brave, Provider::Tavily]
            .into_iter()
            .find(|&provider| self.key(provider).is_some())
    }

    fn status(&self, source: Source) -> Status {
        let provider_status = |provider| {
            let has_api_key = self.key(provider).is_some();
            ProviderStatus {
                has_api_key,
                source: has_api_key.then_some(source),
            }
        };
        Status {
            default_provider: self.default_provider,
            source: self.default_provider.map(|_| source),
            brave: provider_status(Provider::Brave),
            tavily: provider_status(Provider::Tavily),
        }
    }

    fn environment() -> Self {
        let key = |name: &str| {
            env::var(name)
                .ok()
                .map(Zeroizing::new)
                .filter(|key| valid_key(key))
        };
        let mut config = Self {
            brave: key("BRAVE_API_KEY"),
            tavily: key("TAVILY_API_KEY"),
            ..Self::default()
        };
        config.default_provider = config.first_configured();
        config
    }

    fn saved(db: &Connection) -> Result<Self> {
        let record = db
            .query_row(
                "SELECT default_provider, brave_api_key, tavily_api_key
                 FROM web_search_settings WHERE slot = 1",
                [],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?.map(Zeroizing::new),
                        row.get::<_, Option<String>>(2)?.map(Zeroizing::new),
                    ))
                },
            )
            .optional()?;
        let Some((default_provider, brave, tavily)) = record else {
            return Ok(Self::default());
        };
        ensure!(
            brave.iter().chain(&tavily).all(|key| valid_key(key)),
            "invalid saved Web Search API key"
        );
        let default_provider = match default_provider.as_str() {
            "brave" => Provider::Brave,
            "tavily" => Provider::Tavily,
            _ => anyhow::bail!("invalid saved Web Search default provider"),
        };
        Ok(Self {
            default_provider: Some(default_provider),
            brave,
            tavily,
        })
    }

    fn effective(self) -> (Self, Source) {
        if self.default_provider.is_some() {
            (self, Source::Saved)
        } else {
            (Self::environment(), Source::Environment)
        }
    }
}

fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.bytes().all(|byte| matches!(byte, b' '..=b'~'))
}

pub(super) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS web_search_settings (
            slot INTEGER PRIMARY KEY CHECK (slot = 1),
            default_provider TEXT NOT NULL,
            brave_api_key TEXT,
            tavily_api_key TEXT,
            CHECK ((default_provider = 'brave' AND brave_api_key IS NOT NULL) OR
                   (default_provider = 'tavily' AND tavily_api_key IS NOT NULL))
        );",
    )
}

impl Store {
    /// Reads the latest effective credentials for a tool invocation.
    pub(crate) async fn web_search_configuration(&self) -> Result<Configuration> {
        self.run(|db| Ok(Configuration::saved(&db.connection)?.effective().0))
            .await
    }

    /// Returns effective provider and key presence metadata.
    pub(crate) async fn web_search_status(&self) -> Result<Status> {
        self.run(|db| {
            let (config, source) = Configuration::saved(&db.connection)?.effective();
            Ok(config.status(source))
        })
        .await
    }

    /// Applies a partial Web Search update and returns the committed status.
    pub(crate) async fn update_web_search(&self, input: Input) -> Result<Update> {
        if !input.brave_api_key.valid() || !input.tavily_api_key.valid() {
            return Ok(Update::InvalidKey);
        }
        self.run(move |db| {
            let tx = db.connection.transaction()?;
            let mut config = Configuration::saved(&tx)?;
            input.brave_api_key.apply(&mut config.brave);
            input.tavily_api_key.apply(&mut config.tavily);
            if let Some(provider) = input.default_provider
                && config.key(provider).is_none()
            {
                return Ok(Update::UnconfiguredDefault);
            }
            config.default_provider = input
                .default_provider
                .or(config.default_provider)
                .filter(|&provider| config.key(provider).is_some())
                .or_else(|| config.first_configured());
            if let Some(provider) = config.default_provider {
                tx.execute(
                    "INSERT INTO web_search_settings (slot, default_provider, brave_api_key, tavily_api_key)
                     VALUES (1, ?1, ?2, ?3)
                     ON CONFLICT(slot) DO UPDATE SET
                        default_provider = excluded.default_provider,
                        brave_api_key = excluded.brave_api_key,
                        tavily_api_key = excluded.tavily_api_key",
                    params![provider.id(), config.key(Provider::Brave), config.key(Provider::Tavily)],
                )?;
            } else {
                tx.execute("DELETE FROM web_search_settings WHERE slot = 1", [])?;
            }
            tx.commit().context("commit Web Search settings")?;
            let (config, source) = config.effective();
            Ok(Update::Saved(config.status(source)))
        })
        .await
    }
}
