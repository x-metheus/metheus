//! Daemon-owned MCP OAuth authorization code flow.
//!
//! Call [`start`], retain the [`Flow`] server-side indexed by its state, and give
//! the initiating device its authorization URL. On callback, validate against
//! the current target under the attempt lock, then remove the flow and call
//! [`Flow::complete`]. Verify account identity before saving the returned grant
//! using a revision-checked update. Persist grants in SQLite protected by OS permissions.

mod attempts;
mod identity;
mod network;
mod refresh;
mod runtime;
mod settings;

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use oauth2::{TokenResponse, basic::BasicTokenType};
use reqwest::Url;
use rmcp::transport::auth::{
    AuthError, AuthorizationManager, AuthorizationMetadata, CredentialStore,
    InMemoryCredentialStore, OAuthClientConfig, OAuthTokenResponse, StoredCredentials,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use subtle::ConstantTimeEq;
use tokio::time::{Instant, timeout};
use tracing::instrument::WithSubscriber;
use url::Host;
use uuid::Uuid;

pub(super) use attempts::AuthorizationAttempts;
pub(crate) use attempts::{AuthorizationStart, AuthorizationStatus};
use network::Http;

use crate::mcp::client::Error as ClientError;
pub(crate) use network::Network;
pub(super) use refresh::Refreshes;
pub(super) use settings::{AuthorizationMode, FIXTURE, OAuthSettings};

const ATTEMPT_TTL: Duration = Duration::from_secs(10 * 60);
const SETUP_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Error {
    InvalidSetup,
    DiscoveryFailed,
    RegistrationFailed,
    InvalidCallback,
    Expired,
    Denied,
    ProviderRejected,
    ExchangeFailed,
    ReauthorizationRequired,
    RefreshFailed,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidSetup => "MCP OAuth setup is incomplete or invalid",
            Self::DiscoveryFailed => "MCP OAuth discovery failed",
            Self::RegistrationFailed => "MCP OAuth client registration failed",
            Self::InvalidCallback => "MCP OAuth callback is invalid for this attempt",
            Self::Expired => "MCP OAuth attempt expired",
            Self::Denied => "MCP OAuth authorization was declined",
            Self::ProviderRejected => "MCP OAuth provider rejected the authorization request",
            Self::ExchangeFailed => "MCP OAuth token exchange failed",
            Self::ReauthorizationRequired => "MCP OAuth reauthorization is required",
            Self::RefreshFailed => "MCP OAuth token refresh failed",
        })
    }
}

impl std::error::Error for Error {}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Target {
    pub(crate) app: Uuid,
    pub(crate) connection: Uuid,
    pub(crate) revision: i64,
    pub(crate) endpoint: Url,
}

impl fmt::Debug for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Target")
            .field("app", &self.app)
            .field("connection", &self.connection)
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallbackMode {
    Direct,
    Relay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Initiator {
    pub(crate) device: Uuid,
    pub(crate) mode: CallbackMode,
}

/// Relayed callbacks must supply the authenticated device's identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallbackSource {
    Direct,
    Relay(Uuid),
}

#[derive(Clone)]
pub(crate) enum Registration {
    Preregistered {
        client_id: String,
        client_secret: Option<String>,
    },
    ClientMetadata(Url),
    Dynamic,
}

impl fmt::Debug for Registration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Preregistered { .. } => f.debug_struct("Preregistered").finish_non_exhaustive(),
            Self::ClientMetadata(_) => f.debug_tuple("ClientMetadata").finish_non_exhaustive(),
            Self::Dynamic => f.write_str("Dynamic"),
        }
    }
}

pub(crate) struct Start {
    pub(crate) target: Target,
    pub(crate) initiator: Initiator,
    pub(crate) redirect_uri: Url,
    pub(crate) registration: Registration,
    /// Required when using a configured client secret.
    pub(crate) expected_issuer: Option<Url>,
    pub(crate) scopes: Vec<String>,
    /// A `WWW-Authenticate` challenge from the configured resource, if available.
    pub(crate) challenge: Option<String>,
    pub(crate) network: Network,
}

impl fmt::Debug for Start {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Start")
            .field("target", &self.target)
            .field("initiator", &self.initiator)
            .field("registration", &self.registration)
            .finish_non_exhaustive()
    }
}

