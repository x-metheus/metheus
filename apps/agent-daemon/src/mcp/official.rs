//! The retained official catalog and Linear's publisher-mediated OAuth grant.

use std::collections::BTreeMap;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{TimeDelta, Utc};
use reqwest::{Client, StatusCode};
use ring::digest::{SHA256, digest};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq as _;
use tokio::sync::{Mutex, OwnedMutexGuard};
use zeroize::Zeroizing;

use super::{
    Authentication, Binding, Configuration, Entry, Metadata, Registry, Result, Secret,
    SettingsError, Status, Url, Uuid, Value, json,
};

const LINEAR: &str = "linear";
pub(crate) const CALLBACK: &str = "/api/plugins/oauth/callback";
const FLOW_LIFETIME: Duration = Duration::from_secs(15 * 60);
const BROWSER_SETUP: &str = "Linear authorization is unavailable pending verification of independent workspace and account grants.";
const BROWSER_START_FAILED: &str =
    "Could not start Linear authorization through the broker. Try again.";
const NO_ROUTE: &str = "Authorization for this service is unavailable in Metheus.";
const DENIED: &str = "Linear authorization was cancelled or denied.";
const WRONG_ACCOUNT: &str =
    "Linear returned a different account or workspace. Reconnect using the original identity.";
const TOKEN_FAILED: &str = "Linear authorization could not be exchanged. Try connecting again.";
const VERIFY_FAILED: &str = "Could not verify the authorized Linear account and workspace.";
const MCP_FAILED: &str = "The authorized Linear connection could not discover tools over HTTP.";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Provider {
    documentation_url: String,
    services: BTreeMap<String, Service>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Service {
    id: String,
    name: String,
    description: String,
    category: String,
    mcp_url: String,
}

pub(super) struct CatalogEntry {
    pub(super) id: Uuid,
    service: Service,
    documentation_url: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CatalogInfo {
    service_id: String,
    category: String,
    documentation_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    setup_reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    staging_validation: Option<bool>,
}

impl CatalogEntry {
    pub(super) fn name(&self) -> &str {
        &self.service.name
    }
    pub(super) fn default_entry(&self) -> Entry {
        let mut metadata = Metadata::new(Authentication::OAuth, false);
        if self.service.id != LINEAR {
            metadata.status = Status::Unavailable;
        }
        Entry {
            binding: Binding {
                connection: self.id,
                connection_revision: 0,
            },
            revision: 0,
            configuration: Configuration {
                name: self.service.name.clone(),
                description: self.service.description.clone(),
                endpoint: self.service.mcp_url.clone(),
                account: None,
                identity: None,
                official_app: None,
                authentication: Authentication::OAuth,
                read_permission: Default::default(),
                write_permission: Default::default(),
            },
            metadata,
            has_credential: false,
        }
    }

    pub(super) fn info(&self, linear: Option<&Linear>) -> CatalogInfo {
        CatalogInfo {
            service_id: self.service.id.clone(),
            category: self.service.category.clone(),
            documentation_url: self.documentation_url.clone(),
            setup_reason: if self.service.id != LINEAR {
                Some(NO_ROUTE)
            } else if linear.is_none() {
                Some(BROWSER_SETUP)
            } else {
                None
            },
            staging_validation: linear
                .filter(|linear| self.service.id == LINEAR && !linear.fixture())
                .map(|_| true),
        }
    }
}

/// Provider-issued account and workspace identifiers, independent of display labels.
#[derive(Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Identity {
    account_id: String,
    account_name: String,
    account_email: String,
    workspace_id: String,
    workspace_name: String,
}

impl Identity {
    pub(crate) fn same_as(&self, other: &Self) -> bool {
        self.account_id == other.account_id && self.workspace_id == other.workspace_id
    }

    pub(crate) fn label(&self) -> String {
        format!(
            "{} ({}) · {}",
            self.account_name, self.account_email, self.workspace_name
        )
    }

    pub(super) fn matches(&self, requested: &str) -> bool {
        self.selectors()
            .into_iter()
            .any(|value| value.eq_ignore_ascii_case(requested))
    }

    pub(super) fn selectors(&self) -> [&str; 5] {
        [
            &self.account_id,
            &self.account_name,
            &self.account_email,
            &self.workspace_id,
            &self.workspace_name,
        ]
    }
}

pub(super) struct Official {
    pub(super) catalog: Vec<CatalogEntry>,
    pub(super) linear: Option<Linear>,
    operations: Mutex<BTreeMap<Uuid, Weak<Mutex<()>>>>,
    flows: Mutex<BTreeMap<Uuid, Flow>>,
}

impl Official {
    pub(super) fn load(staging_broker: Option<String>) -> Result<Self> {
        let providers: BTreeMap<String, Provider> =
            serde_json::from_str(include_str!("../../../site/protocol/src/mcpCatalog.json"))?;
        let mut catalog = Vec::new();
        for (provider_id, provider) in providers {
            let documentation_url = provider.documentation_url;
            for service in provider.services.into_values() {
                let digest = digest(
                    &SHA256,
                    format!("metheus-mcp:{provider_id}:{}", service.id).as_bytes(),
                );
                let mut bytes = [0; 16];
                bytes.copy_from_slice(&digest.as_ref()[..16]);
                let id = uuid::Builder::from_custom_bytes(bytes).into_uuid();
                catalog.push(CatalogEntry {
                    id,
                    service,
                    documentation_url: documentation_url.clone(),
                });
            }
        }
        let fixture = if cfg!(debug_assertions) {
            match std::env::var("METHEUS_MCP_LINEAR_FIXTURE_ORIGIN") {
                Ok(origin) => Some(origin),
                Err(std::env::VarError::NotPresent) => None,
                Err(error) => return Err(error.into()),
            }
        } else {
            None
        };
        let linear = match (staging_broker, fixture) {
            (Some(_), Some(_)) => anyhow::bail!("linear_staging_conflicts_with_debug_fixture"),
            (Some(broker), None) => Some(Linear::new(broker)?),
            (None, Some(origin)) => Some(Linear::new(Linear::fixture_broker(&origin)?)?),
            (None, None) => None,
        };
        Ok(Self {
            catalog,
            linear,
            operations: Mutex::default(),
            flows: Mutex::default(),
        })
    }

    pub(super) fn app(&self, id: Uuid) -> Option<&CatalogEntry> {
        self.catalog.iter().find(|app| app.id == id)
    }

    pub(super) async fn lock_connection(&self, id: Uuid) -> OwnedMutexGuard<()> {
        let lock = {
            let mut operations = self.operations.lock().await;
            if let Some(lock) = operations.get(&id).and_then(Weak::upgrade) {
                lock
            } else {
                operations.retain(|_, lock| lock.strong_count() != 0);
                let lock = Arc::new(Mutex::new(()));
                operations.insert(id, Arc::downgrade(&lock));
                lock
            }
        };
        lock.lock_owned().await
    }

    fn linear_app(&self) -> Option<&CatalogEntry> {
        self.catalog.iter().find(|app| app.service.id == LINEAR)
    }
}

pub(super) struct Linear {
    broker: String,
    client: Client,
}

#[derive(Deserialize)]
pub(crate) struct Callback {
    state: String,
    code: Option<String>,
    #[serde(rename = "brokerState")]
    broker_state: Option<String>,
    error: Option<String>,
}

struct Flow {
    app: Uuid,
    started: Instant,
    pending: Option<Pending>,
    status: FlowStatus,
}

struct Pending {
    state: String,
    verifier: Secret,
    target: Option<Binding>,
}

#[derive(Debug, Serialize)]
pub(crate) struct Start {
    id: Uuid,
    url: String,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum FlowStatus {
    Pending,
    Connected,
    Failed { message: &'static str },
}

impl FlowStatus {
    pub(crate) fn response(self) -> (StatusCode, &'static str) {
        match self {
            Self::Connected => (StatusCode::OK, "Linear is connected. Return to Metheus."),
            Self::Failed { message } => (StatusCode::BAD_REQUEST, message),
            Self::Pending => (
                StatusCode::BAD_REQUEST,
                "The Linear authorization request is invalid or expired.",
            ),
        }
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct Grant {
    #[serde(with = "secret_string")]
    access_token: Zeroizing<String>,
    #[serde(with = "secret_string")]
    refresh_token: Zeroizing<String>,
    expires_at: i64,
    broker: String,
}

mod secret_string {
    use serde::{Deserialize, Deserializer, Serializer};
    use zeroize::Zeroizing;

    pub(super) fn serialize<S: Serializer>(value: &str, output: S) -> Result<S::Ok, S::Error> {
        output.serialize_str(value)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        input: D,
    ) -> Result<Zeroizing<String>, D::Error> {
        String::deserialize(input).map(Zeroizing::new)
    }
}

#[derive(Debug)]
pub(super) enum RefreshError {
    Invalid,
    Unavailable,
}

impl Grant {
    pub(super) fn open(sealed: &Secret) -> Result<Self> {
        Ok(serde_json::from_str(sealed.expose())?)
    }

    pub(super) fn seal(&self) -> Result<Secret> {
        Ok(Secret::from(serde_json::to_string(self)?))
    }

    pub(super) fn expired(&self) -> bool {
        self.expires_at <= Utc::now().timestamp() + 30
    }

    pub(super) fn access(&self) -> &str {
        &self.access_token
    }

    pub(super) fn into_access(self) -> Secret {
        Secret::from(self.access_token.as_str())
    }
}

impl Linear {
    fn new(broker: String) -> Result<Self> {
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .https_only(!broker.starts_with("http://"))
            .timeout(Duration::from_secs(15))
            .build()?;
        Ok(Self { broker, client })
    }

    fn fixture_broker(input: &str) -> Result<String> {
        const INVALID: &str = "linear_fixture_origin_must_be_http_loopback_origin";
        let broker = Url::parse(input).map_err(|_| anyhow::anyhow!(INVALID))?;
        anyhow::ensure!(
            broker.scheme() == "http"
                && broker.host_str() == Some("127.0.0.1")
                && !input.contains('@')
                && broker.path() == "/"
                && broker.query().is_none()
                && broker.fragment().is_none(),
            INVALID
        );
        Ok(broker.into())
    }

    fn fixture(&self) -> bool {
        self.broker.starts_with("http://")
    }

    fn endpoint(&self, published: &str) -> String {
        if self.fixture() {
            format!("{}mcp", self.broker)
        } else {
            published.to_owned()
        }
    }

    pub(super) fn matches_connection(&self, entry: &Entry, app: &CatalogEntry) -> bool {
        entry.has_credential
            && self.matches_endpoint(&entry.configuration.endpoint, app)
            && (self.fixture()
                || entry.metadata.oauth_broker.as_deref() == Some(self.broker.as_str()))
    }

    fn matches_endpoint(&self, endpoint: &str, app: &CatalogEntry) -> bool {
        app.service.id == LINEAR
            && if self.fixture() {
                endpoint.strip_prefix(&self.broker) == Some("mcp")
            } else {
                endpoint == app.service.mcp_url
            }
    }

    async fn start(
        &self,
        callback: &Url,
        state: &str,
        verifier: &Secret,
    ) -> Result<String, SettingsError> {
        let challenge =
            URL_SAFE_NO_PAD.encode(digest(&SHA256, verifier.expose().as_bytes()).as_ref());
        let response = self.client.post(format!("{}api/plugins/oauth/start", self.broker))
            .json(&json!({"providerId": LINEAR, "callbackUrl": callback.as_str(), "localState": state, "challenge": challenge}))
            .send().await.map_err(|_| SettingsError::Unavailable(BROWSER_START_FAILED))?;
        let value: Value = response
            .error_for_status()
            .map_err(|_| SettingsError::Unavailable(BROWSER_START_FAILED))?
            .json()
            .await
            .map_err(|_| SettingsError::Unavailable(BROWSER_START_FAILED))?;
        let url = value["url"]
            .as_str()
            .and_then(|value| Url::parse(value).ok())
            .ok_or(SettingsError::Unavailable(BROWSER_START_FAILED))?;
        let expected = if self.fixture() {
            callback
        } else {
            &Url::parse("https://linear.app/oauth/authorize")
                .expect("fixed Linear authorization URL")
        };
        if url.origin() != expected.origin()
            || url.path() != expected.path()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(SettingsError::Unavailable(BROWSER_START_FAILED));
        }
        Ok(url.into())
    }

    async fn token(&self, body: Value) -> Result<Grant, RefreshError> {
        #[derive(Deserialize)]
        struct Token {
            #[serde(deserialize_with = "secret_string::deserialize")]
            access_token: Zeroizing<String>,
            #[serde(deserialize_with = "secret_string::deserialize")]
            refresh_token: Zeroizing<String>,
            expires_in: i64,
            token_type: String,
        }
        let response = self
            .client
            .post(format!("{}api/plugins/oauth/token", self.broker))
            .json(&body)
            .send()
            .await
            .map_err(|_| RefreshError::Unavailable)?;
        if response.status() == StatusCode::UNAUTHORIZED {
            return Err(RefreshError::Invalid);
        }
        let token: Token = response
            .error_for_status()
            .map_err(|_| RefreshError::Unavailable)?
            .json()
            .await
            .map_err(|_| RefreshError::Unavailable)?;
        if !token.token_type.eq_ignore_ascii_case("bearer")
            || !valid_token(&token.access_token, 8192)
            || !valid_token(&token.refresh_token, 32768)
        {
            return Err(RefreshError::Unavailable);
        }
        let expires_at = TimeDelta::try_seconds(token.expires_in)
            .filter(|seconds| *seconds > TimeDelta::zero())
            .and_then(|seconds| Utc::now().checked_add_signed(seconds))
            .ok_or(RefreshError::Unavailable)?
            .timestamp();
        Ok(Grant {
            access_token: token.access_token,
            refresh_token: token.refresh_token,
            expires_at,
            broker: self.broker.clone(),
        })
    }

    pub(super) fn accepts(&self, grant: &Grant, endpoint: &str, service: &CatalogEntry) -> bool {
        grant.broker == self.broker && self.matches_endpoint(endpoint, service)
    }

    pub(super) async fn refresh(&self, grant: &Grant) -> Result<Grant, RefreshError> {
        self.token(json!({"grantType":"refresh_token", "providerId":LINEAR, "refreshToken":grant.refresh_token.as_str()})).await
    }

    pub(super) async fn verify_refresh(&self, grant: &Grant, identity: &Identity) -> bool {
        self.identity(grant)
            .await
            .is_ok_and(|returned| returned.same_as(identity))
    }

    async fn identity(&self, grant: &Grant) -> Result<Identity, &'static str> {
        #[derive(Deserialize)]
        struct IdentityResponse {
            viewer: Viewer,
            organization: Workspace,
        }
        #[derive(Deserialize)]
        struct Viewer {
            id: String,
            name: String,
            email: String,
        }
        #[derive(Deserialize)]
        struct Workspace {
            id: String,
            name: String,
        }
        let url = if self.fixture() {
            format!("{}graphql", self.broker)
        } else {
            "https://api.linear.app/graphql".to_owned()
        };
        let response = self
            .client
            .post(url)
            .bearer_auth(grant.access())
            .json(&json!({
                "query":"{ viewer { id name email } organization { id name } }"
            }))
            .send()
            .await
            .map_err(|_| VERIFY_FAILED)?;
        let mut body: Value = response
            .error_for_status()
            .map_err(|_| VERIFY_FAILED)?
            .json()
            .await
            .map_err(|_| VERIFY_FAILED)?;
        if body.get("errors").is_some() {
            return Err(VERIFY_FAILED);
        }
        let IdentityResponse {
            viewer,
            organization,
        } = serde_json::from_value(body["data"].take()).map_err(|_| VERIFY_FAILED)?;
        if [
            &viewer.id,
            &viewer.name,
            &viewer.email,
            &organization.id,
            &organization.name,
        ]
        .iter()
        .any(|value| {
            value.trim().is_empty()
                || value.len() > 320
                || value.chars().any(char::is_control)
                || value.contains(grant.access())
                || value.contains(grant.refresh_token.as_str())
        }) {
            return Err(VERIFY_FAILED);
        }
        Ok(Identity {
            account_id: viewer.id,
            account_name: viewer.name,
            account_email: viewer.email,
            workspace_id: organization.id,
            workspace_name: organization.name,
        })
    }
}

fn valid_token(key: &str, max: usize) -> bool {
    !key.is_empty() && key.len() <= max && key.bytes().all(|byte| byte.is_ascii_graphic())
}

fn nonce() -> Result<String, SettingsError> {
    let mut bytes = Zeroizing::new([0; 32]);
    SystemRandom::new()
        .fill(bytes.as_mut())
        .map_err(|_| SettingsError::Storage)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes.as_ref()))
}

impl Registry {
    pub(crate) async fn start_oauth(
        &self,
        id: Uuid,
        connection: Option<Uuid>,
        callback: &str,
    ) -> Result<Start, SettingsError> {
        let official = &self.0.official;
        official
            .linear_app()
            .filter(|app| app.id == id)
            .ok_or(SettingsError::Unavailable(NO_ROUTE))?;
        let linear = official
            .linear
            .as_ref()
            .ok_or(SettingsError::Unavailable(BROWSER_SETUP))?;
        let callback = Url::parse(callback)
            .ok()
            .filter(|url| {
                matches!(url.scheme(), "http" | "https")
                    && url.has_host()
                    && url.path() == CALLBACK
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
            })
            .ok_or(SettingsError::Invalid(
                "Enter the browser-accessible Agent Daemon URL.",
            ))?;
        let target = if let Some(connection) = connection {
            Some(self.official_connection(id, connection).await?.binding)
        } else {
            None
        };
        let state = nonce()?;
        let verifier = Secret::from(nonce()?);
        let url = linear.start(&callback, &state, &verifier).await?;
        let flow_id = Uuid::new_v4();
        let flow = Flow {
            app: id,
            started: Instant::now(),
            pending: Some(Pending {
                state,
                verifier,
                target,
            }),
            status: FlowStatus::Pending,
        };
        let mut flows = official.flows.lock().await;
        flows.retain(|_, flow| flow.started.elapsed() < FLOW_LIFETIME);
        if flows.len() >= 64 {
            return Err(SettingsError::Unavailable(
                "Too many recent authorization requests. Try again later.",
            ));
        }
        flows.insert(flow_id, flow);
        Ok(Start { id: flow_id, url })
    }

    pub(crate) async fn oauth_status(
        &self,
        app: Uuid,
        id: Uuid,
    ) -> Result<FlowStatus, SettingsError> {
        let mut flows = self.0.official.flows.lock().await;
        flows.retain(|_, flow| flow.started.elapsed() < FLOW_LIFETIME);
        flows
            .get(&id)
            .filter(|flow| flow.app == app)
            .map(|flow| flow.status)
            .ok_or(SettingsError::Invalid(
                "This authorization expired. Start again in Connect Apps.",
            ))
    }

    pub(crate) async fn oauth_callback(&self, callback: Callback) -> FlowStatus {
        let official = &self.0.official;
        let (id, app, pending) = {
            let mut flows = official.flows.lock().await;
            flows.retain(|_, flow| flow.started.elapsed() < FLOW_LIFETIME);
            let Some((&id, flow)) = flows.iter_mut().find(|(_, flow)| {
                flow.pending.as_ref().is_some_and(|pending| {
                    bool::from(pending.state.as_bytes().ct_eq(callback.state.as_bytes()))
                })
            }) else {
                return FlowStatus::Pending;
            };
            let pending = flow.pending.take().expect("matched pending authorization");
            (id, flow.app, pending)
        };
        let registry = self.clone();
        tokio::spawn(async move {
            let status = match registry.finish_oauth(app, pending, callback).await {
                Ok(()) => FlowStatus::Connected,
                Err(message) => FlowStatus::Failed { message },
            };
            if let Some(flow) = registry.0.official.flows.lock().await.get_mut(&id) {
                flow.status = status;
            }
            status
        })
        .await
        .unwrap_or(FlowStatus::Failed {
            message: "The Daemon could not finish Linear authorization.",
        })
    }

    async fn finish_oauth(
        &self,
        app: Uuid,
        pending: Pending,
        callback: Callback,
    ) -> Result<(), &'static str> {
        let current_unavailable = "The Daemon could not save the Linear connection.";
        let official = &self.0.official;
        let service = official.app(app).ok_or(current_unavailable)?;
        let linear = official.linear.as_ref().ok_or(BROWSER_SETUP)?;
        let (Some(code), Some(state)) = (callback.code, callback.broker_state) else {
            return Err(DENIED);
        };
        if callback.error.is_some() {
            return Err(DENIED);
        }
        let _operation = match pending.target {
            Some(target) => Some(official.lock_connection(target.connection).await),
            None => None,
        };
        let current = if let Some(target) = pending.target {
            Some(self.official_connection(app, target.connection).await
                .ok().filter(|entry| entry.binding == target)
                .ok_or("The Linear connection changed while authorizing. Open Connect Apps and try again.")?)
        } else {
            None
        };
        let grant = linear
            .token(json!({"grantType":"authorization_code", "code":code,
            "state":state, "verifier":pending.verifier.expose()}))
            .await
            .map_err(|_| TOKEN_FAILED)?;
        let identity = linear.identity(&grant).await?;
        if current
            .as_ref()
            .and_then(|entry| entry.configuration.identity.as_ref())
            .is_some_and(|saved| !identity.same_as(saved))
        {
            return Err(WRONG_ACCOUNT);
        }
        let endpoint = linear.endpoint(&service.service.mcp_url);
        let session = super::http::Session::inspect(&endpoint, grant.access())
            .await
            .map_err(|_| MCP_FAILED)?;
        let mut tools = session.tools().await.map_err(|_| MCP_FAILED)?;
        super::redact_tools(&mut tools, grant.access());
        let credential = grant.seal().map_err(|_| current_unavailable)?;
        let mut prepared = service.default_entry();
        prepared.binding = Binding {
            connection: pending
                .target
                .map_or_else(Uuid::new_v4, |target| target.connection),
            connection_revision: 1,
        };
        prepared.revision = 1;
        prepared.configuration.official_app = Some(app);
        prepared.configuration.endpoint = endpoint;
        prepared.configuration.account = Some(identity.label());
        prepared.configuration.identity = Some(identity);
        prepared.metadata = Metadata {
            status: Status::Connected,
            tools,
            retry_scope_start: None,
            oauth_broker: (!linear.fixture()).then(|| linear.broker.clone()),
            removed_identities: Vec::new(),
        };
        prepared.has_credential = true;
        if !self
            .0
            .store
            .save_official_mcp_connection(app, prepared, pending.target, credential)
            .await
            .map_err(|_| current_unavailable)?
        {
            return Err(if pending.target.is_some() {
                current_unavailable
            } else {
                "This Linear account and workspace are already connected. Use Reconnect to replace their authorization."
            });
        }
        if let Some(old) = pending.target {
            self.0
                .sessions
                .discard(old.connection, old.connection_revision);
        }
        Ok(())
    }
}
