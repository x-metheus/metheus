//! Filesystem contract and local ownership proof shared by the daemon and desktop.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{
    digest, hmac,
    rand::{SecureRandom, SystemRandom},
};
use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

#[cfg(windows)]
mod windows;

const DATABASE: &str = "data/metheus.sqlite3";
const MASTER_KEY: &str = "secrets/master.key";
const TOKEN: &str = "secrets/settings-token";
const LOCK: &str = "data/daemon.lock";
const CONFIG: &str = "config.toml";
const WORKSPACE: &str = "workspace";

/// Operator settings loaded once per daemon start.
#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub layout_version: u32,
    pub listen_port: u16,
    pub workspace: PathBuf,
    pub host_tools_enabled: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mcp_read_tools: Vec<McpReadTool>,
    /// Operator-supplied settings for MCP OAuth validation.
    #[serde(skip_serializing_if = "McpOAuthConfig::is_empty")]
    pub mcp_oauth: McpOAuthConfig,
    /// Public Web search settings, when enabled by the operator.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_search: Option<WebSearchConfig>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            layout_version: 1,
            listen_port: 8765,
            workspace: WORKSPACE.into(),
            host_tools_enabled: false,
            mcp_read_tools: Vec::new(),
            mcp_oauth: McpOAuthConfig::default(),
            web_search: None,
        }
    }
}

/// Daemon-wide public search providers and the default for queries without a preference.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WebSearchConfig {
    /// Provider offered as the default when the user gives no preference.
    pub default_provider: WebSearchProvider,
    /// Enabled providers, including the default.
    pub providers: BTreeSet<WebSearchProvider>,
}

/// A built-in provider that searches the public Web.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WebSearchProvider {
    /// Brave Search API.
    Brave,
    /// Tavily Search API.
    Tavily,
}

