//! Shared connection configuration, Settings operations, and tool discovery.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use metheus_protocol::Problem;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::approvals::Source;
use crate::config::{McpOAuthConfig, McpReadTool};
use crate::ephemeral_credentials::SecretValue;
use crate::store::{Store, mcp::Publication};

use super::authorization::{AuthorizationAttempts, OAuthSettings, Refreshes};
use super::catalog::{AuthorizationUnavailable, CatalogEntry, CatalogInfo, Identity, Official};
use super::client::{Error as HttpError, Session, SessionKey, Sessions, endpoint};
use super::{Definition, ToolSummary};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename = "McpPermission", rename_all = "snake_case")]
pub enum Permission {
    AlwaysAllow,
    #[default]
    AutomaticReview,
    RequiresApproval,
    Blocked,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize, JsonSchema)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename = "McpAuthentication", rename_all = "snake_case")]
#[schemars(rename = "Authentication")]
pub enum Authentication {
    None,
    Bearer,
    #[serde(rename = "oauth")]
    OAuth,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename = "McpStatus", rename_all = "snake_case")]
pub enum Status {
    NotConnected,
    Connected,
    Unavailable,
    AuthorizationRequired,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SaveInput {
    pub(super) name: String,
    #[serde(default)]
    pub(super) description: String,
    pub(super) endpoint: String,
    pub(super) account: Option<String>,
    pub(super) authentication: Authentication,
    #[serde(
        default,
        deserialize_with = "crate::settings::deserialize_optional_secret"
    )]
    pub(super) credential: Option<SecretValue>,
    #[serde(default)]
    pub(super) permission: Permission,
}

#[derive(Debug, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename = "McpConfiguration", rename_all = "camelCase")]
pub struct Configuration {
    pub(super) name: String,
    pub(super) description: String,
    pub(crate) endpoint: String,
    pub(crate) account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) identity: Option<Identity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) official_app: Option<Uuid>,
    pub(crate) authentication: Authentication,
    pub(crate) permission: Permission,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub struct Binding {
    pub(crate) connection: Uuid,
    pub(crate) connection_revision: i64,
}

#[derive(Deserialize, Serialize)]
pub struct Metadata {
    pub(crate) status: Status,
    pub(crate) tools: Vec<Definition>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) oauth_grant: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) oauth_token_rejected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) retry_scope_start: Option<i64>,
    /// Official app routing scopes that remain recognizable after removal.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) removed_identities: Vec<Identity>,
}

impl Metadata {
    pub(crate) fn new(authentication: Authentication, has_credential: bool) -> Self {
        let status = if authentication == Authentication::Bearer && !has_credential {
            Status::AuthorizationRequired
        } else {
            Status::NotConnected
        };
        Self {
            status,
            tools: Vec::new(),
            oauth_grant: false,
            oauth_token_rejected: false,
            retry_scope_start: None,
            removed_identities: Vec::new(),
        }
    }
}

#[derive(Deserialize, Serialize)]
pub struct ConnectionMetadata {
    pub status: Status,
    pub oauth_grant: bool,
}

impl From<&Metadata> for ConnectionMetadata {
    fn from(metadata: &Metadata) -> Self {
        Self {
            status: metadata.status,
            oauth_grant: metadata.oauth_grant,
        }
    }
}

pub struct Entry<M = Metadata> {
    pub(crate) binding: Binding,
    pub(crate) revision: i64,
    pub(crate) configuration: Configuration,
    pub(crate) metadata: M,
    pub(crate) has_credential: bool,
}

impl<M> Entry<M> {
    pub(super) fn official_app(&self) -> Option<Uuid> {
        self.configuration.official_app
    }

    pub(crate) fn belongs_to(&self, app: Uuid) -> bool {
        self.official_app() == Some(app) && self.configuration.identity.is_some()
    }
}