pub(crate) struct Flow {
    target: Target,
    initiator: Initiator,
    deadline: Instant,
    authorization_url: Url,
    state: String,
    require_issuer: bool,
    provider: Provider,
    manager: AuthorizationManager,
    credentials: InMemoryCredentialStore,
}

impl fmt::Debug for Flow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Flow")
            .field("target", &self.target)
            .field("initiator", &self.initiator)
            .field("deadline", &self.deadline)
            .finish_non_exhaustive()
    }
}

pub(crate) struct Callback {
    url: Url,
    state: String,
    issuer: Option<String>,
    outcome: Outcome,
}

enum Outcome {
    Code(String),
    Denied,
    Rejected,
}

impl fmt::Debug for Callback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Callback").finish_non_exhaustive()
    }
}

impl Callback {
    /// Parse the full callback URL. For direct callbacks, build it from the
    /// trusted listener address and received path and query.
    pub(crate) fn parse(url: &Url) -> Result<Self, Error> {
        if !valid_redirect(url) {
            return Err(Error::InvalidCallback);
        }
        let mut state = None;
        let mut issuer = None;
        let mut code = None;
        let mut error = None;
        for (key, value) in url.query_pairs() {
            let field = match key.as_ref() {
                "state" => &mut state,
                "iss" => &mut issuer,
                "code" => &mut code,
                "error" => &mut error,
                _ => continue,
            };
            if value.is_empty() || field.replace(value.into_owned()).is_some() {
                return Err(Error::InvalidCallback);
            }
        }
        let outcome = match (code, error.as_deref()) {
            (Some(code), None) => Outcome::Code(code),
            (None, Some("access_denied")) => Outcome::Denied,
            (None, Some(_)) => Outcome::Rejected,
            _ => return Err(Error::InvalidCallback),
        };
        Ok(Self {
            url: url.clone(),
            state: state.ok_or(Error::InvalidCallback)?,
            issuer,
            outcome,
        })
    }

    pub(crate) fn state(&self) -> &str {
        &self.state
    }
}

impl Flow {
    pub(crate) fn authorization_url(&self) -> &Url {
        &self.authorization_url
    }

    pub(crate) fn redirect_uri(&self) -> &Url {
        &self.provider.redirect_uri
    }

    pub(crate) fn state(&self) -> &str {
        &self.state
    }

    pub(crate) fn expires_at(&self) -> Instant {
        self.deadline
    }

    /// Check all callback bindings before removing this attempt from storage.
    pub(crate) fn validate(
        &self,
        target: &Target,
        source: CallbackSource,
        callback: &Callback,
    ) -> Result<(), Error> {
        if Instant::now() >= self.expires_at() {
            return Err(Error::Expired);
        }
        let expected_source = match self.initiator.mode {
            CallbackMode::Direct => CallbackSource::Direct,
            CallbackMode::Relay => CallbackSource::Relay(self.initiator.device),
        };
        let issuer_matches = match &callback.issuer {
            Some(issuer) => Some(issuer) == self.provider.metadata.issuer.as_ref(),
            None => !self.require_issuer,
        };
        if &self.target != target
            || source != expected_source
            || !redirect_matches(self.redirect_uri(), &callback.url)
            || !bool::from(self.state.as_bytes().ct_eq(callback.state().as_bytes()))
            || !issuer_matches
        {
            return Err(Error::InvalidCallback);
        }
        Ok(())
    }

    /// Consume the attempt before exchanging its code. The caller must use
    /// the same target and source it checked under the attempt lock.
    pub(crate) async fn complete(
        self,
        target: &Target,
        source: CallbackSource,
        callback: Callback,
    ) -> Result<Grant, Error> {
        self.validate(target, source, &callback)?;
        let code = match callback.outcome {
            Outcome::Code(code) => code,
            Outcome::Denied => return Err(Error::Denied),
            Outcome::Rejected => return Err(Error::ProviderRejected),
        };
        // rmcp 3.12 logs authorization codes and token responses at debug level.
        async move {
            self.manager
                .exchange_code_for_token_with_issuer(
                    &code,
                    &callback.state,
                    callback.issuer.as_deref(),
                )
                .await
                .map_err(|_| Error::ExchangeFailed)?;
            Grant::from_store(self.provider, &self.credentials, Error::ExchangeFailed).await
        }
        .with_subscriber(tracing::subscriber::NoSubscriber::default())
        .await
    }
}

