//! Local Agent Daemon startup and owner-authorized pairing.

use std::fs;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use metheus_daemon_instance::{Config, DaemonHome, DaemonHomeError, Health, SERVICE};
use reqwest::{Client, ClientBuilder, RequestBuilder, Response};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use tauri::Manager;
use uuid::Uuid;
use zeroize::Zeroizing;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const READINESS_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_RESPONSE_BYTES: usize = 16 * 1024;
const NO_AUTOSTART: &str = "disable-autostart";
const UNVERIFIED: &str = "The listener could not be verified as the local Agent Daemon.";
const INVALID_RESPONSE: &str = "The Agent Daemon sent an invalid response.";
const NO_RESPONSE: &str = "The local Agent Daemon did not respond.";
const LOCAL_PAIRING_ORIGIN: &str = concat!(
    "Use 127.0.0.1 or localhost and the local Agent Daemon's port in ~/.metheus/config.toml. ",
    "Remote Daemons, including through an SSH tunnel, require HTTPS.",
);

pub(super) struct LocalDaemon {
    profile_directory: PathBuf,
    home: Result<DaemonHome, DaemonHomeError>,
    recall_bundle: Option<PathBuf>,
    saved_instance: Option<(Uuid, String)>,
    child: Mutex<Option<Child>>,
}

impl LocalDaemon {
    pub(super) fn new(
        profile_directory: PathBuf,
        resource_directory: Option<PathBuf>,
        home: Result<DaemonHome, DaemonHomeError>,
        saved_instance: Option<(Uuid, String)>,
    ) -> Self {
        Self {
            profile_directory,
            home,
            recall_bundle: resource_directory.map(|directory| directory.join("recall-model")),
            saved_instance,
            child: Mutex::new(None),
        }
    }

    fn home(&self) -> Result<&DaemonHome, String> {
        self.home.as_ref().map_err(ToString::to_string)
    }

    pub(super) fn origin(&self) -> String {
        self.home()
            .ok()
            .and_then(|home| home.config().ok())
            .map_or_else(Self::default_origin, |config| {
                local_origin(address(&config))
            })
    }

    pub(super) fn default_origin() -> String {
        local_origin(address(&Config::default()))
    }

    pub(super) fn autostart(&self) -> Result<bool, String> {
        self.profile_directory
            .join(NO_AUTOSTART)
            .try_exists()
            .map(|disabled| !disabled)
            .map_err(|error| error.to_string())
    }

