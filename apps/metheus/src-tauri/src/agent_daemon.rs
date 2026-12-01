//! Local Agent Daemon startup and owner-authorized pairing.

use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use metheus_daemon_instance::{Config, Health, Instance, Root, SERVICE};
use reqwest::{Client, ClientBuilder, RequestBuilder, Response};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use tauri::Manager;
use uuid::Uuid;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const READINESS_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_RESPONSE_BYTES: usize = 16 * 1024;
const NO_AUTOSTART: &str = "disable-autostart";
const UNVERIFIED: &str =
    "The listener could not be verified as the selected local Metheus Daemon instance.";
const INVALID_RESPONSE: &str = "The Agent Daemon sent an invalid response.";
const NO_RESPONSE: &str = "The local Agent Daemon did not respond.";
const LOCAL_PAIRING_ORIGIN: &str = concat!(
    "Use the selected local Daemon's 127.0.0.1 or localhost address and configured port. ",
    "For a different local instance, start Metheus with its absolute --instance-root. ",
    "Remote Daemons, including through an SSH tunnel, require HTTPS.",
);

pub(super) struct LocalDaemon {
    profile_directory: PathBuf,
    root: Result<Root, String>,
    recall_bundle: Option<PathBuf>,
    saved_instance: Option<(Uuid, String)>,
    child: Mutex<Option<Child>>,
}

impl LocalDaemon {
    pub(super) fn new(
        profile_directory: PathBuf,
        resource_directory: Option<PathBuf>,
        explicit_root: Result<Option<PathBuf>, String>,
        saved_instance: Option<(Uuid, String)>,
    ) -> Self {
        Self {
            profile_directory,
            root: explicit_root
                .and_then(|path| Root::resolve(path.as_deref()).map_err(|error| error.to_string())),
            recall_bundle: resource_directory.map(|directory| directory.join("recall-model")),
            saved_instance,
            child: Mutex::new(None),
        }
    }

    fn root(&self) -> Result<&Root, String> {
        self.root.as_ref().map_err(Clone::clone)
    }

