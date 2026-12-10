//! Filesystem, health response, and networking contracts shared by the daemon and desktop.

use std::collections::BTreeMap;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

mod home;
mod http;
mod os_version;

pub use home::{
    DaemonHome, DaemonHomeError, LockedDaemonHome, prepare_database_backups,
    tighten_database_backup_permissions,
};
pub use http::{ReadBoundedError, read_bounded_into};
pub use os_version::os_version;

const WORKSPACE: &str = "workspace";

/// Operator settings loaded once per daemon start.
#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub listen_port: u16,
    pub workspace: PathBuf,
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
            listen_port: 8765,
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
    pub https_callback_url: Option<String>,
    /// App settings keyed by the catalog's service ID. An empty map enables no validation paths.
    pub apps: BTreeMap<String, McpOAuthApp>,
}

impl McpOAuthConfig {
    fn is_empty(&self) -> bool {
        self.https_callback_url.is_none() && self.apps.is_empty()
    }
}

/// OAuth client registration and requested scopes for one MCP service.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpOAuthApp {
    /// How the Agent Daemon obtains or selects the OAuth client registration.
    pub registration: McpOAuthRegistration,
    /// Client ID supplied by the provider or assigned by a controlled fixture.
    pub client_id: Option<String>,
    /// Name of the environment variable holding a confidential client's secret.
    pub client_secret_env: Option<String>,
    /// Public HTTPS Client ID Metadata Document URL, used as the client ID for CIMD.
    pub cimd_url: Option<String>,
    /// Loopback MCP endpoint for the developer-only `controlled-fixture` service.
    pub fixture_endpoint: Option<String>,
    /// Requested OAuth scopes. An empty list leaves the scope selection to the shared flow.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
}

/// Explicit registration strategy for an MCP OAuth client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum McpOAuthRegistration {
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
    pub endpoint: String,
    pub name: String,
    pub input_schema: String,
}

/// The daemon's startup settings, resolved workspace, and credentials.
pub struct Instance {
    pub config: Config,
    pub workspace: PathBuf,
    pub id: Uuid,
    pub token: Zeroizing<String>,
}

impl fmt::Debug for Instance {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Instance")
            .field("id", &self.id)
            .field("workspace", &self.workspace)
            .finish_non_exhaustive()
    }
}

/// Identity and compatibility reported by the Agent Daemon’s health endpoint.
#[derive(Debug, Deserialize, Serialize)]
pub struct Health {
    pub service: String,
    #[serde(rename = "instanceId")]
    pub instance_id: Uuid,
    /// Zero identifies a health response from before protocol negotiation.
    #[serde(rename = "protocolVersion", default)]
    pub protocol_version: u32,
}

/// Identity returned by the authenticated local managed-session endpoint.
#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedSessionIdentity {
    pub instance_id: Uuid,
    pub boot_id: Uuid,
}

pub const SERVICE: &str = "metheus-agent-daemon";

/// Header used to authenticate desktop-managed session requests.
pub const MANAGED_SHUTDOWN_TOKEN_HEADER: &str = "x-metheus-shutdown-token";

/// Per-launch shutdown credential passed from the desktop to a local Agent Daemon.
pub const MANAGED_SHUTDOWN_TOKEN_ENV: &str = "METHEUS_MANAGED_SHUTDOWN_TOKEN";
/// Where the lock-winning Agent Daemon publishes its boot ID and shutdown credential.
pub const MANAGED_SESSION_PATH_ENV: &str = "METHEUS_MANAGED_SESSION_PATH";

/// Protocol version shared by this release of the Agent Daemon and desktop.
pub const PROTOCOL_VERSION: u32 = 8;

/// Oldest desktop protocol version accepted by the Agent Daemon.
pub const MIN_CLIENT_PROTOCOL_VERSION: u32 = 8;

/// Oldest Agent Daemon protocol version accepted by the desktop.
pub const MIN_DAEMON_PROTOCOL_VERSION: u32 = 8;

/// Header sent with paired-device requests to the Agent Daemon.
pub const PROTOCOL_VERSION_HEADER: &str = "x-metheus-protocol-version";

/// Provider credential variables excluded from Shell processes on the daemon and desktop.
pub const PROVIDER_CREDENTIAL_ENV: [&str; 4] = [
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "BRAVE_API_KEY",
    "TAVILY_API_KEY",
];

/// Returns whether `ip` is a globally routable public address, rejecting private, special-purpose,
/// cloud metadata, and private DNS64-embedded destinations.
pub fn public_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let [a, b, c, d] = ip.octets();
            !ip.is_private()
                && !matches!(
                    (a, b, c, d),
                    (0 | 127 | 224..=255, _, _, _)
                        | (100, 64..=127, _, _)
                        | (168, 63, 129, 16)
                        | (169, 254, _, _)
                        | (192, 0, 0 | 2, _)
                        | (192, 88, 99, _)
                        | (198, 18 | 19, _, _)
                        | (198, 51, 100, _)
                        | (203, 0, 113, _)
                )
        }
        IpAddr::V6(ip) => {
            let segments = ip.segments();
            // DNS64's well-known prefix (64:ff9b::/96) embeds an IPv4 destination.
            if let [0x64, 0xff9b, 0, 0, 0, 0, high, low] = segments {
                let ipv4 = Ipv4Addr::from_bits((u32::from(high) << 16) | u32::from(low));
                return public_ip(ipv4.into());
            }
            let [first, second, ..] = segments;
            // Global unicast, excluding special-purpose, tunnel, and documentation ranges.
            first & 0xe000 == 0x2000
                && !matches!(
                    (first, second),
                    (0x2001, 0..=0x01ff | 0x0db8) | (0x2002 | 0x3fff, _)
                )
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use super::{Config, McpOAuthRegistration, public_ip};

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

    #[test]
    fn public_ip_allows_global_and_public_dns64_while_rejecting_special_ranges() {
        for allowed in ["8.8.8.8", "2606:4700:4700::1111", "64:ff9b::808:808"] {
            assert!(public_ip(allowed.parse::<IpAddr>().unwrap()), "{allowed}");
        }
        for rejected in [
            "127.0.0.1",
            "10.0.0.1",
            "100.64.0.1",
            "168.63.129.16",
            "169.254.169.254",
            "::ffff:192.168.1.2",
            "64:ff9b::c0a8:102",
            "2001:db8::1",
        ] {
            assert!(
                !public_ip(rejected.parse::<IpAddr>().unwrap()),
                "{rejected}"
            );
        }
    }
}