    fn set_autostart(&self, enabled: bool) -> Result<(), String> {
        let setting = self.profile_directory.join(NO_AUTOSTART);
        if enabled {
            match fs::remove_file(setting) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
            }
        } else {
            fs::create_dir_all(&self.profile_directory).and_then(|()| fs::write(setting, []))
        }
        .map_err(|error| format!("Could not save the local launch setting: {error}"))
    }

    fn start_if_needed(&self, intent: LaunchIntent) -> Result<Option<SocketAddr>, String> {
        let saved = match intent {
            LaunchIntent::Reconnect => match &self.saved_instance {
                Some(saved) => Some(saved),
                None => return Ok(None),
            },
            LaunchIntent::Pair => None,
        };
        let home = self.home()?;
        let address = configured_address(home)?;
        if let Some((saved_id, saved_origin)) = saved {
            if saved_origin != &local_origin(address) {
                return Err(
                    "The local Agent Daemon address has changed. Pair this desktop again.".into(),
                );
            }
            if home.instance_id().is_ok_and(|id| id != *saved_id) {
                return Err("The local Agent Daemon has changed. Pair this desktop again.".into());
            }
        }
        let mut child = self
            .child
            .lock()
            .map_err(|_| "Local launch is unavailable.")?;
        if std::net::TcpStream::connect_timeout(&address, REQUEST_TIMEOUT).is_ok() {
            return Ok(Some(address));
        }
        if let Some(process) = child.as_mut() {
            if process
                .try_wait()
                .map_err(|error| error.to_string())?
                .is_none()
            {
                return Ok(Some(address));
            }
            *child = None;
        }
        if !self.autostart()? {
            return Ok(None);
        }
        let mut command = Self::command()?;
        command.arg("--file-logs");
        if let Some(bundle) = &self.recall_bundle {
            command.env("METHEUS_AGENT_RECALL_BUNDLE_DIR", bundle);
            if std::env::var_os("METHEUS_AGENT_RECALL_DOWNLOAD").is_none() {
                command.env("METHEUS_AGENT_RECALL_DOWNLOAD", "1");
            }
        }
        let process = command
            .spawn()
            .map_err(|error| format!("Could not start the local Agent Daemon: {error}"))?;
        tracing::info!(pid = process.id(), "Local Agent Daemon spawned");
        *child = Some(process);
        Ok(Some(address))
    }

    fn command() -> Result<Command, String> {
        let mut command = Command::new(daemon_binary()?);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        #[cfg(windows)]
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        Ok(command)
    }

    async fn wait_for_daemon(&self, address: SocketAddr) -> Result<Option<Uuid>, String> {
        let client = local_client()?;
        let deadline = tokio::time::Instant::now() + READINESS_TIMEOUT;
        let mut child_exit = None;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            let probe_timeout = remaining.min(REQUEST_TIMEOUT);
            let probe = self.live_instance(address, &client, probe_timeout).await?;
            if let HealthProbe::Ready(id) = probe {
                return Ok(Some(id));
            }
            if child_exit.is_none() {
                let mut child = self
                    .child
                    .lock()
                    .map_err(|_| "Local launch is unavailable.")?;
                let Some(process) = child.as_mut() else {
                    return match probe {
                        HealthProbe::NotListening => Ok(None),
                        _ => Err(UNVERIFIED.into()),
                    };
                };
                // A standalone daemon may hold daemon.lock and still be initializing.
                child_exit = process.try_wait().map_err(|error| error.to_string())?;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            tokio::time::sleep(remaining.min(Duration::from_millis(50))).await;
        }
        if let Some(exit) = child_exit {
            return Err(format!(
                "The local Agent Daemon exited before becoming ready ({exit})."
            ));
        }
        Err("The local Agent Daemon did not become ready.".into())
    }

    async fn readiness(
        &self,
        address: SocketAddr,
        intent: LaunchIntent,
    ) -> Result<Option<LocalReadiness>, String> {
        let Some(id) = self.wait_for_daemon(address).await? else {
            return Ok(None);
        };
        let attached = self
            .saved_instance
            .as_ref()
            .is_some_and(|(saved, origin)| *saved == id && *origin == local_origin(address));
        if intent == LaunchIntent::Reconnect && !attached {
            return Err("The local Agent Daemon has changed. Pair this desktop again.".into());
        }
        Ok(Some(LocalReadiness { attached }))
    }

    /// Checks the saved origin and instance ID before the client can send device credentials.
    pub(super) async fn verified_client(&self, id: Uuid, origin: &str) -> Result<Client, String> {
        let address = configured_address(self.home()?)?;
        if origin != local_origin(address) {
            return Err(UNVERIFIED.into());
        }
        let (client, live_id) = self.verified_instance(address).await?;
        if live_id != id {
            return Err(UNVERIFIED.into());
        }
        Ok(client)
    }

    async fn verified_instance(&self, address: SocketAddr) -> Result<(Client, Uuid), String> {
        let client = local_client()?;
        match self
            .live_instance(address, &client, REQUEST_TIMEOUT)
            .await?
        {
            HealthProbe::Ready(id) => Ok((client, id)),
            HealthProbe::NotListening | HealthProbe::TimedOut => Err(UNVERIFIED.into()),
        }
    }

    async fn live_instance(
        &self,
        address: SocketAddr,
        client: &Client,
        timeout: Duration,
    ) -> Result<HealthProbe, String> {
        if !address.ip().is_loopback() {
            return Err(UNVERIFIED.into());
        }
        let response = match client
            .get(format!("{}/health", local_origin(address)))
            .timeout(timeout)
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) if error.is_connect() => return Ok(HealthProbe::NotListening),
            Err(error) if error.is_timeout() => return Ok(HealthProbe::TimedOut),
            Err(_) => return Err(UNVERIFIED.into()),
        };
        let health: Health = match read_json(response).await {
            Ok(health) => health,
            Err(JsonResponseError::TimedOut) => return Ok(HealthProbe::TimedOut),
            Err(JsonResponseError::Refused | JsonResponseError::Invalid) => {
                return Err(UNVERIFIED.into())
            }
        };
        if health.service != SERVICE {
            return Err(UNVERIFIED.into());
        }
        let home = self.home()?;
        let id = home
            .instance_id()
            .map_err(|error| format!("Could not read the local Agent Daemon identity: {error}"))?;
        if health.instance_id != id || configured_address(home)? != address {
            return Err(UNVERIFIED.into());
        }
        Ok(HealthProbe::Ready(id))
    }

    async fn pairing_code(&self, app_name: &str) -> Result<super::PairingRequest, String> {
        let home = self.home()?;
        let address = configured_address(home)?;
        let origin = local_origin(address);
        let (client, id) = self.verified_instance(address).await?;
        let token = home.settings_token_for(id).map_err(|error| {
            format!("Could not read the verified local Agent Daemon settings token: {error}")
        })?;
        let input = serde_json::json!({"name": format!("{app_name} ({})", std::env::consts::OS)});
        #[derive(Deserialize)]
        struct Code {
            code: String,
        }
        let request = client
            .post(format!("{origin}/api/pairing/codes"))
            .bearer_auth(token.as_str())
            .json(&input);
        let result: Code = request_json(
            request,
            "The local Agent Daemon refused to issue a pairing code.",
        )
        .await?;
        Ok(super::PairingRequest {
            code: result.code,
            service_url: origin,
            local_instance_id: Some(id),
        })
    }

    /// Exchanges a manual or generated code with the verified local Agent Daemon.
    pub(super) async fn exchange_pairing_code(
        &self,
        origin: &str,
        code: &str,
        expected_id: Option<Uuid>,
    ) -> Result<super::Connection, String> {
        let code = code.trim();
        if code.is_empty() || code.len() > 256 || code.chars().any(char::is_control) {
            return Err("Enter a valid pairing code from the Agent Daemon.".into());
        }
        let origin = super::service_origin(origin)?;
        let address = configured_address(self.home()?).map_err(|_| LOCAL_PAIRING_ORIGIN)?;
        if origin.scheme() != "http"
            || !matches!(origin.host_str(), Some("127.0.0.1" | "localhost"))
            || origin.port_or_known_default() != Some(address.port())
        {
            return Err(LOCAL_PAIRING_ORIGIN.into());
        }
        let origin = local_origin(address);
        let (client, id) = self.verified_instance(address).await?;
        if expected_id.is_some_and(|expected| expected != id) {
            return Err("The local Agent Daemon changed while pairing.".into());
        }
        #[derive(Deserialize)]
        struct Paired {
            token: String,
        }
        let request = client
            .post(format!("{origin}/api/pairing/exchange"))
            .json(&serde_json::json!({"code": code}));
        let paired: Paired = request_json(
            request,
            "The local Agent Daemon refused the pairing code. Check the code or ask for a new one.",
        )
        .await?;
        Ok(super::Connection {
            base_url: origin,
            token: paired.token,
            local_instance_id: Some(id),
            native_credential: None,
        })
    }
}

