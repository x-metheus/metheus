use std::collections::BTreeMap;
use std::path::PathBuf;

use metheus_daemon_instance::DEFAULT_LISTEN_PORT;
use serde::{Deserialize, Serialize};

pub(super) const WORKSPACE: &str = "workspace";
pub const DESKTOP_INGRESS_ENV: &str = "METHEUS_DESKTOP_HTTPS_INGRESS_TOKEN";

/// Operator settings loaded once per daemon start.
#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub listen_port: u16,
    pub(crate) workspace: PathBuf,
    pub host_tools_enabled: bool,
    /// Whether a standalone Agent Daemon can prepare and install its own updates.
    pub self_update: bool,
    /// Whether Bots can dispatch authenticated HTTP requests using bound Vault Credentials.
    pub http_request_enabled: bool,
    /// Operator-provisioned key file for the Credential Vault, outside Daemon Home.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vault_key_file: Option<PathBuf>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mcp_read_tools: Vec<McpReadTool>,
    /// Operator-supplied settings for MCP OAuth validation.
    #[serde(skip_serializing_if = "McpOAuthConfig::is_empty")]
    pub mcp_oauth: McpOAuthConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen_port: DEFAULT_LISTEN_PORT,
            workspace: WORKSPACE.into(),
            host_tools_enabled: false,
            self_update: true,
            http_request_enabled: true,
            vault_key_file: None,
            mcp_read_tools: Vec::new(),
            mcp_oauth: McpOAuthConfig::default(),
        }
    }
}

/// Instance-wide settings for validating MCP OAuth with explicitly configured services.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct McpOAuthConfig {
    /// Full public HTTPS redirect URI for a remote browser. The local redirect uses the bound listener port.
    pub(crate) https_callback_url: Option<String>,
    /// App settings keyed by the catalog's service ID. An empty map enables no validation paths.
    pub(crate) apps: BTreeMap<String, McpOAuthApp>,
}

impl McpOAuthConfig {
    fn is_empty(&self) -> bool {
        self.https_callback_url.is_none() && self.apps.is_empty()
    }
}

/// OAuth client registration and requested scopes for one MCP service.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct McpOAuthApp {
    /// How the Agent Daemon obtains or selects the OAuth client registration.
    pub(crate) registration: McpOAuthRegistration,
    /// Client ID supplied by the provider or assigned by a controlled fixture.
    pub(crate) client_id: Option<String>,
    /// Name of the environment variable holding a confidential client's secret.
    pub(crate) client_secret_env: Option<String>,
    /// Public HTTPS Client ID Metadata Document URL, used as the client ID for CIMD.
    pub(crate) cimd_url: Option<String>,
    /// Loopback MCP endpoint for the developer-only `controlled-fixture` service.
    pub(crate) fixture_endpoint: Option<String>,
    /// Requested OAuth scopes. An empty list leaves the scope selection to the shared flow.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) scopes: Vec<String>,
}

/// Explicit registration strategy for an MCP OAuth client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum McpOAuthRegistration {
    /// Use a public Client ID Metadata Document.
    Cimd,
    /// Register at the issuer's advertised dynamic client registration endpoint.
    Dcr,
    /// Use a client already registered with the provider.
    Preregistered,
    /// Use a developer-controlled OAuth and MCP fixture.
    ControlledFixture,
}

/// An MCP tool definition reviewed locally by the Daemon operator.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpReadTool {
    pub(crate) endpoint: String,
    pub(crate) name: String,
    pub(crate) input_schema: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_config_rejects_retired_web_search_settings() {
        let error = toml::from_str::<Config>(
            r#"
                [web_search]
                default_provider = "tavily"
                providers = ["brave", "tavily"]
            "#,
        )
        .expect_err("Web search settings belong in SQLite");
        assert!(error.to_string().contains("unknown field `web_search`"));
    }

    #[test]
    fn self_update_defaults_to_enabled_and_can_be_disabled() {
        let existing: Config = toml::from_str("listen_port = 0").expect("existing config");
        assert!(existing.self_update);
        let opted_out: Config = toml::from_str("self_update = false").expect("update opt-out");
        assert!(!opted_out.self_update);
        let initialized = toml::to_string(&Config::default()).expect("default config");
        assert!(initialized.contains("self_update = true"));
    }

    #[test]
    fn optional_mcp_oauth_preserves_existing_config() {
        let config: Config = toml::from_str("listen_port = 0").expect("existing config");
        assert!(config.mcp_oauth.apps.is_empty());
        assert!(config.mcp_oauth.https_callback_url.is_none());
        let initialized = toml::to_string(&Config::default()).expect("default config");
        assert!(!initialized.contains("mcp_oauth"));
    }

    #[test]
    fn configures_oauth_validation_by_service_id() {
        let config: Config = toml::from_str(
            r#"
                [mcp_oauth]
                https_callback_url = "https://daemon.example.com/callback"

                [mcp_oauth.apps.example]
                registration = "preregistered"
                client_id = "registered-client"
                client_secret_env = "MCP_TEST_CLIENT_SECRET"
                scopes = ["read"]

                [mcp_oauth.apps.metadata-example]
                registration = "cimd"
                cimd_url = "https://daemon.example.com/oauth/client-metadata.json"

                [mcp_oauth.apps.controlled-fixture]
                registration = "controlled_fixture"
                fixture_endpoint = "http://127.0.0.1:9000/mcp"
            "#,
        )
        .expect("MCP OAuth config");
        let oauth = config.mcp_oauth;
        assert_eq!(
            oauth.https_callback_url.as_deref(),
            Some("https://daemon.example.com/callback")
        );
        let app = &oauth.apps["example"];
        assert_eq!(app.registration, McpOAuthRegistration::Preregistered);
        assert_eq!(app.client_id.as_deref(), Some("registered-client"));
        assert_eq!(
            app.client_secret_env.as_deref(),
            Some("MCP_TEST_CLIENT_SECRET")
        );
        assert_eq!(app.scopes, ["read"]);
        let metadata = &oauth.apps["metadata-example"];
        assert_eq!(metadata.registration, McpOAuthRegistration::Cimd);
        assert_eq!(
            metadata.cimd_url.as_deref(),
            Some("https://daemon.example.com/oauth/client-metadata.json")
        );
        let fixture = &oauth.apps["controlled-fixture"];
        assert_eq!(
            fixture.registration,
            McpOAuthRegistration::ControlledFixture
        );
        assert_eq!(
            fixture.fixture_endpoint.as_deref(),
            Some("http://127.0.0.1:9000/mcp")
        );
    }
}