impl Entry {
    pub(crate) fn retry_scope_start(&self) -> i64 {
        if self.official_app().is_some_and(|app| self.belongs_to(app)) {
            1
        } else {
            self.metadata
                .retry_scope_start
                .unwrap_or(self.binding.connection_revision)
        }
    }

    pub(super) fn matches_account(&self, requested: &str) -> bool {
        let requested = requested.trim();
        self.configuration
            .account
            .as_ref()
            .is_some_and(|label| label.eq_ignore_ascii_case(requested))
            || self
                .configuration
                .identity
                .as_ref()
                .is_some_and(|identity| identity.matches(requested))
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename = "McpApp", rename_all = "camelCase")]
pub struct AppDetail {
    pub(super) id: Uuid,
    #[serde(flatten)]
    pub(super) configuration: Configuration,
    has_credential: bool,
    pub(super) status: Status,
    tools: Vec<ToolInfo>,
    #[cfg_attr(feature = "specta", specta(type = specta_typescript::Number))]
    connection_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    official: Option<CatalogInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    connections: Option<Vec<ConnectionDetail>>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename = "McpConnection", rename_all = "camelCase")]
struct ConnectionDetail {
    id: Uuid,
    account: Option<String>,
    identity: Option<Identity>,
    status: Status,
    tools: Vec<ToolInfo>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename = "McpTool", rename_all = "camelCase")]
struct ToolInfo {
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    read_only: bool,
}

#[derive(Debug)]
pub enum SettingsError {
    InvalidField {
        problem: Problem,
        field: &'static str,
        message: &'static str,
    },
    AppNotFound,
    ConnectionNotFound,
    AttemptNotFound,
    OfficialSettingsManaged,
    PairedDeviceRequired,
    AuthorizationUnavailable(AuthorizationUnavailable),
    OauthConfigurationInvalid(&'static str),
    ConnectionEndpointChanged,
    CallbackInvalid,
    AuthorizationInProgress,
    AuthorizationBusy,
    AuthorizationStartFailed,
    Storage(anyhow::Error),
}

impl SettingsError {
    pub(super) const fn invalid(
        problem: Problem,
        field: &'static str,
        message: &'static str,
    ) -> Self {
        Self::InvalidField {
            problem,
            field,
            message,
        }
    }
}

impl From<anyhow::Error> for SettingsError {
    fn from(error: anyhow::Error) -> Self {
        Self::Storage(error)
    }
}

impl SaveInput {
    pub(super) fn validate(self) -> Result<(Configuration, Option<SecretValue>), SettingsError> {
        const MAX_NAME_BYTES: u32 = 120;
        const MAX_DESCRIPTION_BYTES: u32 = 2048;
        const MAX_ENDPOINT_BYTES: u32 = 4096;
        const MAX_TOKEN_BYTES: u32 = 8192;

        if self.authentication == Authentication::OAuth {
            return Err(SettingsError::invalid(
                Problem::McpCustomOauthUnsupported,
                "authentication",
                "Use the official app's authorization flow.",
            ));
        }
        let name = self.name.trim();
        let description = self.description.trim();
        let account = self
            .account
            .as_deref()
            .map(str::trim)
            .filter(|account| !account.is_empty());
        if name.is_empty()
            || name.len() > MAX_NAME_BYTES as usize
            || name.chars().any(char::is_control)
        {
            return Err(SettingsError::invalid(
                Problem::McpNameInvalid {
                    max_bytes: MAX_NAME_BYTES,
                },
                "name",
                "Enter an app name of up to 120 bytes.",
            ));
        }
        if description.len() > MAX_DESCRIPTION_BYTES as usize {
            return Err(SettingsError::invalid(
                Problem::McpDescriptionTooLong {
                    max_bytes: MAX_DESCRIPTION_BYTES,
                },
                "description",
                "Enter a description of up to 2048 bytes.",
            ));
        }
        if account.is_some_and(|account| {
            account.len() > MAX_NAME_BYTES as usize || account.chars().any(char::is_control)
        }) {
            return Err(SettingsError::invalid(
                Problem::McpAccountInvalid {
                    max_bytes: MAX_NAME_BYTES,
                },
                "account",
                "Enter an account name of up to 120 bytes.",
            ));
        }
        let endpoint = endpoint(&self.endpoint)
            .map(String::from)
            .filter(|url| url.len() <= MAX_ENDPOINT_BYTES as usize)
            .ok_or(SettingsError::invalid(
                Problem::McpEndpointInvalid {
                    max_bytes: MAX_ENDPOINT_BYTES,
                },
                "endpoint",
                "Enter an HTTP or HTTPS endpoint without URL credentials or a fragment.",
            ))?;
        if let Some(key) = &self.credential {
            if self.authentication != Authentication::Bearer {
                return Err(SettingsError::invalid(
                    Problem::McpBearerTokenMustBeOmitted,
                    "credential",
                    "Omit the bearer token when using no authentication.",
                ));
            }
            let key = key.expose();
            if key.is_empty()
                || key.len() > MAX_TOKEN_BYTES as usize
                || !key.bytes().all(|byte| byte.is_ascii_graphic())
            {
                return Err(SettingsError::invalid(
                    Problem::McpBearerTokenInvalid {
                        max_bytes: MAX_TOKEN_BYTES,
                    },
                    "credential",
                    "Enter a valid bearer token.",
                ));
            }
        }
        Ok((
            Configuration {
                name: name.to_owned(),
                description: description.to_owned(),
                endpoint,
                account: account.map(str::to_owned),
                identity: None,
                official_app: None,
                authentication: self.authentication,
                permission: self.permission,
            },
            self.credential,
        ))
    }
}

#[derive(Clone)]
pub struct Registry(Arc<Connections>);

struct Connections {
    store: Store,
    sessions: Sessions,
    reads: ReadReviews,
    official: Official,
    oauth: OAuthSettings,
    authorization: AuthorizationAttempts,
    refreshes: Refreshes,
}

#[derive(Clone, Default)]
pub(crate) struct ReadReviews(Arc<[ReviewedRead]>);

struct ReviewedRead {
    endpoint: String,
    name: String,
    input_schema: Value,
    fingerprint: String,
}

impl ReadReviews {
    // Only a complete definition can establish a match, including at execution.
    pub(crate) fn evidence(&self, endpoint: &str, tool: &Definition) -> Option<&str> {
        self.0
            .iter()
            .find(|read| {
                read.endpoint == endpoint
                    && read.name == tool.name
                    && read.input_schema == tool.input_schema
            })
            .map(|read| read.fingerprint.as_str())
    }