/// Resolve metadata and register or configure a client before issuing a PKCE challenge.
pub(crate) async fn start(request: Start) -> Result<Flow, Error> {
    timeout(
        SETUP_TIMEOUT,
        start_inner(request).with_subscriber(tracing::subscriber::NoSubscriber::default()),
    )
    .await
    .map_err(|_| Error::DiscoveryFailed)?
}

async fn start_inner(request: Start) -> Result<Flow, Error> {
    if !valid_redirect(&request.redirect_uri)
        || request
            .redirect_uri
            .query_pairs()
            .any(|(key, _)| response_field(&key))
        || (request.initiator.mode == CallbackMode::Relay && !loopback(&request.redirect_uri))
        || request.scopes.iter().any(|scope| {
            scope.is_empty()
                || !scope
                    .bytes()
                    .all(|b| matches!(b, 0x21 | 0x23..=0x5b | 0x5d..=0x7e))
        })
    {
        return Err(Error::InvalidSetup);
    }
    request.network.validate_url(&request.target.endpoint)?;
    if let Registration::Preregistered {
        client_id,
        client_secret,
    } = &request.registration
        && (client_id.is_empty()
            || client_secret
                .as_ref()
                .is_some_and(|secret| secret.is_empty() || request.expected_issuer.is_none()))
    {
        return Err(Error::InvalidSetup);
    }
    if let Some(expected) = &request.expected_issuer {
        request.network.validate_url(expected)?;
        if expected.query().is_some() {
            return Err(Error::InvalidSetup);
        }
    }

    let mut manager = AuthorizationManager::new_with_oauth_http_client(
        request.target.endpoint.clone(),
        Arc::new(Http::new(request.network.clone(), None)),
    )
    .await
    .map_err(|_| Error::DiscoveryFailed)?;
    let challenge = match request.challenge {
        Some(challenge) => Some(challenge),
        None => request.network.challenge(&request.target.endpoint).await,
    };
    let resolution = manager
        .resolve_metadata_from_challenge(challenge.as_deref())
        .await
        .map_err(|_| Error::DiscoveryFailed)?;
    if !resolution.source.is_discovered() {
        return Err(Error::DiscoveryFailed);
    }
    let metadata = resolution.metadata;
    let issuer = validate_metadata(&request.network, &metadata)?;
    if request
        .expected_issuer
        .as_ref()
        .is_some_and(|expected| expected != &issuer)
    {
        return Err(Error::DiscoveryFailed);
    }
    let require_issuer = metadata
        .additional_fields
        .get("authorization_response_iss_parameter_supported")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let supports_cimd = metadata
        .additional_fields
        .get("client_id_metadata_document_supported")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    manager.set_metadata(metadata.clone());
    let scopes = if request.scopes.is_empty() {
        manager.select_initial_scopes(&[]).await
    } else {
        request.scopes
    };
    let scopes: Vec<_> = scopes.iter().map(String::as_str).collect();
    let redirect_uri = request.redirect_uri.as_str();
    let config = match request.registration {
        Registration::Preregistered {
            client_id,
            client_secret,
        } => {
            let mut config = OAuthClientConfig::new(client_id, redirect_uri);
            config.client_secret = client_secret;
            config
        }
        Registration::ClientMetadata(url) => {
            if !supports_cimd
                || url.scheme() != "https"
                || url.path() == "/"
                || url.query().is_some()
            {
                return Err(Error::InvalidSetup);
            }
            request.network.validate_url(&url)?;
            OAuthClientConfig::new(url.as_str(), redirect_uri)
        }
        Registration::Dynamic => {
            if metadata.registration_endpoint.is_none() {
                return Err(Error::InvalidSetup);
            }
            manager
                .register_client("Metheus", redirect_uri, &scopes)
                .await
                .map_err(|_| Error::RegistrationFailed)?
        }
    };
    if config.client_id.is_empty() {
        return Err(Error::RegistrationFailed);
    }
    let client_id = config.client_id.clone();
    let client_secret = config.client_secret.clone();
    manager
        .configure_client(config)
        .map_err(|_| Error::InvalidSetup)?;
    let credentials = InMemoryCredentialStore::new();
    manager.set_credential_store(credentials.clone());

    let authorization_url = manager
        .get_authorization_url(&scopes)
        .await
        .map_err(|_| Error::InvalidSetup)?;
    let authorization_url = Url::parse(&authorization_url).map_err(|_| Error::InvalidSetup)?;
    let state = query_parameter(&authorization_url, "state")?;
    let resource_indicator = query_parameter(&authorization_url, "resource")?;
    let resource = Url::parse(&resource_indicator).map_err(|_| Error::DiscoveryFailed)?;
    request
        .network
        .validate_url(&resource)
        .map_err(|_| Error::DiscoveryFailed)?;
    // rmcp validates the resource path against the endpoint during discovery.
    if resource.origin() != request.target.endpoint.origin() {
        return Err(Error::DiscoveryFailed);
    }
    Ok(Flow {
        target: request.target,
        initiator: request.initiator,
        deadline: Instant::now() + ATTEMPT_TTL,
        authorization_url,
        state,
        require_issuer,
        provider: Provider {
            metadata,
            issuer,
            resource,
            resource_indicator,
            redirect_uri: request.redirect_uri,
            client_id,
            client_secret,
        },
        manager,
        credentials,
    })
}

