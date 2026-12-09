//! Local Agent Daemon startup and owner-authorized pairing.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, ErrorKind, Read, Seek};
use std::net::{Ipv4Addr, SocketAddr};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use metheus_daemon_instance::{
    Config, DaemonHome, DaemonHomeError, Health, ManagedSessionIdentity, MANAGED_SESSION_PATH_ENV,
    MANAGED_SHUTDOWN_TOKEN_ENV, MANAGED_SHUTDOWN_TOKEN_HEADER, PROTOCOL_VERSION,
    PROTOCOL_VERSION_HEADER, SERVICE,
};
use metheus_protocol::ShellProblem::*;
use metheus_protocol::{ProblemBody, ProblemKind};
use reqwest::{Client, RequestBuilder, Response};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use tauri::Manager;
#[cfg(desktop)]
use tauri_plugin_autostart::ManagerExt as _;
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

use crate::http::{client_builder, https_client, read_bounded_into, ReadBoundedError};
use crate::shell_error::ShellError;

mod process_exit;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const READINESS_TIMEOUT: Duration = Duration::from_secs(10);
// The daemon has five seconds to drain after accepting the shutdown request.
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(6);
const SHUTDOWN_POLL_INTERVAL: Duration = Duration::from_millis(50);
const MAX_RESPONSE_BYTES: usize = 16 * 1024;
pub(super) const PROFILE_DIRECTORY: &str = "agent-daemon";
pub(super) const DAEMON_ONLY_ARG: &str = "--start-daemon-only";
const NO_AUTOSTART: &str = "disable-autostart";
const LIFECYCLE_MODE_FILE: &str = "lifecycle-mode.json";
const MANAGED_SESSION_FILE: &str = "managed-session.json";
const DAEMON_BINARY: &str = if cfg!(windows) {
    "metheus-agent-daemon.exe"
} else {
    "metheus-agent-daemon"
};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub(super) enum LocalLifecycleMode {
    Background,
    AppBound,
    Manual,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum EffectiveLifecycleMode {
    Configured(LocalLifecycleMode),
    Legacy,
}

impl EffectiveLifecycleMode {
    fn starts_with_app(self) -> bool {
        self != Self::Configured(LocalLifecycleMode::Manual)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LoginStartup {
    Enabled,
    Disabled,
}

pub(super) trait AutostartRegistrar {
    type Error: std::fmt::Display;

    fn update(&self, startup: LoginStartup) -> Result<(), Self::Error>;
}

#[cfg(desktop)]
impl AutostartRegistrar for tauri_plugin_autostart::AutoLaunchManager {
    type Error = tauri_plugin_autostart::Error;

    fn update(&self, startup: LoginStartup) -> Result<(), Self::Error> {
        match startup {
            LoginStartup::Enabled => self.enable(),
            LoginStartup::Disabled if self.is_enabled()? => self.disable(),
            LoginStartup::Disabled => Ok(()),
        }
    }
}

fn read_lifecycle_mode(directory: &Path) -> Result<EffectiveLifecycleMode, ShellError> {
    match fs::read(directory.join(LIFECYCLE_MODE_FILE)) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(EffectiveLifecycleMode::Configured)
            .map_err(lifecycle_failed),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(EffectiveLifecycleMode::Legacy),
        Err(error) => Err(lifecycle_failed(error)),
    }
}

pub(super) fn login_mode_enabled(directory: &Path) -> Result<bool, ShellError> {
    Ok(read_lifecycle_mode(directory)?
        == EffectiveLifecycleMode::Configured(LocalLifecycleMode::Background))
}

pub(super) fn lifecycle_failed(detail: impl std::fmt::Display) -> ShellError {
    ShellError::new(
        ShellLocalAutostartFailed,
        "Could not read or save the local Agent Daemon lifecycle mode",
    )
    .detail(detail)
}

fn login_autostart_failed(detail: impl std::fmt::Display) -> ShellError {
    ShellError::new(
        ShellLocalLoginAutostartFailed,
        "Could not update local Agent Daemon startup at sign-in",
    )
    .detail(detail)
}

pub(super) fn disable_login_startup(registrar: &impl AutostartRegistrar) -> Result<(), ShellError> {
    registrar
        .update(LoginStartup::Disabled)
        .map_err(login_autostart_failed)
}

fn unverified() -> ShellError {
    ShellError::new(
        ShellLocalDaemonUnverified,
        "Could not verify the local Agent Daemon",
    )
}

pub(super) fn launch_failed(detail: impl std::fmt::Display) -> ShellError {
    ShellError::new(
        ShellLocalDaemonStartFailed,
        "Could not start the local Agent Daemon",
    )
    .detail(detail)
}

#[derive(Clone, Copy)]
pub(super) enum ManagedStopScope {
    AppExit,
    Update,
}

impl ManagedStopScope {
    fn failed(self, detail: impl std::fmt::Display) -> ShellError {
        let (code, message) = match self {
            Self::AppExit => (
                ShellLocalDaemonShutdownFailed,
                "Could not shut down the local Agent Daemon",
            ),
            Self::Update => (
                ShellUpdateDaemonStopFailed,
                "Could not stop the Managed Agent Daemon for the update",
            ),
        };
        ShellError::new(code, message).detail(detail)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ManagedStopOutcome {
    Stopped,
    Stale,
    NotManaged,
    /// Compatibility path for app-bound exit with a daemon that does not report its PID.
    LegacyShutdownAccepted,
}

fn config_failed(error: &DaemonHomeError) -> ShellError {
    use std::error::Error as _;

    let problem = ShellError::new(
        ShellLocalDaemonConfigInvalid,
        "Could not load the local Agent Daemon configuration",
    );
    // A parse error can quote the configuration. Only forward an underlying OS error.
    match error
        .source()
        .and_then(|cause| cause.downcast_ref::<std::io::Error>())
    {
        Some(cause) => problem.detail(cause),
        None => problem.detail(error),
    }
}

pub(super) struct LocalDaemon {
    profile_directory: PathBuf,
    lifecycle: Mutex<()>,
    home: OnceLock<Result<DaemonHome, DaemonHomeError>>,
    recall_bundle: Option<PathBuf>,
    saved_instance: Mutex<Option<(Uuid, String)>>,
    onboarding_boot: Mutex<Option<Uuid>>,
    child: Mutex<Option<LocalChild>>,
    recovering: tokio::sync::Mutex<bool>,
}

struct LocalChild {
    process: Child,
    readiness: Option<File>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManagedSession {
    instance_id: Uuid,
    boot_id: Uuid,
    token: String,
    address: Option<SocketAddr>,
}

#[derive(Deserialize)]
struct ManagedProcess {
    #[serde(flatten)]
    identity: ManagedSessionIdentity,
    pid: Option<NonZeroU32>,
}

struct ActiveManagedDaemon {
    session: ManagedSession,
    client: Client,
    origin: String,
    process: ManagedProcess,
}

#[cfg(desktop)]
type ProcessExitCheck = Box<dyn FnMut() -> std::io::Result<bool> + Send>;

/// The authenticated daemon and its process watcher, pinned before update confirmation.
#[cfg(desktop)]
pub(super) struct ManagedUpdateStop {
    pub(super) mode: EffectiveLifecycleMode,
    active: ActiveManagedDaemon,
    watch: std::io::Result<Option<ProcessExitCheck>>,
}

enum ManagedDaemonProbe {
    Active(ActiveManagedDaemon),
    Stale,
    NotManaged,
}

impl ManagedSession {
    fn shutdown_token(&self) -> reqwest::header::HeaderValue {
        let mut token = reqwest::header::HeaderValue::from_str(&self.token)
            .expect("a validated base64url shutdown token is a valid header value");
        token.set_sensitive(true);
        token
    }

    async fn matches(&self, client: &Client, origin: &str, health: &Health) -> bool {
        matches!(
            self.active_process(client, origin, health).await,
            Ok(Some(_))
        )
    }

    async fn active_process(
        &self,
        client: &Client,
        origin: &str,
        health: &Health,
    ) -> Result<Option<ManagedProcess>, String> {
        use reqwest::StatusCode;

        if self.instance_id != health.instance_id {
            return Ok(None);
        }
        let response = client
            .get(format!("{origin}/internal/managed-session"))
            .header(MANAGED_SHUTDOWN_TOKEN_HEADER, self.shutdown_token())
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(|error| error.without_url().to_string())?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => {
                return Ok(None);
            }
            status => return Err(format!("Managed session probe returned {status}")),
        }
        let active: ManagedProcess =
            read_json_body(response)
                .await
                .map_err(|error| match error {
                    JsonResponseError::TimedOut => {
                        "Timed out reading the local Agent Daemon's managed session"
                    }
                    _ => "Could not read the local Agent Daemon's managed session",
                })?;
        Ok((active.identity.instance_id == self.instance_id
            && active.identity.boot_id == self.boot_id)
            .then_some(active))
    }
}

impl Drop for ManagedSession {
    fn drop(&mut self) {
        self.token.zeroize();
    }
}

impl LocalDaemon {
    pub(super) fn for_desktop(
        profile_directory: PathBuf,
        resource_directory: Option<PathBuf>,
        saved_instance: Option<(Uuid, String)>,
    ) -> Self {
        Self {
            profile_directory,
            lifecycle: Mutex::new(()),
            home: OnceLock::new(),
            recall_bundle: resource_directory.map(|directory| directory.join("recall-model")),
            saved_instance: Mutex::new(saved_instance),
            onboarding_boot: Mutex::new(None),
            child: Mutex::new(None),
            recovering: tokio::sync::Mutex::new(false),
        }
    }

    #[cfg(test)]
    pub(super) fn new(
        profile_directory: PathBuf,
        resource_directory: Option<PathBuf>,
        home: Result<DaemonHome, DaemonHomeError>,
        saved_instance: Option<(Uuid, String)>,
    ) -> Self {
        let mut daemon = Self::for_desktop(profile_directory, resource_directory, saved_instance);
        daemon.home = OnceLock::from(home);
        daemon
    }

    fn home(&self) -> Result<&DaemonHome, ShellError> {
        self.home
            .get_or_init(DaemonHome::default_home)
            .as_ref()
            .map_err(config_failed)
    }

    pub(super) async fn set_saved_instance(&self, connection: Option<&super::Connection>) {
        let mut recovering = self.recovering.lock().await;
        *self
            .saved_instance
            .lock()
            .expect("saved daemon identity lock poisoned") =
            connection.and_then(super::Connection::saved_local_instance);
        *self
            .onboarding_boot
            .lock()
            .expect("onboarding boot lock poisoned") = None;
        *recovering = false;
    }

    pub(super) fn origin(&self) -> String {
        if self
            .saved_instance
            .lock()
            .expect("saved daemon identity lock poisoned")
            .is_none()
        {
            return Self::default_origin();
        }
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

    fn read_managed_session(&self) -> Option<ManagedSession> {
        let path = self.profile_directory.join(MANAGED_SESSION_FILE);
        if !fs::symlink_metadata(&path).ok()?.is_file() {
            return None;
        }
        let reader = File::open(path).ok()?.take(1024);
        let session: ManagedSession = serde_json::from_reader(BufReader::new(reader)).ok()?;
        let mut decoded = Zeroizing::new([0; 32]);
        matches!(
            URL_SAFE_NO_PAD.decode_slice(&session.token, decoded.as_mut()),
            Ok(32)
        )
        .then_some(session)
    }

    pub(super) async fn info(&self) -> super::connection_ipc::LocalDaemonInfo {
        let paired = self
            .saved_instance
            .lock()
            .expect("saved daemon identity lock poisoned")
            .is_some();
        let (mode, problem) = match self.effective_lifecycle_mode() {
            Ok(EffectiveLifecycleMode::Configured(mode)) => (Some(mode), None),
            Ok(EffectiveLifecycleMode::Legacy) => (None, None),
            Err(error) => (None, Some(error)),
        };
        let managed = paired && self.attached_managed_instance().await.unwrap_or(false);
        super::connection_ipc::LocalDaemonInfo {
            base_url: self.origin(),
            problem,
            mode,
            paired,
            managed,
        }
    }

    pub(super) fn effective_lifecycle_mode(&self) -> Result<EffectiveLifecycleMode, ShellError> {
        let _guard = self.lifecycle.lock().expect("lifecycle lock poisoned");
        self.lifecycle_mode()
    }

    fn lifecycle_mode(&self) -> Result<EffectiveLifecycleMode, ShellError> {
        let persisted = read_lifecycle_mode(&self.profile_directory)?;
        let marker = self.profile_directory.join(NO_AUTOSTART);
        if !marker.try_exists().map_err(lifecycle_failed)? {
            return Ok(persisted);
        }
        let mode = match persisted {
            EffectiveLifecycleMode::Legacy => {
                self.write_lifecycle_mode(LocalLifecycleMode::Manual)?;
                EffectiveLifecycleMode::Configured(LocalLifecycleMode::Manual)
            }
            mode => mode,
        };
        self.remove_legacy_marker()?;
        Ok(mode)
    }

    fn write_lifecycle_mode(&self, mode: LocalLifecycleMode) -> Result<(), ShellError> {
        fs::create_dir_all(&self.profile_directory).map_err(lifecycle_failed)?;
        let file =
            tempfile::NamedTempFile::new_in(&self.profile_directory).map_err(lifecycle_failed)?;
        serde_json::to_writer(file.as_file(), &mode).map_err(lifecycle_failed)?;
        file.as_file().sync_all().map_err(lifecycle_failed)?;
        file.persist(self.profile_directory.join(LIFECYCLE_MODE_FILE))
            .map_err(|failure| lifecycle_failed(failure.error))?;
        Ok(())
    }

    fn remove_legacy_marker(&self) -> Result<(), ShellError> {
        match fs::remove_file(self.profile_directory.join(NO_AUTOSTART)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(lifecycle_failed(error)),
        }
    }

    pub(super) fn set_lifecycle_mode(
        &self,
        mode: LocalLifecycleMode,
        registrar: &impl AutostartRegistrar,
    ) -> Result<(), ShellError> {
        let _guard = self.lifecycle.lock().expect("lifecycle lock poisoned");
        // Commit the policy first so a stale login entry observes the new mode even if removal fails.
        self.write_lifecycle_mode(mode)?;
        self.remove_legacy_marker()?;
        let startup = match mode {
            LocalLifecycleMode::Background => LoginStartup::Enabled,
            LocalLifecycleMode::AppBound | LocalLifecycleMode::Manual => LoginStartup::Disabled,
        };
        registrar.update(startup).map_err(login_autostart_failed)
    }

    fn start_if_needed(
        &self,
        intent: LaunchIntent,
        mode: LaunchMode,
    ) -> Result<Option<SocketAddr>, ShellError> {
        let saved = match intent {
            LaunchIntent::Reconnect | LaunchIntent::Login => match self
                .saved_instance
                .lock()
                .expect("saved daemon identity lock poisoned")
                .clone()
            {
                Some(saved) => Some(saved),
                None => return Ok(None),
            },
            LaunchIntent::Pair => None,
        };
        if intent == LaunchIntent::Login && !login_mode_enabled(&self.profile_directory)? {
            return Ok(None);
        }
        let home = self.home()?;
        let address = configured_address(home)?;
        if let Some((saved_id, saved_origin)) = saved {
            if saved_origin != local_origin(address) {
                return Err(ShellError::new(
                    ShellLocalDaemonChanged,
                    "The local Agent Daemon address changed",
                ));
            }
            if home.instance_id().is_ok_and(|id| id != saved_id) {
                return Err(ShellError::new(
                    ShellLocalDaemonChanged,
                    "The local Agent Daemon identity changed",
                ));
            }
        }
        let mut child = self.child.lock().map_err(|_| {
            ShellError::new(
                ShellCommandFailed,
                "The local Agent Daemon launcher is unavailable",
            )
        })?;
        let _lifecycle = self.lifecycle.lock().expect("lifecycle lock poisoned");
        let allowed = match intent {
            LaunchIntent::Login => login_mode_enabled(&self.profile_directory)?,
            _ => self.lifecycle_mode()?.starts_with_app(),
        };
        if std::net::TcpStream::connect_timeout(&address, REQUEST_TIMEOUT).is_ok() {
            return Ok(Some(address));
        }
        if let Some(local) = child.as_mut() {
            if local.process.try_wait().map_err(launch_failed)?.is_none() {
                return Ok(Some(address));
            }
            *child = None;
        }
        if !allowed {
            return Ok(None);
        }
        *child = Some(self.spawn_child(daemon_binary(mode)?, mode == LaunchMode::Normal)?);
        Ok(Some(address))
    }

    fn spawn_child(
        &self,
        binary: PathBuf,
        capture_readiness: bool,
    ) -> Result<LocalChild, ShellError> {
        fs::create_dir_all(&self.profile_directory).map_err(launch_failed)?;
        let mut bytes = Zeroizing::new([0; 32]);
        SystemRandom::new()
            .fill(bytes.as_mut())
            .map_err(|_| launch_failed("System random source is unavailable"))?;
        let token = Zeroizing::new(URL_SAFE_NO_PAD.encode(bytes.as_ref()));
        let mut command = Self::command(binary);
        command
            .arg("--file-logs")
            .env(MANAGED_SHUTDOWN_TOKEN_ENV, token.as_str())
            .env(
                MANAGED_SESSION_PATH_ENV,
                self.profile_directory.join(MANAGED_SESSION_FILE),
            );
        // The daemon can finish startup after the desktop exits, so stdout must outlive a pipe reader.
        let readiness = if capture_readiness {
            let output = tempfile::NamedTempFile::new().map_err(launch_failed)?;
            let reader = output.reopen().map_err(launch_failed)?;
            command.stdout(output.into_file());
            Some(reader)
        } else {
            None
        };
        if let Some(bundle) = &self.recall_bundle {
            command.env("METHEUS_AGENT_RECALL_BUNDLE_DIR", bundle);
            if std::env::var_os("METHEUS_AGENT_RECALL_DOWNLOAD").is_none() {
                command.env("METHEUS_AGENT_RECALL_DOWNLOAD", "1");
            }
        }
        let process = command.spawn().map_err(launch_failed)?;
        tracing::info!(pid = process.id(), "Local Agent Daemon spawned");
        Ok(LocalChild { process, readiness })
    }

    fn command(binary: PathBuf) -> Command {
        let mut command = Command::new(binary);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        #[cfg(windows)]
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        command
    }

    fn replace_outdated_child(&self, address: SocketAddr) -> Result<bool, ShellError> {
        let mut child = self.child.lock().map_err(|_| {
            ShellError::new(
                ShellCommandFailed,
                "The local Agent Daemon launcher is unavailable",
            )
        })?;
        let Some(LocalChild {
            process,
            readiness: Some(output),
        }) = child.as_mut()
        else {
            return Ok(false);
        };

        // A home ID is shared with standalone launches. The child's output confirms where it listened.
        let expected = format!("LISTENING http://{address}");
        let deadline = Instant::now() + READINESS_TIMEOUT;
        let mut line = String::new();
        loop {
            if process.try_wait().map_err(launch_failed)?.is_some() {
                return Ok(false);
            }
            output.rewind().map_err(launch_failed)?;
            line.clear();
            BufReader::new((&mut *output).take(128))
                .read_line(&mut line)
                .map_err(launch_failed)?;
            if line.ends_with('\n') {
                if line.trim_end() != expected {
                    return Ok(false);
                }
                break;
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(50));
        }

        let _lifecycle = self.lifecycle.lock().expect("lifecycle lock poisoned");
        if !self.lifecycle_mode()?.starts_with_app() {
            return Ok(false);
        }
        let bundled = bundled_daemon_binary().ok_or_else(|| {
            ShellError::new(
                ShellLocalDaemonMissing,
                "The bundled Agent Daemon executable was not found",
            )
        })?;
        process
            .kill()
            .and_then(|()| process.wait())
            .map_err(launch_failed)?;
        *child = Some(self.spawn_child(bundled, false)?);
        Ok(true)
    }

    async fn wait_for_daemon(
        &self,
        address: SocketAddr,
        intent: LaunchIntent,
    ) -> Result<Option<Health>, ShellError> {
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
            if let HealthProbe::Ready(health) = probe {
                return Ok(Some(health));
            }
            if child_exit.is_none() {
                let mut child = self.child.lock().map_err(|_| {
                    ShellError::new(
                        ShellCommandFailed,
                        "The local Agent Daemon launcher is unavailable",
                    )
                })?;
                if let Some(process) = child.as_mut() {
                    // A standalone daemon may hold daemon.lock and still be initializing.
                    child_exit = process.process.try_wait().map_err(launch_failed)?;
                } else if intent != LaunchIntent::Login {
                    return match probe {
                        HealthProbe::NotListening => Ok(None),
                        _ => Err(unverified()),
                    };
                }
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            tokio::time::sleep(remaining.min(Duration::from_millis(50))).await;
        }
        if let Some(exit) = child_exit {
            return Err(ShellError::new(
                ShellLocalDaemonStartFailed,
                "The local Agent Daemon exited before becoming ready",
            )
            .detail(exit));
        }
        Err(ShellError::new(
            ShellLocalDaemonStartFailed,
            "The local Agent Daemon did not become ready",
        ))
    }

    async fn readiness(
        &self,
        address: SocketAddr,
        intent: LaunchIntent,
    ) -> Result<Option<LocalReadiness>, ShellError> {
        let Some(health) = self.wait_for_daemon(address, intent).await? else {
            return Ok(None);
        };
        let attached = self
            .saved_instance
            .lock()
            .expect("saved daemon identity lock poisoned")
            .as_ref()
            .is_some_and(|(saved, origin)| {
                *saved == health.instance_id && *origin == local_origin(address)
            });
        if intent != LaunchIntent::Pair && !attached {
            return Err(ShellError::new(
                ShellLocalDaemonChanged,
                "The local Agent Daemon identity changed",
            ));
        }
        let managed_boot = if let Some(session) = self.read_managed_session() {
            session
                .matches(&local_client()?, &local_origin(address), &health)
                .await
                .then_some(session.boot_id)
        } else {
            None
        };
        if intent == LaunchIntent::Pair {
            *self
                .onboarding_boot
                .lock()
                .expect("onboarding boot lock poisoned") = managed_boot;
        }
        Ok(Some(LocalReadiness {
            attached,
            managed: managed_boot.is_some(),
            protocol_version: (health.protocol_version != PROTOCOL_VERSION)
                .then_some(health.protocol_version),
        }))
    }

    pub(super) async fn shutdown_on_exit(&self) -> Result<(), ShellError> {
        if self.effective_lifecycle_mode()?
            != EffectiveLifecycleMode::Configured(LocalLifecycleMode::AppBound)
        {
            return Ok(());
        }
        self.stop_managed_daemon(ManagedStopScope::AppExit)
            .await
            .map(|_| ())
    }

    #[cfg(desktop)]
    pub(super) async fn prepare_update_stop(
        &self,
    ) -> Result<Option<ManagedUpdateStop>, ShellError> {
        self.prepare_update_stop_with(process_exit::watch).await
    }

    #[cfg(desktop)]
    async fn prepare_update_stop_with<F>(
        &self,
        watch: impl FnOnce(NonZeroU32) -> std::io::Result<F>,
    ) -> Result<Option<ManagedUpdateStop>, ShellError>
    where
        F: FnMut() -> std::io::Result<bool> + Send + 'static,
    {
        let ManagedDaemonProbe::Active(active) =
            self.probe_managed_daemon(ManagedStopScope::Update).await?
        else {
            return Ok(None);
        };
        let mode = self.effective_lifecycle_mode()?;
        let watch = active
            .process
            .pid
            .map(|pid| watch(pid).map(|check| Box::new(check) as ProcessExitCheck))
            .transpose();
        Ok(Some(ManagedUpdateStop {
            mode,
            active,
            watch,
        }))
    }

    #[cfg(desktop)]
    pub(super) async fn stop_confirmed_update_daemon(
        &self,
        target: ManagedUpdateStop,
    ) -> Result<ManagedStopOutcome, ShellError> {
        let scope = ManagedStopScope::Update;
        let mut exited = target.watch.map_err(|error| scope.failed(error))?;
        if let Some(check) = &mut exited {
            if check().map_err(|error| scope.failed(error))? {
                return Ok(ManagedStopOutcome::Stale);
            }
        }
        self.stop_active_managed_daemon(scope, target.active, exited)
            .await
    }

    /// Restore a daemon stopped by the update, including on an explicit Start in manual mode.
    #[cfg(desktop)]
    pub(super) fn restore_after_update(&self) -> Result<(), ShellError> {
        {
            let mut child = self.child.lock().expect("local daemon child lock poisoned");
            if let Some(local) = child.as_mut() {
                if local.process.try_wait().map_err(launch_failed)?.is_none() {
                    return Ok(());
                }
            }
        }
        // A sign-in launch or an earlier desktop process may already own this home.
        // The caller holds the install lock and the child acquires the home lock on startup.
        match self.home()?.clone().lock() {
            Ok(home) => drop(home),
            Err(error) if error.code() == "daemon_already_running" => return Ok(()),
            Err(error) => return Err(launch_failed(error)),
        }
        let process = self.spawn_child(daemon_binary(LaunchMode::Recover)?, false)?;
        *self.child.lock().expect("local daemon child lock poisoned") = Some(process);
        Ok(())
    }

    /// Interactive startup may proceed with a record left by a previous desktop process.
    #[cfg(desktop)]
    pub(super) fn lock_interactive_launch(
        &self,
    ) -> Result<Option<crate::install_record::InstallLock>, ShellError> {
        let directory = self
            .profile_directory
            .parent()
            .expect("daemon profile is inside app local data");
        crate::install_record::try_lock(directory).map_err(launch_failed)
    }

    /// Stops the authenticated local boot and waits for its OS process to exit.
    ///
    /// App-bound exit uses session cleanup for legacy daemons that omit the PID.
    ///
    /// # Errors
    /// Returns a coded error if shutdown is refused or the required confirmation fails.
    pub(super) async fn stop_managed_daemon(
        &self,
        scope: ManagedStopScope,
    ) -> Result<ManagedStopOutcome, ShellError> {
        self.stop_managed_daemon_with(scope, process_exit::watch)
            .await
    }

    async fn stop_managed_daemon_with<F>(
        &self,
        scope: ManagedStopScope,
        watch: impl FnOnce(NonZeroU32) -> std::io::Result<F>,
    ) -> Result<ManagedStopOutcome, ShellError>
    where
        F: FnMut() -> std::io::Result<bool>,
    {
        let active = match self.probe_managed_daemon(scope).await? {
            ManagedDaemonProbe::Active(active) => active,
            ManagedDaemonProbe::Stale => return Ok(ManagedStopOutcome::Stale),
            ManagedDaemonProbe::NotManaged => return Ok(ManagedStopOutcome::NotManaged),
        };
        // Attach before sending shutdown, while the PID still belongs to this boot.
        let exited = active
            .process
            .pid
            .map(watch)
            .transpose()
            .map_err(|error| scope.failed(error))?;
        self.stop_active_managed_daemon(scope, active, exited).await
    }

    async fn stop_active_managed_daemon(
        &self,
        scope: ManagedStopScope,
        active: ActiveManagedDaemon,
        exited: Option<impl FnMut() -> std::io::Result<bool>>,
    ) -> Result<ManagedStopOutcome, ShellError> {
        let ActiveManagedDaemon {
            session,
            client,
            origin,
            ..
        } = active;
        if exited.is_none() && matches!(scope, ManagedStopScope::Update) {
            return Err(scope.failed("The Agent Daemon did not report a process ID"));
        }
        Self::request_managed_shutdown(scope, &session, &client, &origin).await?;
        if let Some(exited) = exited {
            Self::wait_for_managed_exit(scope, exited).await?;
            return Ok(ManagedStopOutcome::Stopped);
        }
        // Older daemons only report session cleanup. Preserve ordinary app exit for them.
        Self::wait_for_managed_exit(scope, || {
            Ok(!self
                .read_managed_session()
                .is_some_and(|active| active.boot_id == session.boot_id))
        })
        .await?;
        Ok(ManagedStopOutcome::LegacyShutdownAccepted)
    }

    async fn probe_managed_daemon(
        &self,
        scope: ManagedStopScope,
    ) -> Result<ManagedDaemonProbe, ShellError> {
        use ManagedDaemonProbe::{Active, NotManaged, Stale};

        let Some(session) = self.read_managed_session() else {
            return Ok(NotManaged);
        };
        let address = match scope {
            ManagedStopScope::AppExit => self.app_bound_shutdown_address(&session)?,
            ManagedStopScope::Update => session
                .address
                .or_else(|| self.legacy_shutdown_address(&session)),
        };
        let Some(address) =
            address.filter(|address| address.ip().is_loopback() && address.port() != 0)
        else {
            return Ok(NotManaged);
        };
        let client = local_client().map_err(|error| match scope {
            ManagedStopScope::AppExit => error,
            ManagedStopScope::Update => scope.failed(error),
        })?;
        let origin = local_origin(address);
        let probe = match scope {
            ManagedStopScope::AppExit => {
                self.live_instance(address, &client, REQUEST_TIMEOUT)
                    .await?
            }
            ManagedStopScope::Update => match probe_health(&client, &origin, REQUEST_TIMEOUT).await
            {
                Ok(probe) => probe,
                Err(_) => return Ok(NotManaged),
            },
        };
        let health = match probe {
            HealthProbe::Ready(health) => health,
            HealthProbe::NotListening => return Ok(Stale),
            HealthProbe::TimedOut if matches!(scope, ManagedStopScope::Update) => {
                return Err(scope.failed("Timed out probing the local Agent Daemon"));
            }
            HealthProbe::TimedOut => return Ok(NotManaged),
        };
        let process = match session.active_process(&client, &origin, &health).await {
            Ok(Some(process)) => process,
            Err(error) if matches!(scope, ManagedStopScope::Update) => {
                return Err(scope.failed(error));
            }
            Ok(None) | Err(_) => return Ok(NotManaged),
        };
        Ok(Active(ActiveManagedDaemon {
            session,
            client,
            origin,
            process,
        }))
    }

    fn app_bound_shutdown_address(
        &self,
        session: &ManagedSession,
    ) -> Result<Option<SocketAddr>, ShellError> {
        let saved = self
            .saved_instance
            .lock()
            .expect("saved daemon identity lock poisoned")
            .clone();
        let owns_session = match &saved {
            Some((id, _)) => *id == session.instance_id,
            None => {
                *self
                    .onboarding_boot
                    .lock()
                    .expect("onboarding boot lock poisoned")
                    == Some(session.boot_id)
            }
        };
        if !owns_session {
            return Ok(None);
        }
        let Ok(home) = self.home() else {
            return Ok(None);
        };
        if home.instance_id().ok() != Some(session.instance_id) {
            return Ok(None);
        }
        let address = configured_address(home)?;
        if saved.is_some_and(|(_, origin)| origin != local_origin(address)) {
            return Ok(None);
        }
        Ok(Some(address))
    }

    fn legacy_shutdown_address(&self, session: &ManagedSession) -> Option<SocketAddr> {
        let saved = self
            .saved_instance
            .lock()
            .expect("saved daemon identity lock poisoned");
        let (id, origin) = saved.as_ref()?;
        if *id != session.instance_id {
            return None;
        }
        let url = url::Url::parse(origin).ok()?;
        let ip = match url.host()? {
            url::Host::Ipv4(ip) => ip.into(),
            url::Host::Ipv6(ip) => ip.into(),
            url::Host::Domain(_) => return None,
        };
        (url.scheme() == "http").then_some(SocketAddr::new(ip, url.port_or_known_default()?))
    }

    async fn request_managed_shutdown(
        scope: ManagedStopScope,
        session: &ManagedSession,
        client: &Client,
        origin: &str,
    ) -> Result<(), ShellError> {
        let status = client
            .post(format!("{origin}/internal/shutdown"))
            .header(MANAGED_SHUTDOWN_TOKEN_HEADER, session.shutdown_token())
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(|error| scope.failed(error.without_url()))?
            .status();
        if status != reqwest::StatusCode::ACCEPTED {
            return Err(scope.failed(status));
        }
        Ok(())
    }

    async fn wait_for_managed_exit(
        scope: ManagedStopScope,
        mut exited: impl FnMut() -> std::io::Result<bool>,
    ) -> Result<(), ShellError> {
        tokio::time::timeout(SHUTDOWN_DRAIN_TIMEOUT, async {
            while !exited()? {
                tokio::time::sleep(SHUTDOWN_POLL_INTERVAL).await;
            }
            Ok::<(), std::io::Error>(())
        })
        .await
        .map_err(|error| scope.failed(error))?
        .map_err(|error| scope.failed(error))
    }

    async fn attached_managed_instance(&self) -> Result<bool, ShellError> {
        let Some(session) = self.read_managed_session() else {
            return Ok(false);
        };
        let saved = self
            .saved_instance
            .lock()
            .expect("saved daemon identity lock poisoned")
            .clone();
        let Some((id, origin)) = saved else {
            return Ok(false);
        };
        let address = configured_address(self.home()?)?;
        if id != session.instance_id || origin != local_origin(address) {
            return Ok(false);
        }
        let client = local_client()?;
        match self
            .live_instance(address, &client, REQUEST_TIMEOUT)
            .await?
        {
            HealthProbe::Ready(health) => Ok(session.matches(&client, &origin, &health).await),
            _ => Ok(false),
        }
    }

    pub(super) async fn start_at_login(&self) -> Result<(), ShellError> {
        let intent = LaunchIntent::Login;
        let Some(address) = self.start_if_needed(intent, LaunchMode::Recover)? else {
            return Ok(());
        };
        let readiness = self
            .readiness(address, intent)
            .await?
            .ok_or_else(unverified)?;
        if let Some(version) = readiness.protocol_version {
            check_pairing_protocol(version, &local_origin(address))?;
        }
        Ok(())
    }

    /// Checks the saved origin and instance ID before the client can send device credentials.
    pub(super) async fn verified_client(
        &self,
        id: Uuid,
        origin: &str,
    ) -> Result<Client, ShellError> {
        let address = configured_address(self.home()?)?;
        if origin != local_origin(address) {
            return Err(unverified());
        }
        let (client, health) = self.verified_instance(address).await?;
        if health.instance_id != id || health.protocol_version != PROTOCOL_VERSION {
            return Err(unverified());
        }
        Ok(client)
    }

    /// Probe the configured loopback daemon and check its identity before reporting its protocol.
    pub(super) async fn probe_verified_protocol(
        &self,
        origin: &str,
        expected_id: Option<Uuid>,
    ) -> Result<(), ShellError> {
        let address = configured_address(self.home()?)?;
        if origin != local_origin(address) {
            return Err(unverified());
        }
        let (_, health) = self.verified_instance(address).await?;
        if expected_id.is_some_and(|id| id != health.instance_id) {
            return Err(unverified());
        }
        check_pairing_protocol(health.protocol_version, origin)
    }

    async fn verified_instance(&self, address: SocketAddr) -> Result<(Client, Health), ShellError> {
        let client = local_client()?;
        match self
            .live_instance(address, &client, REQUEST_TIMEOUT)
            .await?
        {
            HealthProbe::Ready(health) => Ok((client, health)),
            HealthProbe::NotListening | HealthProbe::TimedOut => Err(unverified()),
        }
    }

    async fn live_instance(
        &self,
        address: SocketAddr,
        client: &Client,
        timeout: Duration,
    ) -> Result<HealthProbe, ShellError> {
        if !address.ip().is_loopback() {
            return Err(unverified());
        }
        let probe = probe_health(client, &local_origin(address), timeout).await?;
        let HealthProbe::Ready(health) = probe else {
            return Ok(probe);
        };
        let home = self.home()?;
        let id = home
            .instance_id()
            .map_err(|error| unverified().detail(error))?;
        if health.instance_id != id || configured_address(home)? != address {
            return Err(unverified());
        }
        Ok(HealthProbe::Ready(health))
    }

    async fn pairing_code(
        &self,
        app_name: &str,
        expected_origin: Option<&str>,
    ) -> Result<super::PairingRequest, ShellError> {
        let home = self.home()?;
        let address = configured_address(home)?;
        let origin = local_origin(address);
        if expected_origin.is_some_and(|expected| expected != origin) {
            return Err(super::pairing_link_required());
        }
        let (client, health) = self.verified_instance(address).await?;
        check_pairing_protocol(health.protocol_version, &origin)?;
        let id = health.instance_id;
        let token = home.settings_token_for(id).map_err(|error| {
            ShellError::new(
                ShellPairingCodeUnavailable,
                "Could not read the verified local Agent Daemon settings token",
            )
            .detail(error)
        })?;
        let input = serde_json::json!({"name": format!("{app_name} ({})", std::env::consts::OS)});
        #[derive(Deserialize)]
        struct Code {
            code: String,
        }
        let request = client
            .post(format!("{origin}/api/pairing/codes"))
            .bearer_auth(token.as_str())
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .json(&input);
        let result: Code = request_json(
            request,
            ShellError::new(
                ShellPairingCodeUnavailable,
                "The local Agent Daemon refused to issue a pairing code",
            ),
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
    ) -> Result<super::Connection, ShellError> {
        let code = code.trim();
        validate_pairing_code(code)?;
        let origin = super::service_origin(origin)?;
        let address = configured_address(self.home()?)?;
        if origin.scheme() != "http"
            || !matches!(origin.host_str(), Some("127.0.0.1" | "localhost"))
            || origin.port_or_known_default() != Some(address.port())
        {
            return Err(ShellError::new(
                ShellDaemonAddressInvalid,
                "Address does not match the local Agent Daemon",
            )
            .field("baseUrl"));
        }
        let origin = local_origin(address);
        let (client, health) = self.verified_instance(address).await?;
        let id = health.instance_id;
        if expected_id.is_some_and(|expected| expected != id) {
            return Err(ShellError::new(
                ShellLocalDaemonChanged,
                "The local Agent Daemon changed while pairing",
            ));
        }
        check_pairing_protocol(health.protocol_version, &origin)?;
        #[derive(Deserialize)]
        struct Paired {
            token: String,
        }
        let request = client
            .post(format!("{origin}/api/pairing/exchange"))
            .json(&serde_json::json!({"code": code}));
        let paired: Paired = request_json(
            request,
            ShellError::new(
                ShellDaemonResponseInvalid,
                "The local Agent Daemon sent an invalid pairing response",
            ),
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

fn validate_pairing_code(code: &str) -> Result<(), ShellError> {
    if code.is_empty() || code.len() > 256 || code.chars().any(char::is_control) {
        return Err(ShellError::new(ShellPairingCodeInvalid, "Invalid pairing code").field("code"));
    }
    Ok(())
}

pub(super) async fn exchange_remote_pairing_code(
    origin: &url::Url,
    code: &str,
) -> Result<super::Connection, ShellError> {
    if origin.scheme() != "https" {
        return Err(
            ShellError::new(ShellDaemonAddressInvalid, "Remote pairing requires HTTPS")
                .field("baseUrl"),
        );
    }
    let code = code.trim();
    validate_pairing_code(code)?;
    let client = https_client(Duration::from_secs(5)).map_err(|error| {
        ShellError::new(
            ShellDaemonUnreachable,
            "Could not create the remote pairing client",
        )
        .detail(error)
    })?;
    exchange_remote_code(&client, origin.origin().ascii_serialization(), code).await
}

async fn exchange_remote_code(
    client: &Client,
    base_url: String,
    code: &str,
) -> Result<super::Connection, ShellError> {
    probe_remote_protocol(client, &base_url, REQUEST_TIMEOUT).await?;

    // The pairing API only receives the verifier, even when the pairing code came from the WebView.
    let mut bytes = Zeroizing::new([0; 32]);
    SystemRandom::new().fill(bytes.as_mut()).map_err(|_| {
        ShellError::new(
            ShellCommandFailed,
            "Could not create a native device credential",
        )
    })?;
    let native_credential = URL_SAFE_NO_PAD.encode(bytes.as_ref());
    let digest = ring::digest::digest(&ring::digest::SHA256, native_credential.as_bytes());
    let response = client
        .post(format!("{base_url}/api/pairing/exchange"))
        .timeout(Duration::from_secs(10))
        .json(&serde_json::json!({"code": code, "nativeCredentialDigest": digest.as_ref()}))
        .send()
        .await
        .map_err(daemon_request_error)?;
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Paired {
        token: String,
        #[serde(default)]
        native_credential_enrolled: bool,
    }
    let paired: Paired = read_pairing_json(response)
        .await
        .map_err(|error| match error {
            JsonResponseError::Daemon(problem) => ShellError::Problem(problem),
            JsonResponseError::TimedOut => ShellError::new(
                ShellDaemonUnreachable,
                "The remote Agent Daemon pairing response timed out",
            ),
            JsonResponseError::Refused | JsonResponseError::Invalid => ShellError::new(
                ShellDaemonResponseInvalid,
                "Invalid remote Agent Daemon pairing response",
            ),
        })?;
    Ok(super::Connection {
        base_url,
        token: paired.token,
        local_instance_id: None,
        native_credential: paired
            .native_credential_enrolled
            .then_some(native_credential),
    })
}

/// Read the frozen, credential-free HTTPS health contract with the native TLS client.
pub(super) async fn probe_remote_protocol(
    client: &Client,
    base_url: &str,
    timeout: Duration,
) -> Result<(), ShellError> {
    let response = client
        .get(format!("{base_url}/health"))
        .timeout(timeout)
        .send()
        .await
        .map_err(daemon_request_error)?;
    let invalid_health = || {
        ShellError::new(
            ShellDaemonResponseInvalid,
            "Could not read the Agent Daemon health response",
        )
    };
    let health: serde_json::Value = read_json(response).await.map_err(|error| match error {
        JsonResponseError::Daemon(problem) => ShellError::Problem(problem),
        JsonResponseError::TimedOut => ShellError::new(
            ShellDaemonUnreachable,
            "The remote Agent Daemon health response timed out",
        ),
        JsonResponseError::Refused | JsonResponseError::Invalid => invalid_health(),
    })?;
    if health.get("service").and_then(serde_json::Value::as_str) != Some(SERVICE) {
        return Err(ShellError::new(
            ShellDaemonResponseInvalid,
            "This address did not respond as an Agent Daemon",
        )
        .field("baseUrl"));
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ProtocolHealth {
        #[serde(default)]
        protocol_version: u32,
    }
    let health: ProtocolHealth = serde_json::from_value(health).map_err(|_| invalid_health())?;
    check_pairing_protocol(health.protocol_version, base_url)
}

pub(super) fn daemon_request_error(error: reqwest::Error) -> ShellError {
    let mut source = std::error::Error::source(&error);
    while let Some(cause) = source {
        if matches!(
            cause.downcast_ref::<rustls::Error>(),
            Some(rustls::Error::InvalidCertificate(_))
        ) {
            return ShellError::new(
                ShellDaemonCertificateUntrusted,
                "The Agent Daemon certificate is not trusted",
            )
            .detail(cause);
        }
        // io::Error::source can skip the wrapped rustls error by calling its source().
        source = match cause
            .downcast_ref::<std::io::Error>()
            .and_then(std::io::Error::get_ref)
        {
            Some(inner) => Some(inner),
            None => cause.source(),
        };
    }
    ShellError::new(ShellDaemonUnreachable, "Could not reach the Agent Daemon")
        .detail(error.without_url())
}

fn address(config: &Config) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, config.listen_port))
}

fn local_origin(address: SocketAddr) -> String {
    if address.port() == 80 && address.is_ipv4() {
        format!("http://{}", address.ip())
    } else {
        format!("http://{address}")
    }
}

fn configured_address(home: &DaemonHome) -> Result<SocketAddr, ShellError> {
    let config = home.config().map_err(|error| config_failed(&error))?;
    if config.listen_port == 0 {
        return Err(ShellError::new(
            ShellLocalDaemonPortRequired,
            "A fixed listen port is required for local attachment",
        ));
    }
    Ok(address(&config))
}

fn bundled_daemon_binary() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .map(|path| path.with_file_name(DAEMON_BINARY))
        .filter(|path| path.is_file())
}

fn daemon_binary(mode: LaunchMode) -> Result<PathBuf, ShellError> {
    let mut bundled = bundled_daemon_binary();
    if mode != LaunchMode::Normal {
        if let Some(path) = bundled.take() {
            return Ok(path);
        }
    }
    if let Some(path) = std::env::var_os("METHEUS_AGENT_DAEMON_BIN").map(PathBuf::from) {
        if path.is_absolute() && path.is_file() {
            return Ok(path);
        }
        return Err(ShellError::new(
            ShellLocalDaemonMissing,
            "METHEUS_AGENT_DAEMON_BIN must point to an installed Agent Daemon executable",
        ));
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    bundled
        .into_iter()
        .chain(
            std::env::split_paths(&path)
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join(DAEMON_BINARY)),
        )
        .find(|path| path.is_file())
        .ok_or_else(|| {
            ShellError::new(
                ShellLocalDaemonMissing,
                "No installed Agent Daemon executable was found",
            )
        })
}

fn local_client() -> Result<Client, ShellError> {
    client_builder(rustls::RootCertStore::empty())
        .map_err(launch_failed)?
        .connect_timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(launch_failed)
}

pub(super) async fn supports_protocol(client: &Client, origin: &str) -> bool {
    matches!(
        probe_health(client, origin, REQUEST_TIMEOUT).await,
        Ok(HealthProbe::Ready(health)) if health.protocol_version == PROTOCOL_VERSION
    )
}

async fn probe_health(
    client: &Client,
    origin: &str,
    timeout: Duration,
) -> Result<HealthProbe, ShellError> {
    let response = match client
        .get(format!("{origin}/health"))
        .timeout(timeout)
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) if error.is_timeout() => return Ok(HealthProbe::TimedOut),
        Err(error) if error.is_connect() => return Ok(HealthProbe::NotListening),
        Err(error) => return Err(unverified().detail(error.without_url())),
    };
    match read_json::<Health>(response).await {
        Ok(health) if health.service == SERVICE => Ok(HealthProbe::Ready(health)),
        Err(JsonResponseError::TimedOut) => Ok(HealthProbe::TimedOut),
        _ => Err(unverified()),
    }
}

fn check_pairing_protocol(version: u32, origin: &str) -> Result<(), ShellError> {
    if version == PROTOCOL_VERSION {
        return Ok(());
    }
    Err(ShellError::protocol_mismatch(version, origin.into()))
}

async fn request_json<T: DeserializeOwned>(
    request: RequestBuilder,
    refused: ShellError,
) -> Result<T, ShellError> {
    let response = request
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .map_err(|error| {
            ShellError::new(
                ShellDaemonUnreachable,
                "Could not reach the local Agent Daemon",
            )
            .detail(error.without_url())
        })?;
    read_pairing_json(response)
        .await
        .map_err(|error| match error {
            JsonResponseError::Daemon(problem) => ShellError::Problem(problem),
            JsonResponseError::Refused => refused,
            JsonResponseError::TimedOut => ShellError::new(
                ShellDaemonUnreachable,
                "The local Agent Daemon did not respond",
            ),
            JsonResponseError::Invalid => ShellError::new(
                ShellDaemonResponseInvalid,
                "The local Agent Daemon sent an invalid response",
            ),
        })
}

enum JsonResponseError {
    Daemon(ProblemBody),
    Refused,
    TimedOut,
    Invalid,
}

async fn read_pairing_json<T: DeserializeOwned>(
    response: Response,
) -> Result<T, JsonResponseError> {
    if response.status().is_success() {
        return read_json_body(response).await;
    }
    match read_json_body::<ProblemBody>(response).await {
        Ok(problem) if matches!(problem.problem, ProblemKind::Daemon(_)) => {
            Err(JsonResponseError::Daemon(problem))
        }
        Err(JsonResponseError::TimedOut) => Err(JsonResponseError::TimedOut),
        _ => Err(JsonResponseError::Refused),
    }
}

async fn read_json<T: DeserializeOwned>(response: Response) -> Result<T, JsonResponseError> {
    if !response.status().is_success() {
        return Err(JsonResponseError::Refused);
    }
    read_json_body(response).await
}

async fn read_json_body<T: DeserializeOwned>(
    mut response: Response,
) -> Result<T, JsonResponseError> {
    let mut body = Vec::new();
    read_bounded_into(&mut response, &mut body, MAX_RESPONSE_BYTES)
        .await
        .map_err(|error| match error {
            ReadBoundedError::Transport(error) if error.is_timeout() => JsonResponseError::TimedOut,
            ReadBoundedError::Transport(_) | ReadBoundedError::TooLarge => {
                JsonResponseError::Invalid
            }
        })?;
    serde_json::from_slice(&body).map_err(|_| JsonResponseError::Invalid)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LaunchIntent {
    Reconnect,
    Pair,
    Login,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LaunchMode {
    Normal,
    Recover,
    Retry,
}

enum HealthProbe {
    Ready(Health),
    NotListening,
    TimedOut,
}

#[derive(Debug, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(super) struct LocalReadiness {
    attached: bool,
    managed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    protocol_version: Option<u32>,
}

#[tauri::command]
#[specta::specta]
pub(super) async fn ensure_local_daemon(
    webview: tauri::Webview,
    app: tauri::AppHandle,
    state: tauri::State<'_, LocalDaemon>,
    initialize: bool,
    retry: Option<bool>,
    connection_generation: super::ConnectionGeneration,
) -> Result<Option<LocalReadiness>, ShellError> {
    super::daemon_proxy::require_main(&webview)?;
    let shell = webview.state::<super::ShellState>();
    let (mut commit, _proxy) = shell
        .lock_generation(&app.state::<super::CurrentProxy>(), connection_generation)
        .await?;
    #[cfg(desktop)]
    let Some(_launch) = state.lock_interactive_launch()?
    else {
        return Ok(None);
    };
    commit.set_local_daemon_managed(false);
    let intent = if initialize {
        LaunchIntent::Pair
    } else {
        LaunchIntent::Reconnect
    };
    let mut recovering = state.recovering.lock().await;
    let was_recovering = std::mem::take(&mut *recovering);
    let mode = if retry.unwrap_or(false) {
        LaunchMode::Retry
    } else if was_recovering {
        LaunchMode::Recover
    } else {
        LaunchMode::Normal
    };
    let launcher = app.clone();
    let address = tauri::async_runtime::spawn_blocking(move || {
        launcher
            .state::<LocalDaemon>()
            .start_if_needed(intent, mode)
    })
    .await
    .map_err(|_| {
        ShellError::new(
            ShellCommandFailed,
            "The local Agent Daemon launcher is unavailable",
        )
    })??;
    let Some(address) = address else {
        return Ok(None);
    };
    let Some(mut readiness) = state.readiness(address, intent).await? else {
        return Ok(None);
    };
    if readiness
        .protocol_version
        .is_some_and(|version| version < PROTOCOL_VERSION)
    {
        let replacement = tauri::async_runtime::spawn_blocking(move || {
            app.state::<LocalDaemon>().replace_outdated_child(address)
        })
        .await;
        match replacement {
            Ok(Ok(true)) => match state.readiness(address, intent).await {
                Ok(Some(ready)) => readiness = ready,
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(%error, "Replacement Agent Daemon did not become ready")
                }
            },
            Ok(Ok(false)) => {}
            Ok(Err(error)) => tracing::warn!(%error, "Could not replace the outdated Agent Daemon"),
            Err(error) => tracing::warn!(%error, "Could not run Agent Daemon recovery"),
        }
    }
    *recovering = readiness
        .protocol_version
        .is_some_and(|version| version < PROTOCOL_VERSION);
    commit.set_local_daemon_managed(readiness.attached && readiness.managed);
    Ok(Some(readiness))
}

#[cfg(desktop)]
#[tauri::command]
#[specta::specta]
pub(super) async fn set_local_daemon_mode(
    webview: tauri::Webview,
    app: tauri::AppHandle,
    state: tauri::State<'_, LocalDaemon>,
    mode: LocalLifecycleMode,
    connection_generation: super::ConnectionGeneration,
) -> Result<(), ShellError> {
    super::daemon_proxy::require_main(&webview)?;
    let shell = app.state::<super::ShellState>();
    let (mut commit, proxy) = shell
        .lock_generation(&app.state::<super::CurrentProxy>(), connection_generation)
        .await?;
    if proxy
        .connection
        .as_ref()
        .is_some_and(|connection| connection.local_instance_id.is_none())
    {
        return Err(super::pairing_link_required());
    }
    let result = state.set_lifecycle_mode(mode, &*app.autolaunch());
    // The mode file may have been saved even if updating login startup failed.
    if let Ok(EffectiveLifecycleMode::Configured(effective)) =
        read_lifecycle_mode(&state.profile_directory)
    {
        commit.set_local_daemon_mode(effective);
    }
    result
}

#[tauri::command]
#[specta::specta]
pub(super) async fn local_daemon_pairing_code(
    webview: tauri::Webview,
    app: tauri::AppHandle,
    state: tauri::State<'_, LocalDaemon>,
    shell: tauri::State<'_, super::ShellState>,
    connection_generation: super::ConnectionGeneration,
) -> Result<super::PairingRequest, ShellError> {
    super::daemon_proxy::require_main(&webview)?;
    let (_commit, proxy) = shell
        .lock_generation(&app.state::<super::CurrentProxy>(), connection_generation)
        .await?;
    if proxy
        .connection
        .as_ref()
        .is_some_and(|active| active.local_instance_id.is_none())
    {
        return Err(super::pairing_link_required());
    }
    let expected_origin = proxy
        .connection
        .as_ref()
        .map(|active| active.base_url.as_str());
    state
        .pairing_code(&app.package_info().name, expected_origin)
        .await
}

#[cfg(test)]
mod tests;
