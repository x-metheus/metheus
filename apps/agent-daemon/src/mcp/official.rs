//! The retained official catalog and Linear's publisher-mediated OAuth grant.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{TimeDelta, Utc};
use reqwest::{Client, StatusCode};
use ring::digest::{SHA256, digest};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq as _;
use tokio::sync::Mutex;
use zeroize::Zeroizing;

use super::{
    AppDetail, Authentication, Binding, Configuration, Entry, Metadata, Registry, Result, Secret,
    SettingsError, Status, Url, Uuid, Value, json,
};
use crate::store::mcp::OfficialChange;

const LINEAR: &str = "linear";
pub(crate) const CALLBACK: &str = "/api/plugins/oauth/callback";
const FLOW_LIFETIME: Duration = Duration::from_secs(15 * 60);
const BROWSER_SETUP: &str = "Configure a trusted Linear OAuth publisher on the Agent Daemon after validating an opted-in Linear workspace.";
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
}

impl CatalogEntry {
    pub(super) fn default_entry(&self) -> Entry {
        let mut metadata = Metadata::new(Authentication::OAuth, false);
        if self.service.id != LINEAR {
            metadata.status = Status::Unavailable;
        }
        Entry {
            binding: Binding {
                app: self.id,
                connection_revision: 0,
            },
            revision: 0,
            configuration: Configuration {
                name: self.service.name.clone(),
                description: self.service.description.clone(),
                endpoint: self.service.mcp_url.clone(),
                account: None,
                identity: None,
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
    fn same_as(&self, other: &Self) -> bool {
        self.account_id == other.account_id && self.workspace_id == other.workspace_id
    }

    pub(crate) fn label(&self) -> String {
        format!(
            "{} ({}) · {}",
            self.account_name, self.account_email, self.workspace_name
        )
    }

    pub(super) fn matches(&self, requested: &str) -> bool {
        [
            &self.account_id,
            &self.account_name,
            &self.account_email,
            &self.workspace_id,
            &self.workspace_name,
        ]
        .iter()
        .any(|value| value.eq_ignore_ascii_case(requested))
    }
}

pub(super) struct Official {
    pub(super) catalog: Vec<CatalogEntry>,
    pub(super) linear: Option<Linear>,
    pub(super) operation: Mutex<()>,
    flow: Mutex<Option<Flow>>,
}

impl Official {
    pub(super) fn load() -> Result<Self> {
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
        let linear = match std::env::var("METHEUS_MCP_LINEAR_BROKER_ORIGIN") {
            Ok(origin) => Some(Linear::new(&origin)?),
            Err(std::env::VarError::NotPresent) => None,
            Err(error) => return Err(error.into()),
        };
        Ok(Self {
            catalog,
            linear,
            operation: Mutex::default(),
            flow: Mutex::default(),
        })
    }

    pub(super) fn app(&self, id: Uuid) -> Option<&CatalogEntry> {
        self.catalog.iter().find(|app| app.id == id)
    }

    fn linear_app(&self) -> Option<&CatalogEntry> {
        self.catalog.iter().find(|app| app.service.id == LINEAR)
    }
}

pub(super) struct Linear {
    broker: Url,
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
    id: Uuid,
    app: Uuid,
    started: Instant,
    pending: Option<Pending>,
    status: FlowStatus,
}

struct Pending {
    state: String,
    verifier: Secret,
    binding: Binding,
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
    fn new(input: &str) -> Result<Self> {
        let origin =
            || anyhow::anyhow!("METHEUS_MCP_LINEAR_BROKER_ORIGIN must be a trusted HTTPS origin");
        let broker = Url::parse(input).map_err(|_| origin())?;
        anyhow::ensure!(
            broker.has_host()
                && broker.username().is_empty()
                && broker.password().is_none()
                && broker.path() == "/"
                && broker.query().is_none()
                && broker.fragment().is_none()
                && (broker.scheme() == "https" || Self::loopback_fixture(&broker)),
            origin()
        );
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .timeout(Duration::from_secs(15))
            .build()?;
        Ok(Self { broker, client })
    }

    fn loopback_fixture(origin: &Url) -> bool {
        cfg!(debug_assertions)
            && origin.scheme() == "http"
            && origin.host_str() == Some("127.0.0.1")
    }

    fn fixture(&self) -> bool {
        Self::loopback_fixture(&self.broker)
    }

    fn endpoint(&self, published: &str) -> String {
        if self.fixture() {
            format!("{}mcp", self.broker)
        } else {
            published.to_owned()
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
            .send().await.map_err(|_| SettingsError::Unavailable(BROWSER_SETUP))?;
        let value: Value = response
            .error_for_status()
            .map_err(|_| SettingsError::Unavailable(BROWSER_SETUP))?
            .json()
            .await
            .map_err(|_| SettingsError::Unavailable(BROWSER_SETUP))?;
        let url = value["url"]
            .as_str()
            .and_then(|value| Url::parse(value).ok())
            .ok_or(SettingsError::Unavailable(BROWSER_SETUP))?;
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
            return Err(SettingsError::Unavailable(BROWSER_SETUP));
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
            broker: self.broker.to_string(),
        })
    }

    pub(super) fn accepts(&self, grant: &Grant, endpoint: &str, service: &CatalogEntry) -> bool {
        grant.broker == self.broker.as_str() && endpoint == self.endpoint(&service.service.mcp_url)
    }

    pub(super) async fn refresh(&self, grant: &Grant) -> Result<Grant, RefreshError> {
        self.token(json!({"grantType":"refresh_token", "providerId":LINEAR, "refreshToken":grant.refresh_token.as_str()})).await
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
        callback: &str,
    ) -> Result<Start, SettingsError> {
        let official = &self.0.official;
        let service = official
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
        let _operation = official.operation.lock().await;
        let binding = self
            .0
            .store
            .mcp_entry(id)
            .await?
            .map_or_else(|| service.default_entry().binding, |entry| entry.binding);
        let state = nonce()?;
        let verifier = Secret::from(nonce()?);
        let url = linear.start(&callback, &state, &verifier).await?;
        let flow = Flow {
            id: Uuid::new_v4(),
            app: id,
            started: Instant::now(),
            pending: Some(Pending {
                state,
                verifier,
                binding,
            }),
            status: FlowStatus::Pending,
        };
        let result = Start { id: flow.id, url };
        *official.flow.lock().await = Some(flow);
        Ok(result)
    }

    pub(crate) async fn oauth_status(
        &self,
        app: Uuid,
        id: Uuid,
    ) -> Result<FlowStatus, SettingsError> {
        let mut flow = self.0.official.flow.lock().await;
        if flow
            .as_ref()
            .is_some_and(|flow| flow.started.elapsed() >= FLOW_LIFETIME)
        {
            *flow = None;
        }
        flow.as_ref()
            .filter(|flow| flow.app == app && flow.id == id)
            .map(|flow| flow.status)
            .ok_or(SettingsError::Invalid(
                "This authorization expired or was replaced. Start again in Connect Apps.",
            ))
    }

    pub(crate) async fn oauth_callback(&self, callback: Callback) -> FlowStatus {
        let official = &self.0.official;
        let (id, pending) = {
            let mut flow = official.flow.lock().await;
            if flow
                .as_ref()
                .is_some_and(|flow| flow.started.elapsed() >= FLOW_LIFETIME)
            {
                *flow = None;
            }
            let Some(flow) = flow.as_mut() else {
                return FlowStatus::Pending;
            };
            if !flow.pending.as_ref().is_some_and(|pending| {
                bool::from(pending.state.as_bytes().ct_eq(callback.state.as_bytes()))
            }) {
                return FlowStatus::Pending;
            }
            let Some(pending) = flow.pending.take() else {
                return FlowStatus::Pending;
            };
            (flow.id, pending)
        };
        let registry = self.clone();
        tokio::spawn(async move {
            let official = &registry.0.official;
            let _operation = official.operation.lock().await;
            if !official
                .flow
                .lock()
                .await
                .as_ref()
                .is_some_and(|flow| flow.id == id)
            {
                return FlowStatus::Pending;
            }
            let status = match registry.finish_oauth(pending, callback).await {
                Ok(()) => FlowStatus::Connected,
                Err(message) => FlowStatus::Failed { message },
            };
            if let Some(flow) = official
                .flow
                .lock()
                .await
                .as_mut()
                .filter(|flow| flow.id == id)
            {
                flow.status = status;
            }
            status
        })
        .await
        .unwrap_or(FlowStatus::Failed {
            message: "The Daemon could not finish Linear authorization.",
        })
    }

    async fn finish_oauth(&self, pending: Pending, callback: Callback) -> Result<(), &'static str> {
        let current_unavailable = "The Daemon could not save the Linear connection.";
        let official = &self.0.official;
        let service = official
            .app(pending.binding.app)
            .ok_or(current_unavailable)?;
        let linear = official.linear.as_ref().ok_or(BROWSER_SETUP)?;
        let (Some(code), Some(state)) = (callback.code, callback.broker_state) else {
            return Err(DENIED);
        };
        if callback.error.is_some() {
            return Err(DENIED);
        }
        let current = self
            .0
            .store
            .mcp_entry(service.id)
            .await
            .map_err(|_| current_unavailable)?
            .unwrap_or_else(|| service.default_entry());
        if current.binding != pending.binding {
            return Err(
                "The Linear connection changed while authorizing. Open Connect Apps and try again.",
            );
        }
        let grant = linear
            .token(json!({"grantType":"authorization_code", "code":code,
            "state":state, "verifier":pending.verifier.expose()}))
            .await
            .map_err(|_| TOKEN_FAILED)?;
        let identity = linear.identity(&grant).await?;
        if current
            .configuration
            .identity
            .as_ref()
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
        self.update_official(
            service,
            OfficialChange::Connect {
                endpoint,
                identity,
                credential,
                tools,
            },
        )
        .await
        .map_err(|_| current_unavailable)?;
        Ok(())
    }

    pub(super) async fn update_official(
        &self,
        service: &CatalogEntry,
        change: OfficialChange,
    ) -> Result<AppDetail, SettingsError> {
        let (entry, old) = self
            .0
            .store
            .change_official_mcp(service.default_entry(), change)
            .await?;
        if let Some(old) = old {
            self.0.sessions.discard(old.app, old.connection_revision);
        }
        Ok(self.summary(entry))
    }

    pub(super) async fn disconnect_official(
        &self,
        service: &CatalogEntry,
    ) -> Result<(), SettingsError> {
        let official = &self.0.official;
        let _operation = official.operation.lock().await;
        let mut flow = official.flow.lock().await;
        if flow.as_ref().is_some_and(|flow| flow.app == service.id) {
            *flow = None;
        }
        drop(flow);
        self.update_official(service, OfficialChange::Disconnect)
            .await?;
        Ok(())
    }
}