pub(super) async fn exchange_remote_pairing_code(
    origin: &url::Url,
    code: &str,
) -> Result<super::Connection, String> {
    const UNREACHABLE: &str = "Could not reach the Service. Check the address and connection.";
    const REFUSED: &str =
        "The Service could not pair this device. Ask the Service Host for a new code.";
    if origin.scheme() != "https" {
        return Err("Use an HTTPS Service address.".into());
    }
    let code = code.trim();
    if code.is_empty() || code.len() > 256 || code.chars().any(char::is_control) {
        return Err("Enter a valid pairing code from the Agent Daemon.".into());
    }

    // The pairing API only receives the verifier, even when the pairing code came from the WebView.
    let mut bytes = Zeroizing::new([0; 32]);
    SystemRandom::new()
        .fill(bytes.as_mut())
        .map_err(|_| "Could not create a native device credential.")?;
    let native_credential = URL_SAFE_NO_PAD.encode(bytes.as_ref());
    let digest = ring::digest::digest(&ring::digest::SHA256, native_credential.as_bytes());
    let base_url = origin.origin().ascii_serialization();
    let client = https_client(Duration::from_secs(5)).map_err(|_| UNREACHABLE)?;
    let response = client.post(format!("{base_url}/api/pairing/exchange"))
        .timeout(Duration::from_secs(10))
        .json(&serde_json::json!({"code": code, "nativeCredentialDigest": digest.as_ref()}))
        .send()
        .await
        .map_err(|error| {
            let mut source = std::error::Error::source(&error);
            while let Some(cause) = source {
                if matches!(cause.downcast_ref::<rustls::Error>(), Some(rustls::Error::InvalidCertificate(_))) {
                    return "The Service TLS certificate is not trusted. Install a trusted certificate for the Service.";
                }
                source = cause.source();
            }
            UNREACHABLE
        })?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        return Err(
            "This pairing code is invalid or has expired. Ask the Service Host for a new code."
                .into(),
        );
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Paired {
        token: String,
        #[serde(default)]
        native_credential_enrolled: bool,
    }
    let paired: Paired = read_json(response).await.map_err(|_| REFUSED)?;
    Ok(super::Connection {
        base_url,
        token: paired.token,
        local_instance_id: None,
        native_credential: paired
            .native_credential_enrolled
            .then_some(native_credential),
    })
}

fn address(config: &Config) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, config.listen_port))
}

fn local_origin(address: SocketAddr) -> String {
    if address.port() == 80 {
        format!("http://{}", address.ip())
    } else {
        format!("http://{address}")
    }
}