fn validate_metadata(network: &Network, metadata: &AuthorizationMetadata) -> Result<Url, Error> {
    let endpoint = |value: &str| {
        let url = Url::parse(value).map_err(|_| Error::DiscoveryFailed)?;
        network
            .validate_url(&url)
            .map_err(|_| Error::DiscoveryFailed)?;
        Ok(url)
    };
    let issuer = endpoint(metadata.issuer.as_deref().ok_or(Error::DiscoveryFailed)?)?;
    if issuer.query().is_some() {
        return Err(Error::DiscoveryFailed);
    }
    let authorization = endpoint(&metadata.authorization_endpoint)?;
    if authorization.query_pairs().any(|(key, _)| {
        response_field(&key)
            || matches!(
                key.as_ref(),
                "client_id"
                    | "redirect_uri"
                    | "response_type"
                    | "resource"
                    | "scope"
                    | "code_challenge"
                    | "code_challenge_method"
            )
    }) {
        return Err(Error::DiscoveryFailed);
    }
    endpoint(&metadata.token_endpoint)?;
    if let Some(registration) = &metadata.registration_endpoint {
        endpoint(registration)?;
    }
    Ok(issuer)
}

fn response_field(key: &str) -> bool {
    matches!(
        key,
        "code" | "state" | "iss" | "error" | "error_description" | "error_uri"
    )
}

fn valid_redirect(url: &Url) -> bool {
    network::web_url(url) && (url.scheme() == "https" || loopback(url))
}

fn loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    }
}

fn redirect_matches(expected: &Url, actual: &Url) -> bool {
    if expected.origin() != actual.origin() || expected.path() != actual.path() {
        return false;
    }
    match expected.query() {
        None => true,
        Some(query) => actual
            .query()
            .and_then(|actual| actual.strip_prefix(query))
            .is_some_and(|rest| rest.starts_with('&')),
    }
}

fn query_parameter(url: &Url, name: &str) -> Result<String, Error> {
    let mut values = url
        .query_pairs()
        .filter_map(|(key, value)| (key == name).then_some(value));
    let value = values
        .next()
        .filter(|value| !value.is_empty())
        .ok_or(Error::InvalidSetup)?;
    if values.next().is_some() {
        return Err(Error::InvalidSetup);
    }
    Ok(value.into_owned())
}

#[derive(Clone, Serialize, Deserialize)]
struct Provider {
    metadata: AuthorizationMetadata,
    issuer: Url,
    resource: Url,
    resource_indicator: String,
    redirect_uri: Url,
    client_id: String,
    client_secret: Option<String>,
}

/// Provider credentials and token facts. Persist the serialized value only in
/// the daemon's SQLite credential store.
#[derive(Serialize, Deserialize)]
pub(crate) struct Grant {
    provider: Provider,
    token: OAuthTokenResponse,
    granted_scopes: Vec<String>,
    token_received_at: Option<u64>,
}