impl WebSearchProvider {
    /// The provider's identifier in configuration and tool calls.
    pub fn id(self) -> &'static str {
        match self {
            Self::Brave => "brave",
            Self::Tavily => "tavily",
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

#[derive(Debug)]
pub struct Root(PathBuf);

/// The selected root's canonical workspace and credentials.
pub struct Instance {
    pub config: Config,
    pub workspace: PathBuf,
    pub id: Uuid,
    pub master_key: Zeroizing<Vec<u8>>,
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

impl Root {
    pub fn resolve(explicit: Option<&Path>) -> Result<Self> {
        if let Some(path) = explicit {
            ensure!(
                path.is_absolute()
                    && path.file_name().is_some()
                    && !path.components().any(|part| part == Component::ParentDir),
                "instance_root_must_be_an_absolute_directory_path"
            );
            return Ok(Self(path.to_owned()));
        }
        let base = dirs::data_local_dir()
            .filter(|path| path.is_absolute())
            .context("account_data_directory_unavailable_supply_instance_root")?;
        let suffix = if cfg!(target_os = "linux") {
            "metheus/daemon/default"
        } else {
            "Metheus/Daemon/default"
        };
        Ok(Self(base.join(suffix)))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn database(&self) -> PathBuf {
        self.0.join(DATABASE)
    }

    pub fn is_empty(&self) -> Result<bool> {
        match fs::read_dir(&self.0) {
            Ok(mut entries) => Ok(entries.next().transpose()?.is_none()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // A dangling link is occupied even though its target does not exist.
                match fs::symlink_metadata(&self.0) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
                    Err(error) => Err(error.into()),
                    Ok(_) => Ok(false),
                }
            }
            Err(error) => Err(error.into()),
        }
    }

    pub fn config(&self) -> Result<Config> {
        let path = self.0.join(CONFIG);
        managed_path(&path, false).context("instance_config_missing_or_invalid")?;
        let config = fs::read_to_string(path).context("instance_config_read_failed")?;
        let mut table: toml::Table =
            toml::from_str(&config).context("instance_config_invalid_toml")?;
        // Old instances may still have this retired setting.
        table.remove("linear_staging_broker_origin");
        let config: Config = table.try_into().context("instance_config_invalid_toml")?;
        ensure!(
            config.layout_version == 1,
            "unsupported_instance_layout_version"
        );
        Ok(config)
    }

    /// Initialize once. The presence of config.toml marks a completed initialization.
    pub fn initialize(&self, initialize_database: fn(&Connection) -> Result<()>) -> Result<()> {
        ensure!(self.is_empty()?, "instance_root_occupied");
        if self.0.try_exists()? {
            managed_path(&self.0, true).context("instance_root_must_be_a_real_directory")?;
        } else {
            if let Some(parent) = self.0.parent() {
                fs::create_dir_all(parent)?;
            }
            create_private_dir(&self.0)?;
        }
        // Atomically claim the empty root, including when it already existed.
        create_private_dir(&self.0.join("data")).context("instance_root_occupied")?;
        create_private_dir(&self.0.join("secrets"))?;
        create_private_dir(&self.0.join(WORKSPACE))?;
        let master_key = Zeroizing::new(random_bytes()?);
        let token = Zeroizing::new(random_challenge()?);
        write_private(&self.0.join(MASTER_KEY), master_key.as_ref())?;
        write_private(&self.0.join(TOKEN), token.as_bytes())?;
        write_private(&self.0.join(LOCK), &[])?;
        write_private(&self.database(), &[])?;
        let database =
            Connection::open_with_flags(self.database(), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        initialize_database(&database)?;
        let id = Uuid::new_v4();
        let check = hmac::sign(
            &hmac::Key::new(hmac::HMAC_SHA256, master_key.as_ref()),
            id.as_bytes(),
        );
        database.execute_batch(
            "CREATE TABLE instance (one INTEGER PRIMARY KEY CHECK (one = 1),
                                    id BLOB NOT NULL, master_key_check BLOB NOT NULL);",
        )?;
        database.execute(
            "INSERT INTO instance VALUES (1, ?1, ?2)",
            params![id.as_bytes(), check.as_ref()],
        )?;
        database.close().map_err(|(_, error)| error)?;
        write_private(
            &self.0.join(CONFIG),
            toml::to_string(&Config::default())?.as_bytes(),
        )?;
        Ok(())
    }

    /// Acquires the exclusive startup lock and loads the selected instance.
    ///
    /// Keep the returned file open for as long as the Daemon uses the instance.
    /// Dropping it releases the lock.
    ///
    /// # Errors
    ///
    /// Returns an error when the lock cannot be acquired or the instance's
    /// configuration, paths, database, or credentials fail validation.
    pub fn start(&self) -> Result<(File, Instance)> {
        let lock = self.lock()?;
        let instance = self.read(OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        Ok((lock, instance))
    }

    fn lock(&self) -> Result<File> {
        managed_path(&self.0.join("data"), true)
            .context("instance_data_directory_missing_or_invalid")?;
        let path = self.0.join(LOCK);
        managed_path(&path, false).context("instance_lock_missing_or_invalid")?;
        let file = File::options().read(true).write(true).open(path)?;
        file.try_lock()
            .context("instance_already_in_use_or_lock_unavailable")?;
        Ok(file)
    }

    pub fn open(&self) -> Result<Instance> {
        self.read(OpenFlags::SQLITE_OPEN_READ_ONLY)
    }

    fn read(&self, flags: OpenFlags) -> Result<Instance> {
        let config = self.config()?;
        let workspace = self.workspace(&config.workspace)?;
        let database = self.database();
        managed_path(&self.0.join("data"), true)
            .context("instance_data_directory_missing_or_invalid")?;
        managed_path(&database, false).context("instance_database_missing_or_invalid")?;
        managed_path(&self.0.join("secrets"), true)
            .context("instance_secrets_directory_missing_or_invalid")?;
        let key_path = self.0.join(MASTER_KEY);
        managed_path(&key_path, false).context("master_key_missing_or_invalid")?;
        let master_key = Zeroizing::new(fs::read(key_path).context("master_key_read_failed")?);
        ensure!(master_key.len() == 32, "master_key_invalid");
        let token_path = self.0.join(TOKEN);
        managed_path(&token_path, false).context("settings_token_missing_or_invalid")?;
        let mut token =
            Zeroizing::new(fs::read_to_string(token_path).context("settings_token_read_failed")?);
        let trimmed = token.trim_end_matches(['\r', '\n']).len();
        token.truncate(trimmed);
        ensure!(
            !token.is_empty() && token.bytes().all(|byte| byte.is_ascii_graphic()),
            "settings_token_invalid"
        );
        let database = Connection::open_with_flags(database, flags)?;
        database.busy_timeout(Duration::from_secs(1))?;
        let (id, check): (Vec<u8>, Vec<u8>) = database
            .query_row(
                "SELECT id, master_key_check FROM instance WHERE one = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .context("instance_identity_missing_or_invalid")?;
        let id = Uuid::from_slice(&id).context("instance_identity_invalid")?;
        hmac::verify(
            &hmac::Key::new(hmac::HMAC_SHA256, &master_key),
            id.as_bytes(),
            &check,
        )
        .map_err(|_| anyhow::anyhow!("master_key_mismatch"))?;
        Ok(Instance {
            config,
            workspace,
            id,
            master_key,
            token,
        })
    }

    fn workspace(&self, configured: &Path) -> Result<PathBuf> {
        let root = fs::canonicalize(&self.0).context("instance_root_unavailable")?;
        if configured.is_absolute() {
            let workspace = configured
                .canonicalize()
                .context("external_workspace_unavailable")?;
            ensure!(workspace.is_dir(), "workspace_must_be_a_directory");
            ensure!(
                !contains(&root, &workspace)? && !contains(&workspace, &root)?,
                "external_workspace_must_be_disjoint_from_instance_root"
            );
            Ok(workspace)
        } else {
            ensure!(
                configured
                    .components()
                    .filter(|part| *part != Component::CurDir)
                    .eq(Path::new(WORKSPACE).components()),
                "workspace_must_be_workspace_or_an_absolute_path"
            );
            let workspace = root.join(WORKSPACE);
            managed_path(&workspace, true).context("default_workspace_missing_or_invalid")?;
            Ok(workspace)
        }
    }

    /// Reads the configured provider's API key from this instance's secrets directory.
    ///
    /// # Errors
    ///
    /// Returns an error if the key file is unavailable or its value cannot be used as an API key.
    pub fn web_search_key(&self, provider: WebSearchProvider) -> Result<Zeroizing<String>> {
        let directory = self.0.join("secrets");
        managed_path(&directory, true).context("instance_secrets_directory_missing_or_invalid")?;
        let file = directory.join(format!("web-search-{}-key", provider.id()));
        managed_path(&file, false).context("web_search_key_file_missing_or_invalid")?;
        let mut key =
            Zeroizing::new(fs::read_to_string(file).context("web_search_key_read_failed")?);
        let trimmed = key.trim_end_matches(['\r', '\n']).len();
        key.truncate(trimmed);
        ensure!(
            !key.is_empty() && key.bytes().all(|byte| byte.is_ascii_graphic()),
            "web_search_key_invalid"
        );
        Ok(key)
    }

    pub fn cache_dir(&self) -> io::Result<PathBuf> {
        self.disposable_dir("cache")
    }

    pub fn log_dir(&self) -> io::Result<PathBuf> {
        managed_path(&self.0.join(CONFIG), false)?;
        self.disposable_dir("logs")
    }

    fn disposable_dir(&self, name: &str) -> io::Result<PathBuf> {
        let path = self.0.join(name);
        match create_private_dir(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                managed_path(&path, true)?
            }
            Err(error) => return Err(error),
        }
        Ok(path)
    }
}

fn random_bytes() -> Result<[u8; 32]> {
    let mut bytes = [0; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("system_random_unavailable"))?;
    Ok(bytes)
}

pub fn random_challenge() -> Result<String> {
    Ok(URL_SAFE_NO_PAD.encode(random_bytes()?))
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Health {
    pub service: String,
    #[serde(rename = "instanceId")]
    pub instance_id: Uuid,
    pub proof: Option<String>,
}

pub const SERVICE: &str = "metheus-agent-daemon";

pub fn token_digest(token: &str) -> digest::Digest {
    digest::digest(&digest::SHA256, token.as_bytes())
}

pub fn health_proof(token: digest::Digest, id: Uuid, port: u16, challenge: &str) -> Option<String> {
    let message = health_message(id, port, challenge)?;
    let key = hmac::Key::new(hmac::HMAC_SHA256, token.as_ref());
    Some(URL_SAFE_NO_PAD.encode(hmac::sign(&key, &message)))
}

pub fn verify_health(instance: &Instance, challenge: &str, health: &Health) -> bool {
    if health.service != SERVICE || health.instance_id != instance.id {
        return false;
    }
    let Some(message) = health_message(instance.id, instance.config.listen_port, challenge) else {
        return false;
    };
    let mut proof = [0; 32];
    if health
        .proof
        .as_deref()
        .and_then(|value| URL_SAFE_NO_PAD.decode_slice(value, &mut proof).ok())
        != Some(proof.len())
    {
        return false;
    }
    let key = hmac::Key::new(hmac::HMAC_SHA256, token_digest(&instance.token).as_ref());
    hmac::verify(&key, &message, &proof).is_ok()
}

fn health_message(id: Uuid, port: u16, challenge: &str) -> Option<[u8; 77]> {
    let mut message = [0; 77];
    message[..27].copy_from_slice(b"metheus-instance-health-v1\0");
    message[27..43].copy_from_slice(id.as_bytes());
    message[43..45].copy_from_slice(&port.to_be_bytes());
    (URL_SAFE_NO_PAD
        .decode_slice(challenge, &mut message[45..])
        .ok()?
        == 32)
        .then_some(message)
}

fn contains(directory: &Path, entry: &Path) -> Result<bool> {
    #[cfg(unix)]
    let identity = |path: &Path| {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(path).map(|metadata| (metadata.dev(), metadata.ino()))
    };
    #[cfg(not(unix))]
    let identity = |path: &Path| same_file::Handle::from_path(path);
    let directory = identity(directory).context("workspace_identity_unavailable")?;
    for ancestor in entry.ancestors() {
        if directory == identity(ancestor).context("workspace_identity_unavailable")? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn managed_path(path: &Path, directory: bool) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !(if directory {
        metadata.is_dir()
    } else {
        metadata.is_file()
    }) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

#[cfg(windows)]
use windows::create_private_dir;

fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::{Config, McpOAuthRegistration, WebSearchProvider};

    #[test]
    fn web_search_is_opt_in_and_configures_multiple_providers() {
        let existing: Config = toml::from_str("listen_port = 0").expect("existing config");
        assert!(existing.web_search.is_none());
        let initialized = toml::to_string(&Config::default()).expect("default config");
        assert!(!initialized.contains("web_search"));

        let config: Config = toml::from_str(
            r#"
                [web_search]
                default_provider = "tavily"
                providers = ["brave", "tavily"]
            "#,
        )
        .expect("Web search config");
        let search = config.web_search.expect("enabled Web search");
        assert_eq!(search.default_provider, WebSearchProvider::Tavily);
        assert_eq!(
            search.providers,
            [WebSearchProvider::Brave, WebSearchProvider::Tavily].into()
        );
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