fn configured_address(home: &DaemonHome) -> Result<SocketAddr, String> {
    let config = home
        .config()
        .map_err(|error| format!("Could not load the local Agent Daemon configuration: {error}"))?;
    if config.listen_port == 0 {
        return Err(
            "Set a fixed listen_port in ~/.metheus/config.toml to attach from the desktop.".into(),
        );
    }
    Ok(address(&config))
}

fn daemon_binary() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("METHEUS_AGENT_DAEMON_BIN").map(PathBuf::from) {
        if path.is_absolute() && path.is_file() {
            return Ok(path);
        }
        return Err(
            "METHEUS_AGENT_DAEMON_BIN must point to an installed Agent Daemon executable.".into(),
        );
    }
    let name = format!("metheus-agent-daemon{}", std::env::consts::EXE_SUFFIX);
    let beside_app = std::env::current_exe()
        .ok()
        .map(|path| path.with_file_name(&name));
    let path = std::env::var_os("PATH").unwrap_or_default();
    beside_app
        .into_iter()
        .chain(
            std::env::split_paths(&path)
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join(&name)),
        )
        .find(|path| path.is_file())
        .ok_or_else(|| "Install the Agent Daemon or enter the address of a running daemon.".into())
}

fn local_client() -> Result<Client, String> {
    const ERROR: &str = "Could not create the local Agent Daemon HTTP client.";
    http_client_builder(rustls::RootCertStore::empty())
        .map_err(|_| ERROR)?
        .connect_timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|_| ERROR.into())
}

pub(super) fn http_client_builder(
    roots: rustls::RootCertStore,
) -> Result<ClientBuilder, rustls::Error> {
    // Reqwest needs an explicit crypto provider even when the requests use HTTP.
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(Client::builder()
        .tls_backend_preconfigured(tls)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none()))
}

pub(super) fn https_client(
    connect_timeout: Duration,
) -> Result<Client, Box<dyn std::error::Error + Send + Sync>> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    Ok(http_client_builder(roots)?
        .https_only(true)
        .connect_timeout(connect_timeout)
        .build()?)
}

async fn request_json<T: DeserializeOwned>(
    request: RequestBuilder,
    refused: &'static str,
) -> Result<T, String> {
    let response = request
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .map_err(|error| {
            if error.is_timeout() {
                NO_RESPONSE
            } else {
                "Could not reach the local Agent Daemon."
            }
        })?;
    read_json(response).await.map_err(|error| match error {
        JsonResponseError::Refused => refused.into(),
        JsonResponseError::TimedOut => NO_RESPONSE.into(),
        JsonResponseError::Invalid => INVALID_RESPONSE.into(),
    })
}

enum JsonResponseError {
    Refused,
    TimedOut,
    Invalid,
}

async fn read_json<T: DeserializeOwned>(mut response: Response) -> Result<T, JsonResponseError> {
    if !response.status().is_success() {
        return Err(JsonResponseError::Refused);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| {
        if error.is_timeout() {
            JsonResponseError::TimedOut
        } else {
            JsonResponseError::Invalid
        }
    })? {
        if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err(JsonResponseError::Invalid);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| JsonResponseError::Invalid)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LaunchIntent {
    Reconnect,
    Pair,
}

enum HealthProbe {
    Ready(Uuid),
    NotListening,
    TimedOut,
}

#[derive(Serialize)]
pub(super) struct LocalReadiness {
    attached: bool,
}

#[tauri::command]
pub(super) async fn ensure_local_daemon(
    app: tauri::AppHandle,
    state: tauri::State<'_, LocalDaemon>,
    initialize: bool,
) -> Result<Option<LocalReadiness>, String> {
    let intent = if initialize {
        LaunchIntent::Pair
    } else {
        LaunchIntent::Reconnect
    };
    let address = tauri::async_runtime::spawn_blocking(move || {
        app.state::<LocalDaemon>().start_if_needed(intent)
    })
    .await
    .map_err(|_| "Local launch is unavailable.")??;
    let Some(address) = address else {
        return Ok(None);
    };
    state.readiness(address, intent).await
}

#[tauri::command]
pub(super) fn set_daemon_autostart(
    state: tauri::State<'_, LocalDaemon>,
    enabled: bool,
) -> Result<(), String> {
    state.set_autostart(enabled)
}

#[tauri::command]
pub(super) async fn local_daemon_pairing_code(
    app: tauri::AppHandle,
    state: tauri::State<'_, LocalDaemon>,
) -> Result<super::PairingRequest, String> {
    state.pairing_code(&app.package_info().name).await
}

#[cfg(test)]
mod tests;