    pub(super) fn origin(&self) -> String {
        let config = self
            .root()
            .ok()
            .and_then(|root| root.config().ok())
            .unwrap_or_default();
        local_origin(address(&config))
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

    fn start_if_needed(&self, initialize: bool) -> Result<Option<SocketAddr>, String> {
        let root = self.root()?;
        let mut child = self
            .child
            .lock()
            .map_err(|_| "Local launch is unavailable.")?;
        let autostart = self.autostart()?;
        if root.is_empty().map_err(|error| error.to_string())? {
            if !initialize || !autostart {
                return Ok(None);
            }
            let initialized = self
                .command(root.path())?
                .arg("--init")
                .status()
                .map_err(|error| format!("Could not initialize the local Agent Daemon: {error}"))?;
            if !initialized.success() {
                return Err("Could not initialize the local Agent Daemon. Check that its instance root is empty and writable.".into());
            }
        }
        let address = configured_address(root)?;
        if !initialize
            && self
                .saved_instance
                .as_ref()
                .is_some_and(|(_, origin)| origin != &local_origin(address))
        {
            return Err(
                "The local Metheus Daemon address has changed. Pair this desktop again.".into(),
            );
        }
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
        if !autostart {
            return Ok(None);
        }
        let mut command = self.command(root.path())?;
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

    fn command(&self, root: &Path) -> Result<Command, String> {
        let mut command = Command::new(daemon_binary()?);
        command
            .arg("--instance-root")
            .arg(root)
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
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            let probe_timeout = remaining.min(REQUEST_TIMEOUT);
            match self.live_instance(address, &client, probe_timeout).await? {
                HealthProbe::Ready(instance) => return Ok(Some(instance.id)),
                HealthProbe::NotListening => {
                    if !self.check_spawned_child()? {
                        return Ok(None);
                    }
                }
                HealthProbe::TimedOut => {
                    if !self.check_spawned_child()? {
                        return Err(UNVERIFIED.into());
                    }
                }
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            tokio::time::sleep(remaining.min(Duration::from_millis(50))).await;
        }
        Err("The local Agent Daemon did not become ready.".into())
    }

    fn check_spawned_child(&self) -> Result<bool, String> {
        let mut child = self
            .child
            .lock()
            .map_err(|_| "Local launch is unavailable.")?;
        let Some(process) = child.as_mut() else {
            return Ok(false);
        };
        if let Some(exit) = process.try_wait().map_err(|error| error.to_string())? {
            *child = None;
            return Err(format!(
                "The local Agent Daemon exited before becoming ready ({exit})."
            ));
        }
        Ok(true)
    }

    async fn readiness(
        &self,
        address: SocketAddr,
        initialize: bool,
    ) -> Result<Option<LocalReadiness>, String> {
        let Some(id) = self.wait_for_daemon(address).await? else {
            return Ok(None);
        };
        let attached = self
            .saved_instance
            .as_ref()
            .is_some_and(|(saved, origin)| *saved == id && *origin == local_origin(address));
        if !initialize && self.saved_instance.is_some() && !attached {
            return Err(
                "The local Metheus Daemon instance has changed. Pair this desktop again.".into(),
            );
        }
        Ok(Some(LocalReadiness { attached }))
    }

    /// Checks the saved origin and instance ID before the client can send device credentials.
    pub(super) async fn verified_client(&self, id: Uuid, origin: &str) -> Result<Client, String> {
        let address = configured_address(self.root()?)?;
        if origin != local_origin(address) {
            return Err(UNVERIFIED.into());
        }
        let (client, instance) = self.verified_instance(address).await?;
        if instance.id != id {
            return Err(UNVERIFIED.into());
        }
        Ok(client)
    }

    async fn verified_instance(&self, address: SocketAddr) -> Result<(Client, Instance), String> {
        let client = local_client()?;
        match self.live_instance(address, &client, REQUEST_TIMEOUT).await? {
            HealthProbe::Ready(instance) => Ok((client, instance)),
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
        let health: Health = read_json(response, UNVERIFIED)
            .await
            .map_err(|_| UNVERIFIED)?;
        let instance = self
            .root()?
            .open()
            .map_err(|error| format!("Could not load the local daemon instance: {error}"))?;
        if health.service != SERVICE
            || health.instance_id != instance.id
            || instance.config.listen_port != address.port()
        {
            return Err(UNVERIFIED.into());
        }
        Ok(HealthProbe::Ready(instance))
    }

    async fn pairing_code(&self, app_name: &str) -> Result<super::PairingRequest, String> {
        let address = configured_address(self.root()?)?;
        let origin = local_origin(address);
        let (client, instance) = self.verified_instance(address).await?;
        let input = serde_json::json!({"name": format!("{app_name} ({})", std::env::consts::OS)});
        #[derive(Deserialize)]
        struct Code {
            code: String,
        }
        let request = client
            .post(format!("{origin}/api/pairing/codes"))
            .bearer_auth(instance.token.as_str())
            .json(&input);
        let result: Code = request_json(
            request,
            "The local Agent Daemon refused to issue a pairing code.",
        )
        .await?;
        Ok(super::PairingRequest {
            code: result.code,
            service_url: origin,
            local_instance_id: Some(instance.id),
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
        let address = configured_address(self.root()?).map_err(|_| LOCAL_PAIRING_ORIGIN)?;
        if origin.scheme() != "http"
            || !matches!(origin.host_str(), Some("127.0.0.1" | "localhost"))
            || origin.port_or_known_default() != Some(address.port())
        {
            return Err(LOCAL_PAIRING_ORIGIN.into());
        }
        let origin = local_origin(address);
        let (client, instance) = self.verified_instance(address).await?;
        if expected_id.is_some_and(|id| id != instance.id) {
            return Err("The selected local Metheus Daemon instance changed while pairing.".into());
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
            local_instance_id: Some(instance.id),
        })
    }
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

fn configured_address(root: &Root) -> Result<SocketAddr, String> {
    let config = root
        .config()
        .map_err(|error| format!("Could not load the local daemon instance: {error}"))?;
    if config.listen_port == 0 {
        return Err(
            "Set a fixed listen_port in the local daemon's config.toml to attach from the desktop."
                .into(),
        );
    }
    Ok(address(&config))
}

pub(super) fn explicit_root(args: &[OsString]) -> Result<Option<PathBuf>, String> {
    let mut root = None;
    let mut args = args.iter();
    while let Some(argument) = args.next() {
        if argument == "--instance-root" {
            if root.is_some() {
                return Err("Specify --instance-root once.".into());
            }
            root = Some(PathBuf::from(
                args.next()
                    .ok_or("Supply an absolute path after --instance-root.")?,
            ));
        }
    }
    Ok(root)
}

fn daemon_binary() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("METHEUS_AGENT_DAEMON_BIN")
        .or_else(|| std::env::var_os("OMARCHY_BOT_AGENT_DAEMON_BIN"))
        .map(PathBuf::from)
    {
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
    read_json(response, refused).await
}

async fn read_json<T: DeserializeOwned>(
    mut response: Response,
    refused: &'static str,
) -> Result<T, String> {
    if !response.status().is_success() {
        return Err(refused.into());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| {
        if error.is_timeout() {
            NO_RESPONSE
        } else {
            INVALID_RESPONSE
        }
    })? {
        if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err(INVALID_RESPONSE.into());
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| INVALID_RESPONSE.into())
}

enum HealthProbe {
    Ready(Instance),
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
    let address = tauri::async_runtime::spawn_blocking(move || {
        app.state::<LocalDaemon>().start_if_needed(initialize)
    })
    .await
    .map_err(|_| "Local launch is unavailable.")??;
    let Some(address) = address else {
        return Ok(None);
    };
    state.readiness(address, initialize).await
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
