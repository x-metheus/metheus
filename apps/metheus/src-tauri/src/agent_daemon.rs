//! Local Agent Daemon startup and owner-authorized pairing.

use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::client::conn::http1;
use hyper::http::request::Builder;
use hyper::{header, Request, Response};
use hyper_util::rt::TokioIo;
use metheus_daemon_instance::{random_challenge, verify_health, Config, Health, Instance, Root};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use tauri::Manager;
use tokio::net::TcpStream;
use uuid::Uuid;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const NO_AUTOSTART: &str = "disable-autostart";
const UNVERIFIED: &str =
    "The listener did not prove ownership of the selected Metheus Daemon instance.";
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
            command.env("OMARCHY_AGENT_RECALL_BUNDLE_DIR", bundle);
            if std::env::var_os("OMARCHY_AGENT_RECALL_DOWNLOAD").is_none() {
                command.env("OMARCHY_AGENT_RECALL_DOWNLOAD", "1");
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
        for _ in 0..100 {
            if let Ok(stream) = TcpStream::connect(address).await {
                let (_, instance) = verified_connection(stream, address, self.root()?).await?;
                return Ok(Some(instance.id));
            }
            {
                let mut child = self
                    .child
                    .lock()
                    .map_err(|_| "Local launch is unavailable.")?;
                let Some(process) = child.as_mut() else {
                    return Ok(None);
                };
                if let Some(exit) = process.try_wait().map_err(|error| error.to_string())? {
                    *child = None;
                    return Err(format!(
                        "The local Agent Daemon exited before becoming ready ({exit})."
                    ));
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Err("The local Agent Daemon did not become ready.".into())
    }

    /// Returns the HTTP session that proved ownership of the saved local instance.
    pub(super) async fn connect_saved_listener(
        &self,
        id: Uuid,
        origin: &str,
    ) -> Result<Session, String> {
        let address = configured_address(self.root()?)?;
        if origin != local_origin(address) {
            return Err(UNVERIFIED.into());
        }
        let (session, instance) = self.connect_verified(address).await?;
        if instance.id != id {
            return Err(UNVERIFIED.into());
        }
        Ok(session)
    }

    async fn connect_verified(&self, address: SocketAddr) -> Result<(Session, Instance), String> {
        let stream = tokio::time::timeout(REQUEST_TIMEOUT, TcpStream::connect(address))
            .await
            .map_err(|_| UNVERIFIED)?
            .map_err(|_| UNVERIFIED)?;
        verified_connection(stream, address, self.root()?).await
    }

    async fn pairing_code(&self, app_name: &str) -> Result<super::PairingRequest, String> {
        let address = configured_address(self.root()?)?;
        let (mut session, instance) = self.connect_verified(address).await?;
        let input = serde_json::json!({"name": format!("{app_name} ({})", std::env::consts::OS)});
        #[derive(Deserialize)]
        struct Code {
            code: String,
        }
        // This session uses the same socket that proved ownership and never reconnects.
        let mut authorization =
            header::HeaderValue::from_str(&format!("Bearer {}", instance.token.as_str()))
                .map_err(|_| "The local instance has an invalid operator token.")?;
        authorization.set_sensitive(true);
        let request = Request::post("/api/pairing/codes")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, authorization);
        let result: Code = session
            .request(
                request,
                input.to_string().into(),
                "The local Agent Daemon refused to issue a pairing code.",
            )
            .await?;
        Ok(super::PairingRequest {
            code: result.code,
            service_url: local_origin(address),
            local_instance_id: Some(instance.id),
        })
    }

    /// Exchanges a manual or generated code on the socket that proved the selected instance.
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
        let (mut session, instance) = self.connect_verified(address).await?;
        if expected_id.is_some_and(|id| id != instance.id) {
            return Err("The selected local Metheus Daemon instance changed while pairing.".into());
        }
        #[derive(Deserialize)]
        struct Paired {
            token: String,
        }
        let request =
            Request::post("/api/pairing/exchange").header(header::CONTENT_TYPE, "application/json");
        let body = serde_json::json!({"code": code}).to_string().into();
        let paired: Paired = session
            .request(
                request,
                body,
                "The local Agent Daemon refused the pairing code. Check the code or ask for a new one.",
            )
            .await?;
        Ok(super::Connection {
            base_url: local_origin(address),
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

/// A single HTTP/1 connection to the local Agent Daemon.
pub(super) struct Session {
    sender: http1::SendRequest<Full<Bytes>>,
    address: SocketAddr,
}

impl Session {
    /// Sends a request without reconnecting, redirecting, or using a proxy.
    pub(super) async fn send(
        &mut self,
        request: Builder,
        body: Bytes,
    ) -> Result<Response<Incoming>, &'static str> {
        let request = request
            .header(header::HOST, self.address.to_string())
            .body(Full::new(body))
            .map_err(|_| "Could not build local daemon request.")?;
        self.sender
            .send_request(request)
            .await
            .map_err(|_| "Could not reach the local Agent Daemon.")
    }

    async fn request<T: DeserializeOwned>(
        &mut self,
        request: Builder,
        body: Bytes,
        refused: &'static str,
    ) -> Result<T, String> {
        tokio::time::timeout(REQUEST_TIMEOUT, async {
            let response = self.send(request, body).await?;
            if !response.status().is_success() {
                return Err(refused);
            }
            let body = Limited::new(response.into_body(), 16 * 1024)
                .collect()
                .await
                .map_err(|_| "The Agent Daemon sent an invalid response.")?
                .to_bytes();
            serde_json::from_slice(&body).map_err(|_| "The Agent Daemon sent an invalid response.")
        })
        .await
        .map_err(|_| "The local Agent Daemon did not respond.")?
        .map_err(Into::into)
    }
}

async fn verified_connection(
    stream: TcpStream,
    address: SocketAddr,
    root: &Root,
) -> Result<(Session, Instance), String> {
    let (sender, connection) = http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|_| UNVERIFIED)?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let mut session = Session { sender, address };
    let challenge = random_challenge().map_err(|error| error.to_string())?;
    let health: Health = session
        .request(
            Request::get(format!("/health?challenge={challenge}")),
            Bytes::new(),
            UNVERIFIED,
        )
        .await
        .map_err(|_| UNVERIFIED)?;
    let instance = root
        .open()
        .map_err(|error| format!("Could not load the local daemon instance: {error}"))?;
    if instance.config.listen_port != address.port()
        || !verify_health(&instance, &challenge, &health)
    {
        return Err(UNVERIFIED.into());
    }
    Ok((session, instance))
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
    let Some(id) = state.wait_for_daemon(address).await? else {
        return Ok(None);
    };
    let attached = state
        .saved_instance
        .as_ref()
        .is_some_and(|(saved, origin)| *saved == id && *origin == local_origin(address));
    if !initialize && state.saved_instance.is_some() && !attached {
        return Err(
            "The local Metheus Daemon instance has changed. Pair this desktop again.".into(),
        );
    }
    Ok(Some(LocalReadiness { attached }))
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