impl fmt::Debug for Grant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Grant").finish_non_exhaustive()
    }
}

impl Grant {
    async fn from_store(
        provider: Provider,
        store: &InMemoryCredentialStore,
        error: Error,
    ) -> Result<Self, Error> {
        let credentials = store.load().await.map_err(|_| error)?.ok_or(error)?;
        let token = credentials.token_response.ok_or(error)?;
        if token.token_type() != &BasicTokenType::Bearer
            || token.access_token().secret().is_empty()
            || !token
                .access_token()
                .secret()
                .bytes()
                .all(|byte| byte.is_ascii_graphic())
        {
            return Err(error);
        }
        Ok(Self {
            provider,
            token,
            granted_scopes: credentials.granted_scopes,
            token_received_at: credentials.token_received_at,
        })
    }

    pub(crate) fn access_token(&self) -> &str {
        self.token.access_token().secret()
    }

    pub(crate) fn issuer(&self) -> &Url {
        &self.provider.issuer
    }

    pub(crate) fn resource(&self) -> &Url {
        &self.provider.resource
    }

    /// Expiry in Unix seconds, when the provider supplied `expires_in`.
    pub(crate) fn expires_at(&self) -> Option<u64> {
        Some(
            self.token_received_at?
                .saturating_add(self.token.expires_in()?.as_secs()),
        )
    }

    /// Whether the access token has passed its provider-supplied expiry.
    pub(crate) fn is_expired(&self) -> Result<bool, ClientError> {
        let now = SystemTime::UNIX_EPOCH
            .elapsed()
            .map_err(|_| ClientError::Unavailable)?
            .as_secs();
        Ok(self.expires_at().is_some_and(|expiry| expiry <= now))
    }

    /// A field from the bound issuer's token response. JWTs and other attestations
    /// still require verification before their claims can serve as identity.
    pub(crate) fn token_field(&self, name: &str) -> Option<&Value> {
        self.token.extra_fields().0.get(name)
    }
}

/// Refresh a grant under the caller's per-connection lock. Persist the new
/// grant atomically before releasing the lock or using its access token.
pub(crate) async fn refresh(grant: &Grant, network: &Network) -> Result<Grant, Error> {
    refresh_inner(grant, network)
        .with_subscriber(tracing::subscriber::NoSubscriber::default())
        .await
}

async fn refresh_inner(grant: &Grant, network: &Network) -> Result<Grant, Error> {
    let provider = &grant.provider;
    let issuer =
        validate_metadata(network, &provider.metadata).map_err(|_| Error::RefreshFailed)?;
    if &issuer != grant.issuer()
        || Url::parse(&provider.resource_indicator).as_ref() != Ok(grant.resource())
    {
        return Err(Error::RefreshFailed);
    }
    network
        .validate_url(grant.resource())
        .map_err(|_| Error::RefreshFailed)?;
    let indicator = (provider.resource_indicator != grant.resource().as_str())
        .then(|| provider.resource_indicator.clone());
    let mut manager = AuthorizationManager::new_with_oauth_http_client(
        grant.resource().clone(),
        Arc::new(Http::new(network.clone(), indicator)),
    )
    .await
    .map_err(|_| Error::RefreshFailed)?;
    manager.set_metadata(provider.metadata.clone());
    let mut config = OAuthClientConfig::new(&provider.client_id, provider.redirect_uri.as_str());
    config.client_secret = provider.client_secret.clone();
    manager
        .configure_client(config)
        .map_err(|_| Error::RefreshFailed)?;
    let credentials = InMemoryCredentialStore::new();
    credentials
        .save(
            StoredCredentials::new(
                provider.client_id.clone(),
                Some(grant.token.clone()),
                grant.granted_scopes.clone(),
                grant.token_received_at,
            )
            .with_issuer(provider.metadata.issuer.clone()),
        )
        .await
        .map_err(|_| Error::RefreshFailed)?;
    manager.set_credential_store(credentials.clone());
    manager.refresh_token().await.map_err(|error| match error {
        AuthError::AuthorizationRequired | AuthError::TokenRefreshRejected(_) => {
            Error::ReauthorizationRequired
        }
        _ => Error::RefreshFailed,
    })?;
    Grant::from_store(provider.clone(), &credentials, Error::RefreshFailed).await
}