    pub(super) fn verifies(&self, endpoint: &str, tool: &ToolSummary) -> bool {
        tool.review.as_ref().is_some_and(|fingerprint| {
            self.0.iter().any(|read| {
                read.endpoint == endpoint
                    && read.name == tool.name
                    && read.fingerprint == *fingerprint
            })
        })
    }
}

impl Registry {
    pub fn new(
        store: Store,
        reads: Vec<McpReadTool>,
        oauth: McpOAuthConfig,
        port: u16,
    ) -> Result<Self> {
        let oauth = OAuthSettings::new(oauth, port)?;
        let official = Official::load(oauth.fixture_endpoint()?)?;
        let reads = reads
            .into_iter()
            .map(|read| {
                let endpoint =
                    Context::context(endpoint(&read.endpoint), "invalid reviewed MCP endpoint")?;
                let input_schema: Value = Context::context(
                    serde_json::from_str(&read.input_schema),
                    "invalid reviewed MCP input schema JSON",
                )?;
                ensure!(
                    input_schema["type"] == "object" && !read.name.is_empty(),
                    "invalid reviewed MCP definition"
                );
                // Bind persisted evidence to this exact review across daemon upgrades.
                let fingerprint = crate::precheck::sha256_hex(&serde_json::to_vec(&(
                    endpoint.as_str(),
                    &read.name,
                    &input_schema,
                ))?);
                Ok(ReviewedRead {
                    fingerprint,
                    endpoint: endpoint.into(),
                    name: read.name,
                    input_schema,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self(Arc::new(Connections {
            store,
            sessions: Sessions::default(),
            reads: ReadReviews(reads.into()),
            official,
            oauth,
            authorization: AuthorizationAttempts::default(),
            refreshes: Refreshes::default(),
        })))
    }

    pub async fn list(&self) -> Result<Vec<AppDetail>, SettingsError> {
        let mut apps = Vec::new();
        let mut official = BTreeMap::<_, Vec<_>>::new();
        for entry in self.0.store.list_mcp().await? {
            if entry.configuration.authentication == Authentication::OAuth {
                let app = entry.official_app().unwrap_or(entry.binding.connection);
                official.entry(app).or_default().push(entry);
            } else {
                apps.push(self.summary(entry));
            }
        }
        for app in &self.0.official.catalog {
            let entries = official.remove(&app.id).unwrap_or_default();
            let permissions = entries
                .iter()
                .find(|entry| entry.binding.connection == app.id)
                .map(|entry| entry.configuration.permission);
            apps.push(self.official_summary(app, permissions, entries));
        }
        Ok(apps)
    }

    pub async fn save(
        &self,
        id: Option<Uuid>,
        input: SaveInput,
    ) -> Result<AppDetail, SettingsError> {
        if id.is_some_and(|id| self.0.official.app(id).is_some()) {
            return Err(SettingsError::OfficialSettingsManaged);
        }
        let (configuration, credential) = input.validate()?;
        self.save_configuration(id, configuration, credential).await
    }

    pub(super) async fn save_configuration(
        &self,
        id: Option<Uuid>,
        configuration: Configuration,
        credential: Option<SecretValue>,
    ) -> Result<AppDetail, SettingsError> {
        let (entry, old) = self
            .0
            .store
            .save_mcp(id, configuration, credential)
            .await?
            .ok_or(SettingsError::AppNotFound)?;
        if let Some(old) = old {
            self.discard_transport(old);
        }
        Ok(self.summary(entry))
    }

    pub async fn official_permissions(
        &self,
        id: Uuid,
        permission: Permission,
    ) -> Result<AppDetail, SettingsError> {
        let service = self.0.official.app(id).ok_or(SettingsError::AppNotFound)?;
        self.0
            .store
            .save_mcp_app_permissions(service.default_entry(), permission)
            .await?;
        self.official_detail(service).await
    }

    pub async fn delete(&self, id: Uuid) -> Result<(), SettingsError> {
        let old = self
            .0
            .store
            .delete_mcp(id, None)
            .await?
            .ok_or(SettingsError::AppNotFound)?;
        self.discard_transport(old);
        Ok(())
    }

    /// Local display metadata only. Reading a status must never start discovery,
    /// contact a server or substitute a connection or account label.
    pub async fn app_name(&self, id: Uuid) -> Result<Option<String>, SettingsError> {
        if let Some(app) = self.0.official.app(id) {
            return Ok(Some(app.name().to_owned()));
        }
        Ok(self
            .0
            .store
            .mcp_entry(id)
            .await?
            .filter(|entry| {
                let config = &entry.configuration;
                config.authentication != Authentication::OAuth
                    && !config
                        .account
                        .as_deref()
                        .is_some_and(|account| config.name.eq_ignore_ascii_case(account))
                    && config.name != config.endpoint
            })
            .map(|entry| entry.configuration.name))
    }

    pub async fn detail(&self, id: Uuid) -> Result<AppDetail, SettingsError> {
        if let Some(app) = self.0.official.app(id) {
            return self.official_detail(app).await;
        }
        let entry = self
            .0
            .store
            .mcp_entry(id)
            .await?
            .filter(|entry| entry.configuration.authentication != Authentication::OAuth)
            .ok_or(SettingsError::AppNotFound)?;
        let (entry, _, _) = self
            .discover(&entry)
            .await?
            .ok_or(SettingsError::AppNotFound)?;
        Ok(self.summary(entry))
    }

    async fn official_detail(&self, app: &CatalogEntry) -> Result<AppDetail, SettingsError> {
        let (permissions, mut connections) = self.0.store.official_mcp_app(app.id).await?;
        if self.oauth_settings().app(app).is_some() {
            let mut discovered = Vec::with_capacity(connections.len());
            for entry in connections {
                if let Some((entry, _, _)) = self.discover(&entry).await? {
                    discovered.push(entry);
                }
            }
            connections = discovered;
        }
        Ok(self.official_summary(app, permissions, connections))
    }

    pub async fn remove_official_connection(
        &self,
        app: Uuid,
        connection: Uuid,
    ) -> Result<(), SettingsError> {
        let service = self.0.official.app(app).ok_or(SettingsError::AppNotFound)?;
        let old = self
            .0
            .store
            .delete_mcp(connection, Some(service.default_entry()))
            .await?
            .ok_or(SettingsError::ConnectionNotFound)?;
        self.discard_transport(old);
        Ok(())
    }

    pub(super) fn reviews(&self) -> &ReadReviews {
        &self.0.reads
    }

    pub(super) fn is_read(&self, endpoint: &str, tool: &Definition) -> bool {
        self.reviews().evidence(endpoint, tool).is_some()
    }

    fn tool_summaries(&self, endpoint: &str, tools: Vec<Definition>) -> Vec<ToolInfo> {
        tools
            .into_iter()
            .map(|tool| {
                let read_only = self.is_read(endpoint, &tool);
                ToolInfo {
                    name: tool.name,
                    description: tool.description,
                    read_only,
                }
            })
            .collect()
    }

    /// Local prerequisites shared by Settings, account browsing and Tool Discovery.
    /// Execution still obtains and verifies the live grant under the refresh lock.
    pub(super) fn official_authorized(
        &self,
        app: &CatalogEntry,
        config: &Configuration,
        metadata: &ConnectionMetadata,
    ) -> bool {
        self.oauth_settings().app(app).is_some()
            && metadata.oauth_grant
            && config.endpoint == app.endpoint()
    }

    fn official_summary(
        &self,
        app: &CatalogEntry,
        permission: Option<Permission>,
        entries: Vec<Entry>,
    ) -> AppDetail {
        let mut detail = self.summary(app.default_entry());
        let oauth = self.oauth_settings();
        let authorization = oauth.authorization_app(app).map(|_| oauth.mode());
        let configured = authorization.is_ok();
        detail.official = Some(app.info(authorization));
        if configured {
            detail.status = Status::NotConnected;
        }
        if let Some(permission) = permission {
            detail.configuration.permission = permission;
        }
        let connections: Vec<_> = entries
            .into_iter()
            .filter(|entry| entry.belongs_to(app.id))
            .map(|entry| ConnectionDetail {
                id: entry.binding.connection,
                status: if self.official_authorized(
                    app,
                    &entry.configuration,
                    &ConnectionMetadata::from(&entry.metadata),
                ) {
                    entry.metadata.status
                } else {
                    Status::AuthorizationRequired
                },
                tools: self.tool_summaries(&entry.configuration.endpoint, entry.metadata.tools),
                account: entry.configuration.account,
                identity: entry.configuration.identity,
            })
            .collect();
        detail.connection_count = connections.len();
        detail.has_credential = !connections.is_empty();
        for status in [
            Status::Connected,
            Status::AuthorizationRequired,
            Status::Unavailable,
        ] {
            if connections.iter().any(|entry| entry.status == status) {
                detail.status = status;
                break;
            }
        }
        detail.connections = Some(connections);
        detail
    }

    fn summary(&self, entry: Entry) -> AppDetail {
        let status = entry.metadata.status;
        let tools = self.tool_summaries(&entry.configuration.endpoint, entry.metadata.tools);
        AppDetail {
            id: entry.binding.connection,
            configuration: entry.configuration,
            has_credential: entry.has_credential,
            status,
            tools,
            official: None,
            connection_count: usize::from(status == Status::Connected || entry.has_credential),
            connections: None,
        }
    }

    pub(super) async fn discover(
        &self,
        entry: &Entry,
    ) -> Result<Option<(Entry, Option<Arc<Session>>, Option<SecretValue>)>> {
        let refresh = self.refreshes().lock(entry.binding.connection).await;
        Ok(self
            .discover_current(entry, ListingPolicy::Live, refresh)
            .await?
            .map(|result| (result.entry, result.session, result.credential)))
    }

    pub(super) async fn discover_current(
        &self,
        selected: &Entry,
        policy: ListingPolicy,
        refresh: tokio::sync::OwnedMutexGuard<()>,
    ) -> Result<Option<Listing>> {
        let expected = selected.binding;
        let Some((entry, stored_credential)) =
            self.0.store.mcp_snapshot(expected.connection).await?
        else {
            return Ok(None);
        };
        let binding = entry.binding;
        if binding != expected || entry.revision != selected.revision {
            return Ok(None);
        }
        if entry.configuration.authentication != Authentication::None && stored_credential.is_none()
        {
            return Ok(Some(Listing {
                entry,
                session: None,
                credential: None,
                authorization: None,
            }));
        }
        let oauth = entry.configuration.authentication == Authentication::OAuth;
        // Only the rotating token exchange needs to outlive cancellation.
        // Keep the guard until publication so a later traversal cannot overtake us.
        let (entry, credential, _refresh) = if oauth {
            let registry = self.clone();
            tokio::spawn(async move {
                let credential = registry.oauth_access(&entry).await.map(Some);
                (entry, credential, refresh)
            })
            .await?
        } else {
            (entry, Ok(stored_credential), refresh)
        };
        // OAuth access may have rotated the grant under the connection lock.
        // Bind the listing to the resulting scope before contacting the peer.
        let Some(scope) = self
            .store()
            .mcp_directory_scope(binding, entry.revision)
            .await?
        else {
            return Ok(None);
        };
        let authorization = scope.authorization;
        if matches!(policy, ListingPolicy::ReuseFresh)
            && scope.fresh
            && credential.is_ok()
            && entry.metadata.status == Status::Connected
        {
            return Ok(Some(Listing {
                entry,
                session: None,
                credential: None,
                authorization: Some(authorization),
            }));
        }
        let (discovered, credential) = match credential {
            Ok(credential) => (
                self.fetch_tools(
                    &entry,
                    authorization,
                    credential.as_ref().map(SecretValue::expose),
                )
                .await,
                credential,
            ),
            Err(error) => (Err(error), None),
        };
        let (publication, session) = match discovered {
            Ok((session, tools, expires)) => (
                Publication::Connected {
                    tools,
                    reviews: self.reviews().clone(),
                    expires,
                },
                Some(session),
            ),
            Err(HttpError::Unavailable)
                if oauth && credential.is_none() && entry.metadata.oauth_token_rejected =>
            {
                (Publication::RefreshUnavailableAfterRejection, None)
            }
            Err(error) => (
                failed_listing(error, entry.configuration.authentication),
                None,
            ),
        };
        let refreshed = self
            .0
            .store
            .publish_mcp(binding, authorization, Some(scope.generation), publication)
            .await?;
        Ok(refreshed.map(|entry| Listing {
            entry,
            session,
            credential,
            authorization: Some(authorization),
        }))
    }

    async fn fetch_tools(
        &self,
        entry: &Entry,
        authorization: Uuid,
        credential: Option<&str>,
    ) -> ToolDiscovery {
        let binding = entry.binding;
        let session = self
            .0
            .sessions
            .authorized(
                SessionKey {
                    binding,
                    authorization,
                },
                Some(self.store()),
                &entry.configuration.endpoint,
                credential,
            )
            .await?;
        let (mut tools, expires) = session.listing().await?;
        if let Some(key) = credential {
            redact_tools(&mut tools, key);
        }
        Ok((session, tools, expires))
    }

    pub(super) async fn resolve(
        &self,
        app: Uuid,
        account: Option<&str>,
        connection: Option<&str>,
        source: Option<Source>,
    ) -> Result<Entry, SelectionError> {
        let selected = connection
            .map(|id| Uuid::parse_str(id).map_err(|_| SelectionError::Reconnect))
            .transpose()?;
        if self.official_app(app).is_none() {
            let entry = self
                .store()
                .mcp_entry(app)
                .await?
                .filter(|entry| entry.configuration.authentication != Authentication::OAuth)
                .ok_or(SelectionError::Missing)?;
            if selected.is_some_and(|id| id != app)
                || account.is_some_and(|account| !entry.matches_account(account))
            {
                return Err(SelectionError::NoAccount);
            }
            return Ok(entry);
        }
        let (entries, removed) = self.0.store.official_mcp_connections(app).await?;
        if let Some(id) = selected
            && !entries.iter().any(|entry| entry.binding.connection == id)
        {
            return Err(SelectionError::Reconnect);
        }
        let multiple = entries.len() > 1;
        let request = match source.filter(|_| multiple || !removed.is_empty()) {
            Some(source) => self.0.store.approval_source_text(source).await?,
            None => None,
        };
        let request = request.map(|text| text.to_lowercase());
        if let Some(text) = request.as_deref()
            && removed.iter().any(|identity| {
                names_identity(text, identity)
                    && !entries.iter().any(|entry| {
                        entry
                            .configuration
                            .identity
                            .as_ref()
                            .is_some_and(|current| current.same_as(identity))
                    })
                    && (account.is_none_or(|account| {
                        !names_account(text, account)
                            || identity.matches(account.trim())
                            || identity.label().eq_ignore_ascii_case(account.trim())
                    }) || identity.selectors().into_iter().any(|selector| {
                        names_account(text, selector)
                            && !entries.iter().any(|entry| {
                                entry
                                    .configuration
                                    .identity
                                    .as_ref()
                                    .is_some_and(|current| current.matches(selector))
                            })
                    }))
            })
        {
            return Err(SelectionError::NoAccount);
        }
        let named_in_request = |entry: &Entry| {
            request.as_deref().is_some_and(|text| {
                entry
                    .configuration
                    .account
                    .as_deref()
                    .is_some_and(|account| names_account(text, account))
                    || entry
                        .configuration
                        .identity
                        .as_ref()
                        .is_some_and(|identity| names_identity(text, identity))
            })
        };
        let use_named = account.is_none() && entries.iter().any(named_in_request);
        if account.is_none() && !use_named && multiple {
            return Err(SelectionError::Ambiguous);
        }
        let mut candidates = entries.into_iter().filter(|entry| {
            entry.belongs_to(app)
                && match account {
                    Some(account) => entry.matches_account(account),
                    None if use_named => named_in_request(entry),
                    None => true,
                }
        });
        let entry = match (candidates.next(), candidates.next()) {
            (Some(entry), None) => entry,
            (Some(_), Some(_)) => return Err(SelectionError::Ambiguous),
            _ if account.is_some() => return Err(SelectionError::NoAccount),
            _ => return Err(SelectionError::Reconnect),
        };
        if selected.is_some_and(|id| id != entry.binding.connection) {
            return Err(if account.is_some() {
                SelectionError::NoAccount
            } else {
                SelectionError::Reconnect
            });
        }
        if multiple
            && let Some(account) = account
            && !request
                .as_deref()
                .is_some_and(|text| names_account(text, account))
        {
            return Err(SelectionError::Ambiguous);
        }
        Ok(entry)
    }

    pub fn store(&self) -> &Store {
        &self.0.store
    }

    pub(super) fn official_app(&self, id: Uuid) -> Option<&CatalogEntry> {
        self.0.official.app(id)
    }

    pub(super) fn oauth_settings(&self) -> &OAuthSettings {
        &self.0.oauth
    }

    pub(super) fn authorization_attempts(&self) -> &AuthorizationAttempts {
        &self.0.authorization
    }

    pub(super) fn refreshes(&self) -> &Refreshes {
        &self.0.refreshes
    }

    pub(super) fn discard_transport(&self, binding: Binding) {
        self.0.sessions.discard(binding);
    }

    pub(super) async fn probe_authorized(
        &self,
        entry: &Entry,
        credential: &str,
    ) -> Result<Vec<Definition>, HttpError> {
        let mut tools = self
            .0
            .sessions
            .probe(&entry.configuration.endpoint, credential)
            .await?;
        redact_tools(&mut tools, credential);
        Ok(tools)
    }

    pub(super) async fn mark_transport_failed(
        &self,
        binding: Binding,
        session: &Arc<Session>,
        error: HttpError,
        authentication: Authentication,
    ) {
        let oauth = authentication == Authentication::OAuth;
        if oauth && error == HttpError::ScopeDenied {
            return;
        }
        let _refresh = if oauth {
            Some(self.refreshes().lock(binding.connection).await)
        } else {
            None
        };
        if let Some(authorization) = self.0.sessions.discard_current(binding, session) {
            let _ = self
                .0
                .store
                .publish_mcp(
                    binding,
                    authorization,
                    None,
                    failed_listing(error, authentication),
                )
                .await;
        }
    }
}

pub(super) enum ListingPolicy {
    Live,
    ReuseFresh,
}

pub(super) struct Listing {
    pub(super) entry: Entry,
    pub(super) authorization: Option<Uuid>,
    session: Option<Arc<Session>>,
    credential: Option<SecretValue>,
}

impl Listing {
    pub(super) fn is_cached(&self) -> bool {
        self.authorization.is_some() && self.session.is_none()
    }
}

type ToolDiscovery =
    Result<(Arc<Session>, Vec<Definition>, Option<tokio::time::Instant>), HttpError>;

fn redact_tools(tools: &mut Vec<Definition>, key: &str) {
    tools.retain(|tool| !tool.name.contains(key) && !contains_credential(&tool.input_schema, key));
    for tool in tools {
        if let Some(description) = &mut tool.description
            && description.contains(key)
        {
            *description = redact_text(description, key);
        }
    }
}

fn failed_listing(error: HttpError, authentication: Authentication) -> Publication {
    match (error, authentication) {
        (HttpError::TokenRejected, Authentication::OAuth) => Publication::TokenRejected,
        (HttpError::ScopeDenied, Authentication::OAuth) => Publication::Unavailable,
        (HttpError::Authorization | HttpError::TokenRejected | HttpError::ScopeDenied, _) => {
            Publication::AuthorizationRequired
        }
        _ => Publication::Unavailable,
    }
}

pub(super) fn redact_text(text: &str, key: &str) -> String {
    text.replace(key, "[credential removed]")
}

fn contains_credential(value: &Value, key: &str) -> bool {
    match value {
        Value::String(text) => text.contains(key),
        Value::Array(values) => values.iter().any(|value| contains_credential(value, key)),
        Value::Object(values) => values
            .iter()
            .any(|(name, value)| name.contains(key) || contains_credential(value, key)),
        _ => false,
    }
}

#[derive(Debug)]
pub(super) enum SelectionError {
    Ambiguous,
    Missing,
    NoAccount,
    Reconnect,
    Storage,
}

impl From<anyhow::Error> for SelectionError {
    fn from(_: anyhow::Error) -> Self {
        Self::Storage
    }
}

fn names_identity(request: &str, identity: &Identity) -> bool {
    identity
        .selectors()
        .into_iter()
        .any(|selector| names_account(request, selector))
}

fn names_account(request: &str, account: &str) -> bool {
    let account = account.trim().to_lowercase();
    !account.is_empty()
        && request.match_indices(&account).any(|(start, name)| {
            !request[..start].ends_with(char::is_alphanumeric)
                && !request[start + name.len()..].starts_with(char::is_alphanumeric)
        })
}
