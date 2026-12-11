//! Operator configuration for the shared OAuth flow.

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use url::Url;

use crate::config::{McpOAuthApp, McpOAuthConfig, McpOAuthRegistration};
use crate::mcp::catalog::{AuthorizationUnavailable, CatalogEntry};

pub(in crate::mcp) const FIXTURE: &str = "controlled-fixture";
pub(super) const CALLBACK_PATH: &str = "/mcp/oauth/callback";

pub(in crate::mcp) struct OAuthSettings {
    config: McpOAuthConfig,
    local: Url,
    https: Option<Url>,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename = "McpAuthorizationMode", rename_all = "snake_case")]
pub(crate) enum AuthorizationMode {
    Direct,
    Loopback,
}

impl OAuthSettings {
    pub(in crate::mcp) fn new(config: McpOAuthConfig, port: u16) -> Result<Self> {
        let local = Url::parse(&format!("http://127.0.0.1:{port}{CALLBACK_PATH}"))?;
        let https = config
            .https_callback_url
            .as_deref()
            .map(|input| {
                let url = Url::parse(input).context("invalid MCP HTTPS callback URL")?;
                ensure!(
                    url.scheme() == "https" && valid_redirect(&url),
                    "MCP HTTPS callback must be an HTTPS URL without credentials, query, or fragment"
                );
                Ok(url)
            })
            .transpose()?;
        for (id, app) in &config.apps {
            ensure!(
                (id == FIXTURE) == (app.registration == McpOAuthRegistration::ControlledFixture),
                "controlled MCP OAuth configuration must use the dedicated fixture entry"
            );
            ensure!(
                id == FIXTURE || app.fixture_endpoint.is_none(),
                "official MCP endpoints cannot be overridden"
            );
            ensure!(
                id != FIXTURE || app.client_secret_env.is_none(),
                "the controlled MCP fixture uses a public client"
            );
        }
        Ok(Self {
            config,
            local,
            https,
        })
    }

    pub(in crate::mcp) fn app(&self, catalog: &CatalogEntry) -> Option<&McpOAuthApp> {
        self.authorization_app(catalog).ok()
    }

    pub(in crate::mcp) fn authorization_app(
        &self,
        catalog: &CatalogEntry,
    ) -> Result<&McpOAuthApp, AuthorizationUnavailable> {
        let id = catalog.service_id();
        if id != FIXTURE && catalog.oauth_issuer().is_none() {
            return Err(AuthorizationUnavailable::Unsupported);
        }
        self.config
            .apps
            .get(id)
            .ok_or(AuthorizationUnavailable::Unconfigured)
    }

    pub(in crate::mcp) fn fixture_endpoint(&self) -> Result<Option<Url>> {
        let Some(app) = self.config.apps.get(FIXTURE) else {
            return Ok(None);
        };
        let endpoint = app
            .fixture_endpoint
            .as_deref()
            .context("missing controlled MCP endpoint")?;
        let url = Url::parse(endpoint).context("invalid controlled MCP endpoint")?;
        ensure!(
            loopback_http(&url) && valid_redirect(&url),
            "controlled MCP endpoint must use an IPv4 loopback URL"
        );
        Ok(Some(url))
    }

    pub(in crate::mcp) fn mode(&self) -> AuthorizationMode {
        if self.https.is_some() {
            AuthorizationMode::Direct
        } else {
            AuthorizationMode::Loopback
        }
    }

    pub(super) fn redirect(&self, relay: Option<&str>) -> Option<Url> {
        match relay {
            None => Some(self.https.as_ref().unwrap_or(&self.local).clone()),
            Some(relay) => {
                let url = Url::parse(relay).ok()?;
                (self.https.is_none()
                    && loopback_http(&url)
                    && valid_redirect(&url)
                    && url.path() == CALLBACK_PATH)
                    .then_some(url)
            }
        }
    }
}

fn valid_redirect(url: &Url) -> bool {
    url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

fn loopback_http(url: &Url) -> bool {
    url.scheme() == "http"
        && url.host_str() == Some("127.0.0.1")
        && url.port().is_some_and(|port| port > 0)
}
