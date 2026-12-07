#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agent_daemon;
mod application_menu;
mod attachments;
mod connection_ipc;
mod daemon_proxy;
mod desktop_tools;
mod logging;
mod mcp_oauth_callback;
mod notifications;
mod remote_images;
mod shell_error;

use agent_daemon::{AutostartRegistrar, LocalDaemon};
use connection_ipc::{BootstrapState, ConnectionChanged, ConnectionGeneration, ConnectionScope};
use daemon_proxy::{connection_changed, CurrentProxy, Proxy};
#[cfg(target_os = "linux")]
use gio::prelude::*;
use metheus_credential_redaction::Scrubber;
use metheus_protocol::ShellProblem::*;
use metheus_protocol::{ProblemBody, ProblemKind};
use serde::{Deserialize, Serialize};
use shell_error::ShellError;
use specta::Type;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{EventTarget, Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_opener::OpenerExt;
#[cfg(desktop)]
use tauri_plugin_updater::UpdaterExt;
use tauri_specta::Event;
use tokio::sync::Mutex;
use url::Url;
use zeroize::Zeroizing;

const KEYCHAIN_SERVICE: &str = "com.metheus.desktop";
const KEYCHAIN_USER: &str = "agent-daemon-connection";
const RESTART_EXIT_CODE: i32 = 75;

#[derive(Default)]
struct UpdateExit(AtomicBool);

impl UpdateExit {
    fn suppresses_shutdown(&self, code: i32) -> bool {
        code == RESTART_EXIT_CODE || self.0.load(Ordering::Acquire)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Connection {
    base_url: String,
    token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    local_instance_id: Option<uuid::Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    native_credential: Option<String>,
}

impl Connection {
    fn saved_local_instance(&self) -> Option<(uuid::Uuid, String)> {
        self.local_instance_id.map(|id| (id, self.base_url.clone()))
    }
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
struct PairingRequest {
    service_url: String,
    code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    local_instance_id: Option<uuid::Uuid>,
}

/// Signals that the WebView can consume a queued deep-link pairing request.
#[derive(Clone, Serialize, Type, Event)]
struct PairingRequestAvailable;

struct ShellState {
    // Hold this lock across every connection commit, from persistence through event emission.
    commit: Mutex<ConnectionState>,
}

struct ConnectionState {
    bootstrap: BootstrapState,
    pending_pairing: Option<PendingPairing>,
}

struct PairingLink {
    service_url: String,
    code: Zeroizing<String>,
}

struct PendingPairing {
    link: PairingLink,
    info: PendingPairingInfo,
}

#[derive(Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
struct PendingPairingInfo {
    id: uuid::Uuid,
    service_url: String,
    connection_generation: ConnectionGeneration,
    requires_confirmation: bool,
}

#[derive(Deserialize, Type, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum PairingDecision {
    Pair,
    ConfirmSwitch,
    Cancel,
}

#[derive(Clone, Copy)]
enum PairingSource {
    Manual,
    Link,
}

#[derive(Debug, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
enum ClearConnectionReason {
    Disconnect,
    Revoked,
}

impl ShellState {
    fn new(bootstrap: BootstrapState, incoming: Option<PairingLink>) -> Self {
        let mut state = ConnectionState {
            bootstrap,
            pending_pairing: None,
        };
        if let Some(link) = incoming {
            state.queue_pairing(link);
        }
        Self {
            commit: Mutex::new(state),
        }
    }
}

impl ConnectionState {
    fn queue_pairing(&mut self, link: PairingLink) {
        let info = PendingPairingInfo {
            id: uuid::Uuid::new_v4(),
            requires_confirmation: self
                .bootstrap
                .base_url
                .as_ref()
                .is_some_and(|active| active != &link.service_url),
            service_url: link.service_url.clone(),
            connection_generation: self.bootstrap.connection_generation,
        };
        self.pending_pairing = Some(PendingPairing { link, info });
    }

    fn decide_pairing(
        &mut self,
        id: uuid::Uuid,
        decision: PairingDecision,
    ) -> Result<Option<PendingPairing>, ShellError> {
        let pending = self
            .pending_pairing
            .as_ref()
            .filter(|pending| {
                pending.info.id == id
                    && pending.info.connection_generation == self.bootstrap.connection_generation
            })
            .ok_or_else(connection_changed)?;
        if decision == PairingDecision::Pair && pending.info.requires_confirmation {
            return Err(pairing_link_required());
        }
        let pending = self.pending_pairing.take();
        Ok(pending.filter(|_| decision != PairingDecision::Cancel))
    }

    fn authorize_manual_pairing(
        &self,
        generation: ConnectionGeneration,
        origin: &Url,
    ) -> Result<(), ShellError> {
        self.check_pairing_commit(generation, PairingSource::Manual)?;
        if self
            .bootstrap
            .base_url
            .as_ref()
            .is_some_and(|active| *active != origin.origin().ascii_serialization())
        {
            return Err(pairing_link_required());
        }
        Ok(())
    }

    fn check_pairing_commit(
        &self,
        generation: ConnectionGeneration,
        source: PairingSource,
    ) -> Result<(), ShellError> {
        if self.bootstrap.connection_generation != generation
            || (matches!(source, PairingSource::Manual)
                && self.bootstrap.base_url.is_none()
                && self.pending_pairing.is_some())
        {
            return Err(connection_changed());
        }
        Ok(())
    }
}

fn pairing_link_required() -> ShellError {
    ShellError::new(
        ShellPairingLinkRequired,
        "A confirmed pairing link is required to change the Agent Daemon",
    )
}

fn pairing_origin(value: &str) -> Result<Url, ShellError> {
    let mut url = service_origin(value)?;
    // The local pairing exchange connects to the verified IPv4 loopback address.
    if url.scheme() == "http" && url.host_str() == Some("localhost") {
        url.set_ip_host(std::net::Ipv4Addr::LOCALHOST.into())
            .expect("valid loopback host");
    }
    Ok(url)
}

fn service_origin(value: &str) -> Result<Url, ShellError> {
    let url = Url::parse(value).map_err(|error| {
        ShellError::new(ShellDaemonAddressInvalid, "Invalid Agent Daemon origin")
            .detail(error)
            .field("baseUrl")
    })?;
    let loopback = is_loopback_service(&url);
    if !(url.scheme() == "https" || (url.scheme() == "http" && loopback))
        || !url.username().is_empty() || url.password().is_some()
        || url.path() != "/" || url.query().is_some() || url.fragment().is_some()
    {
        return Err(ShellError::new(
            ShellDaemonAddressInvalid,
            "Agent Daemon origin is not allowed",
        )
        .field("baseUrl"));
    }
    Ok(url)
}
fn is_loopback_service(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(host)) => host == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

fn pairing_request(value: &str) -> Option<PairingLink> {
    let url = Url::parse(value).ok()?;
    if url.scheme() != "metheus" || url.host_str() != Some("pair")
        || !url.username().is_empty() || url.password().is_some() || url.port().is_some()
        || !matches!(url.path(), "" | "/") || url.fragment().is_some()
    {
        return None;
    }
    let mut service = None;
    let mut code = None;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "service" if service.is_none() => service = Some(value.into_owned()),
            "code" if code.is_none() => code = Some(value.into_owned()),
            _ => return None,
        }
    }
    let service = pairing_origin(&service?).ok()?;
    let code = code?;
    if code.is_empty() || code.len() > 256 || code.chars().any(char::is_control) {
        return None;
    }
    Some(PairingLink {
        service_url: service.origin().ascii_serialization(),
        code: Zeroizing::new(code),
    })
}

fn keychain_error(error: keyring::Error) -> ShellError {
    match error {
        keyring::Error::BadEncoding(_) => invalid_saved_connection().detail(error),
        _ => ShellError::new(ShellKeychainUnavailable, "Could not access the OS keychain")
            .detail(error),
    }
}

fn invalid_saved_connection() -> ShellError {
    ShellError::new(
        ShellSavedConnectionInvalid,
        "The saved Agent Daemon connection is invalid",
    )
}

fn keychain() -> Result<keyring::Entry, ShellError> {
    keyring::Entry::new(KEYCHAIN_SERVICE, KEYCHAIN_USER).map_err(keychain_error)
}

fn read_connection() -> Result<Option<Connection>, ShellError> {
    let secret = match keychain()?.get_password() {
        Ok(secret) => secret,
        Err(keyring::Error::NoEntry) => return Ok(None),
        Err(error) => return Err(keychain_error(error)),
    };
    decode_connection(&Zeroizing::new(secret)).map(Some)
}

fn decode_connection(secret: &str) -> Result<Connection, ShellError> {
    let mut connection: Connection =
        serde_json::from_str(secret).map_err(|_| invalid_saved_connection())?;
    let origin = service_origin(&connection.base_url).map_err(|_| invalid_saved_connection())?;
    if origin.scheme() == "https" {
        connection.local_instance_id = None;
    } else if connection.local_instance_id.is_none() {
        return Err(invalid_saved_connection());
    }
    if connection.token.is_empty() {
        return Err(invalid_saved_connection());
    }
    connection.base_url = origin.origin().ascii_serialization();
    Ok(connection)
}

#[tauri::command]
#[specta::specta]
async fn pair_local_connection(
    webview: tauri::Webview,
    app: tauri::AppHandle,
    base_url: String,
    code: String,
    local_instance_id: Option<uuid::Uuid>,
    connection_generation: ConnectionGeneration,
) -> Result<BootstrapState, ShellError> {
    daemon_proxy::require_main(&webview)?;
    let origin = pairing_origin(&base_url)?;
    let state = app.state::<ShellState>();
    state
        .commit
        .lock()
        .await
        .authorize_manual_pairing(connection_generation, &origin)?;
    let connection = app
        .state::<LocalDaemon>()
        .exchange_pairing_code(origin.as_str(), &code, local_instance_id)
        .await;
    save_connection(
        &app,
        &state,
        connection_generation,
        PairingSource::Manual,
        connection,
        &*app.autolaunch(),
        persist_connection,
    )
    .await
}

#[tauri::command]
#[specta::specta]
async fn pair_remote_connection(
    webview: tauri::Webview,
    app: tauri::AppHandle,
    state: tauri::State<'_, ShellState>,
    base_url: String,
    code: String,
    connection_generation: ConnectionGeneration,
) -> Result<BootstrapState, ShellError> {
    daemon_proxy::require_main(&webview)?;
    let origin = service_origin(&base_url)?;
    state
        .commit
        .lock()
        .await
        .authorize_manual_pairing(connection_generation, &origin)?;
    let connection = agent_daemon::exchange_remote_pairing_code(&origin, &code).await;
    save_connection(
        &app,
        &state,
        connection_generation,
        PairingSource::Manual,
        connection,
        &*app.autolaunch(),
        persist_connection,
    )
    .await
}

async fn keychain_task<T: Send + 'static>(
    task: impl FnOnce() -> Result<T, ShellError> + Send + 'static,
) -> Result<T, ShellError> {
    tauri::async_runtime::spawn_blocking(task)
        .await
        .map_err(|error| {
            ShellError::new(ShellKeychainUnavailable, "The OS keychain operation failed")
                .detail(error)
        })?
}

fn persist_connection(secret: Zeroizing<String>) -> Result<(), ShellError> {
    keychain()?.set_password(&secret).map_err(keychain_error)
}

async fn save_connection<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    state: &ShellState,
    generation: ConnectionGeneration,
    source: PairingSource,
    connection: Result<Connection, ShellError>,
    registrar: &impl AutostartRegistrar,
    persist: impl FnOnce(Zeroizing<String>) -> Result<(), ShellError> + Send + 'static,
) -> Result<BootstrapState, ShellError> {
    let mut state = state.commit.lock().await;
    state.check_pairing_commit(generation, source)?;
    let connection = connection?;
    if connection.token.is_empty() || connection.token.len() > 4096 {
        return Err(ShellError::new(
            ShellDaemonResponseInvalid,
            "Pairing returned an invalid device token",
        ));
    }
    let secret = Zeroizing::new(serde_json::to_string(&connection).map_err(|error| {
        ShellError::new(
            ShellCommandFailed,
            "Could not encode the Agent Daemon connection",
        )
        .detail(error)
    })?);
    keychain_task(move || persist(secret))
        .await
        .map_err(ShellError::pairing_save)?;
    let next_link = match source {
        PairingSource::Link => state.pending_pairing.take().map(|pending| pending.link),
        PairingSource::Manual => None,
    };
    let bootstrap = publish_connection(app, &mut state, Some(connection), None, registrar).await;
    if let Some(link) = next_link {
        state.queue_pairing(link);
        let _ = PairingRequestAvailable.emit_to(app, EventTarget::webview("main"));
    }
    Ok(bootstrap)
}

#[tauri::command]
#[specta::specta]
async fn clear_connection(
    webview: tauri::Webview,
    app: tauri::AppHandle,
    state: tauri::State<'_, ShellState>,
    reason: ClearConnectionReason,
    scope: ConnectionScope,
) -> Result<BootstrapState, ShellError> {
    daemon_proxy::require_main(&webview)?;
    let mut state = state.commit.lock().await;
    app.state::<CurrentProxy>()
        .get()
        .paired_connection(&scope)?;
    keychain_task(|| match keychain()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(keychain_error(error)),
    })
    .await?;
    let revoked_origin = match reason {
        ClearConnectionReason::Disconnect => None,
        ClearConnectionReason::Revoked => Some(scope.expected_origin),
    };
    Ok(publish_connection(&app, &mut state, None, revoked_origin, &*app.autolaunch()).await)
}

#[tauri::command]
#[specta::specta]
async fn retry_connection_load(
    webview: tauri::Webview,
    app: tauri::AppHandle,
    state: tauri::State<'_, ShellState>,
) -> Result<BootstrapState, ShellError> {
    daemon_proxy::require_main(&webview)?;
    let mut state = state.commit.lock().await;
    if state.bootstrap.connection_generation != ConnectionGeneration::INITIAL
        || !matches!(state.bootstrap.problem, Some(ShellError::Problem(_)))
        || state.bootstrap.revoked_origin.is_some()
    {
        return Ok(state.bootstrap.clone());
    }
    let connection = keychain_task(read_connection).await?;
    Ok(publish_connection(&app, &mut state, connection, None, &*app.autolaunch()).await)
}

#[tauri::command]
#[specta::specta]
async fn retry_disable_local_login_startup(
    webview: tauri::Webview,
    app: tauri::AppHandle,
    state: tauri::State<'_, ShellState>,
) -> Result<BootstrapState, ShellError> {
    daemon_proxy::require_main(&webview)?;
    let mut state = state.commit.lock().await;
    retry_login_startup_removal(&app, &mut state.bootstrap, &*app.autolaunch())
}

fn retry_login_startup_removal<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    bootstrap: &mut BootstrapState,
    registrar: &impl AutostartRegistrar,
) -> Result<BootstrapState, ShellError> {
    if matches!(
        bootstrap.problem,
        Some(ShellError::Problem(ProblemBody {
            problem: ProblemKind::Shell(ShellLocalLoginAutostartFailed),
            ..
        }))
    ) {
        agent_daemon::disable_login_startup(registrar)?;
        bootstrap.problem = None;
        let _ = ConnectionChanged(bootstrap.clone()).emit_to(app, EventTarget::webview("main"));
    }
    Ok(bootstrap.clone())
}

/// Called after the keychain operation succeeds, with the connection commit lock held.
async fn publish_connection<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    state: &mut ConnectionState,
    connection: Option<Connection>,
    revoked_origin: Option<String>,
    registrar: &impl AutostartRegistrar,
) -> BootstrapState {
    let proxies = app.state::<CurrentProxy>();
    proxies.get().retire();
    let tools = app.state::<desktop_tools::DesktopTools>();
    tools.stop().await;

    // Connection-dependent local lifecycle policy belongs here, while the old metadata
    // is still available and before any consumer can use the replacement connection.
    let daemon = app.state::<LocalDaemon>();
    let saved = connection
        .as_ref()
        .and_then(Connection::saved_local_instance);
    let login_problem = if connection.is_some() && saved.is_none() {
        agent_daemon::disable_login_startup(registrar).err()
    } else {
        None
    };
    daemon.set_saved_instance(saved).await;
    let local = daemon.info().await;
    state
        .bootstrap
        .replace_connection(connection.as_ref(), local, revoked_origin);
    if let Some(error) = login_problem {
        tracing::warn!(
            ?error,
            "Could not disable local Agent Daemon startup at sign-in"
        );
        state.bootstrap.problem = Some(error);
    }
    state.pending_pairing = None;
    store_revocation_notice(app, state.bootstrap.revoked_origin.clone()).await;

    proxies.replace(Proxy::new(
        connection.clone(),
        state.bootstrap.connection_generation,
    ));
    if let Some(connection) = connection {
        tools.start(app.clone(), connection);
    }
    let bootstrap = state.bootstrap.clone();
    let _ = ConnectionChanged(bootstrap.clone()).emit_to(app, EventTarget::webview("main"));
    bootstrap
}

async fn store_revocation_notice<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    revoked_origin: Option<String>,
) {
    let Ok(directory) = app.path().app_config_dir() else {
        return;
    };
    let result = tauri::async_runtime::spawn_blocking(move || {
        let path = directory.join("revoked-agent-daemon");
        if let Some(origin) = revoked_origin {
            std::fs::create_dir_all(&directory).and_then(|_| std::fs::write(path, origin))
        } else {
            match std::fs::remove_file(path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            }
        }
    })
    .await;
    if !matches!(result, Ok(Ok(()))) {
        tracing::warn!(
            error_code = "revoked_notice_write_failed",
            "Could not update the Agent Daemon revocation notice"
        );
    }
}

#[tauri::command]
#[specta::specta]
fn open_browser<R: tauri::Runtime>(app: tauri::AppHandle<R>, value: String) -> Result<(), ShellError> {
    let invalid = || ShellError::new(ShellBrowserUrlInvalid, "Invalid browser URL").field("value");
    let url = Url::parse(&value).map_err(|error| invalid().detail(error))?;
    if !matches!(url.scheme(), "https" | "http")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(invalid());
    }
    if url.query_pairs().any(|(key, _)| key == "access_token") {
        return Err(ShellError::new(
            ShellBrowserLinkAuthenticated,
            "Browser URL contains an access token",
        )
        .field("value"));
    }
    app.opener()
        .open_url(url.as_str(), None::<&str>)
        .map_err(|error| {
            let secrets = url
                .query_pairs()
                .map(|(_, value)| Zeroizing::new(value.into_owned()))
                .chain(url.fragment().map(|fragment| Zeroizing::new(fragment.to_owned())));
            let scrubber = Scrubber::for_lines(secrets, [value, url.to_string()]);
            ShellError::new(ShellBrowserOpenFailed, "Could not open the system browser")
                .redacted_detail(error, &scrubber)
        })
}

#[cfg(target_os = "linux")]
fn probe_certificate(url: &Url) -> Result<bool, ShellError> {
    let client = gio::SocketClient::new();
    client.set_tls(true);
    client.set_timeout(10);
    Ok(match client.connect_to_uri(url.as_str(), 443, gio::Cancellable::NONE) {
        Ok(stream) => { let _ = stream.close(gio::Cancellable::NONE); false },
        Err(error) => error.matches(gio::TlsError::BadCertificate),
    })
}

#[cfg(target_os = "macos")]
fn probe_certificate(url: &Url) -> Result<bool, ShellError> {
    use security_framework::{
        policy::SecPolicy,
        secure_transport::{HandshakeError, SslConnectionType, SslContext, SslProtocolSide},
    };
    use std::net::{TcpStream, ToSocketAddrs};
    let Some(host) = url.host() else { return Ok(false); };
    let host = match host {
        url::Host::Domain(domain) => std::borrow::Cow::Borrowed(domain),
        url::Host::Ipv4(address) => std::borrow::Cow::Owned(address.to_string()),
        url::Host::Ipv6(address) => std::borrow::Cow::Owned(address.to_string()),
    };
    let timeout = std::time::Duration::from_secs(10);
    let Ok(addresses) = (host.as_ref(), url.port_or_known_default().unwrap_or(443)).to_socket_addrs() else { return Ok(false); };
    let Some(stream) = addresses.filter_map(|address| TcpStream::connect_timeout(&address, timeout).ok()).next() else { return Ok(false); };
    if stream.set_read_timeout(Some(timeout)).is_err() || stream.set_write_timeout(Some(timeout)).is_err() { return Ok(false); }
    let Ok(mut context) = SslContext::new(SslProtocolSide::CLIENT, SslConnectionType::STREAM) else { return Ok(false); };
    if context.set_peer_domain_name(&host).is_err() || context.set_break_on_server_auth(true).is_err() { return Ok(false); }
    // Stop at server authentication: diagnose system trust without sending credentials or accepting an exception.
    let Err(HandshakeError::Interrupted(handshake)) = context.handshake(stream) else { return Ok(false); };
    if !handshake.server_auth_completed() { return Ok(false); }
    let Ok(Some(mut trust)) = handshake.context().peer_trust2() else { return Ok(false); };
    if trust.set_policy(&SecPolicy::create_ssl(SslProtocolSide::SERVER, Some(&host))).is_err() { return Ok(false); }
    Ok(trust.evaluate_with_error().is_err())
}

#[cfg(windows)]
fn probe_certificate(url: &Url) -> Result<bool, ShellError> {
    use schannel::{
        schannel_cred::{Direction, SchannelCred},
        tls_stream,
    };
    use std::net::TcpStream;
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    use std::time::Duration;

    let timeout = Duration::from_secs(10);
    let addresses = match url.socket_addrs(|| Some(443)) {
        Ok(addresses) => addresses,
        Err(_) => return Ok(false),
    };
    let Some(stream) = addresses
        .iter()
        .find_map(|address| TcpStream::connect_timeout(address, timeout).ok())
    else {
        return Ok(false);
    };
    stream
        .set_read_timeout(Some(timeout))
        .and_then(|_| stream.set_write_timeout(Some(timeout)))
        .map_err(|error| {
            ShellError::new(
                ShellCommandFailed,
                "Could not configure the TLS certificate check",
            )
            .detail(error)
        })?;
    let credentials = SchannelCred::builder()
        .acquire(Direction::Outbound)
        .map_err(|error| {
            ShellError::new(
                ShellCommandFailed,
                "Could not initialize Windows TLS certificate validation",
            )
            .detail(error)
        })?;
    let untrusted = Arc::new(AtomicBool::new(false));
    let validation_failed = Arc::clone(&untrusted);
    let host = url.host_str().expect("validated Service host").trim_start_matches('[').trim_end_matches(']');
    let _ = tls_stream::Builder::new().domain(host).verify_callback(move |validation| {
        // Observe Windows trust/hostname validation without accepting an invalid certificate.
        validation.result().inspect_err(|_| validation_failed.store(true, Ordering::Relaxed))
    }).connect(credentials, stream);
    Ok(untrusted.load(Ordering::Relaxed))
}

#[tauri::command]
#[specta::specta]
async fn certificate_untrusted(
    webview: tauri::Webview,
    proxy: tauri::State<'_, CurrentProxy>,
    origin: String,
) -> Result<bool, ShellError> {
    daemon_proxy::require_main(&webview)?;
    let url = service_origin(&origin).map_err(|error| error.field("origin"))?;
    if url.scheme() != "https" {
        return Ok(false);
    }
    let proxy = proxy.get();
    let origin = url.origin().ascii_serialization();
    if proxy
        .connection
        .as_ref()
        .is_some_and(|active| active.base_url != origin)
    {
        return Err(ShellError::new(
            ShellPairingLinkRequired,
            "Certificate probe is restricted to the paired Agent Daemon",
        )
        .field("origin"));
    }
    let result = tauri::async_runtime::spawn_blocking(move || probe_certificate(&url)).await;
    proxy.require_current(None)?;
    result.map_err(|error| {
        ShellError::new(ShellCommandFailed, "The TLS certificate check failed").detail(error)
    })?
}

#[tauri::command]
#[specta::specta]
async fn save_remote_image(
    app: tauri::AppHandle,
    url: String,
    name: String,
) -> Result<String, ShellError> {
    if name.contains(['<', '>', ':', '"', '/', '\\', '|', '?', '*'])
        || name.chars().any(char::is_control)
    {
        return Err(
            ShellError::new(ShellFilenameInvalid, "Invalid remote image filename").field("name"),
        );
    }
    let directory = app.path().download_dir().map_err(|error| {
        ShellError::new(ShellDownloadSaveFailed, "Could not locate Downloads").detail(error)
    })?;
    let (extension, bytes) = remote_images::download(&url).await?;
    let name = name.trim().trim_end_matches(['.', ' ']);
    let name = if name.is_empty() { "image" } else { name };
    let has_extension = name.rsplit_once('.').is_some_and(|(_, suffix)| {
        suffix.eq_ignore_ascii_case(extension)
            || (extension == "jpg" && suffix.eq_ignore_ascii_case("jpeg"))
    });
    let filename = if has_extension {
        name.to_owned()
    } else {
        format!("{name}.{extension}")
    };
    tauri::async_runtime::spawn_blocking(move || {
        attachments::write_attachment(&directory, &filename, &bytes)
            .map(|path| path.display().to_string())
    })
    .await
    .map_err(|error| {
        ShellError::new(ShellDownloadSaveFailed, "Could not save the remote image").detail(error)
    })?
}

#[cfg(desktop)]
async fn available_update(
    app: &tauri::AppHandle,
) -> Result<Option<tauri_plugin_updater::Update>, ShellError> {
    let failed = |error| {
        ShellError::new(ShellUpdateCheckFailed, "Could not check for app updates").detail(error)
    };
    app.updater().map_err(failed)?.check().await.map_err(failed)
}

#[cfg(desktop)]
#[tauri::command]
#[specta::specta]
async fn check_update(app: tauri::AppHandle) -> Result<Option<String>, ShellError> {
    Ok(available_update(&app).await?.map(|update| update.version))
}

#[cfg(desktop)]
#[tauri::command]
#[specta::specta]
async fn install_update(app: tauri::AppHandle) -> Result<(), ShellError> {
    let update = available_update(&app).await?.ok_or_else(|| {
        ShellError::new(ShellUpdateUnavailable, "No newer app release is available")
    })?;
    let failed = |error| {
        ShellError::new(
            ShellUpdateInstallFailed,
            "Could not verify and install the app update",
        )
        .detail(error)
    };
    let bytes = update.download(|_, _| {}, || {}).await.map_err(failed)?;
    let exit = app.state::<UpdateExit>();
    if exit.0.swap(true, Ordering::AcqRel) {
        return Ok(());
    }
    // On Windows the updater may exit the process from inside install.
    if let Err(error) = update.install(bytes) {
        exit.0.store(false, Ordering::Release);
        return Err(failed(error));
    }
    app.exit(RESTART_EXIT_CODE);
    Ok(())
}

#[tauri::command]
#[specta::specta]
async fn pending_pairing_request<R: tauri::Runtime>(
    webview: tauri::Webview<R>,
    state: tauri::State<'_, ShellState>,
) -> Result<Option<PendingPairingInfo>, ShellError> {
    daemon_proxy::require_main(&webview)?;
    Ok(state
        .commit
        .lock()
        .await
        .pending_pairing
        .as_ref()
        .map(|pending| pending.info.clone()))
}

#[tauri::command]
#[specta::specta]
async fn resolve_pairing_request(
    webview: tauri::Webview,
    app: tauri::AppHandle,
    state: tauri::State<'_, ShellState>,
    daemon: tauri::State<'_, LocalDaemon>,
    id: uuid::Uuid,
    decision: PairingDecision,
) -> Result<Option<BootstrapState>, ShellError> {
    daemon_proxy::require_main(&webview)?;
    let Some(pending) = state.commit.lock().await.decide_pairing(id, decision)? else {
        return Ok(None);
    };
    let url = service_origin(&pending.link.service_url)?;
    let code = pending.link.code;
    // Both exchanges construct their own unauthenticated requests to the bound origin.
    let connection = if url.scheme() == "https" {
        agent_daemon::exchange_remote_pairing_code(&url, &code).await
    } else {
        daemon
            .exchange_pairing_code(url.as_str(), &code, None)
            .await
    };
    save_connection(
        &app,
        &state,
        pending.info.connection_generation,
        PairingSource::Link,
        connection,
        &*app.autolaunch(),
        persist_connection,
    )
    .await
    .map(Some)
}

fn receive_link(app: &tauri::AppHandle, link: &str) {
    let Some(request) = pairing_request(link) else {
        return;
    };
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let shell = app.state::<ShellState>();
        let mut state = shell.commit.lock().await;
        state.queue_pairing(request);
        let _ = PairingRequestAvailable.emit_to(&app, EventTarget::webview("main"));
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.unminimize();
            let _ = window.set_focus();
        }
    });
}

fn allows_app_navigation(url: &Url, dev: bool) -> bool {
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let origin = (url.scheme(), url.host_str(), url.port());
    matches!(
        origin,
        ("tauri", Some("localhost"), None) | ("http" | "https", Some("tauri.localhost"), None)
    ) || (dev && origin == ("http", Some("127.0.0.1"), Some(7322)))
}

fn restart_process(environment: &tauri::Env) -> ! {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::process::CommandExt;

        let error = match tauri::process::current_binary(environment) {
            Ok(binary) => {
                #[cfg(target_os = "linux")]
                let bundled = environment.appimage.is_some()
                    || tauri::utils::platform::bundle_type().is_some();
                #[cfg(target_os = "macos")]
                let bundled = binary
                    .parent()
                    .and_then(|directory| directory.file_name())
                    .is_some_and(|directory| directory == "MacOS");

                if bundled {
                    tauri::process::restart(environment);
                }
                // Replacing a plain executable in place preserves its process supervisor.
                std::process::Command::new(binary)
                    .args(environment.args_os.iter().skip(1))
                    .exec()
            }
            Err(error) => error,
        };
        tracing::error!(
            error_code = "restart_failed",
            kind = ?error.kind(),
            "Could not restart the desktop app"
        );
        std::process::exit(1);
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    tauri::process::restart(environment)
}

#[cfg(desktop)]
fn run_daemon_only(context: &tauri::Context<tauri::Wry>) -> Result<(), ShellError> {
    // Resolve the same desktop local-data directory as interactive startup without a Tauri runtime.
    let config = context.config();
    let directory_override = config
        .app
        .app_directories_override
        .as_ref()
        .and_then(|paths| {
            use tauri::utils::config::AppDirectoriesOverride;
            match paths {
                AppDirectoriesOverride::Root(path) => Some(path),
                AppDirectoriesOverride::Directories(paths) => paths.local_data.as_ref(),
            }
        });
    let directory = directory_override
        .cloned()
        .or_else(|| dirs::data_local_dir().map(|directory| directory.join(&config.identifier)))
        .ok_or_else(|| {
            agent_daemon::lifecycle_failed("Desktop local data directory is unavailable")
        })?;
    let profile = directory.join(agent_daemon::PROFILE_DIRECTORY);
    if !agent_daemon::login_mode_enabled(&profile)? {
        return Ok(());
    }
    let Some(saved) = read_connection()?.and_then(|connection| connection.saved_local_instance())
    else {
        return Ok(());
    };
    let resources =
        tauri::utils::platform::resource_dir(context.package_info(), &tauri::Env::default()).ok();
    let daemon = LocalDaemon::for_desktop(profile, resources, Some(saved));
    tauri::async_runtime::block_on(daemon.start_at_login())
}

fn main() {
    #[cfg(desktop)]
    let daemon_only = std::env::args_os()
        .skip(1)
        .any(|arg| arg == agent_daemon::DAEMON_ONLY_ARG);
    logging::install_panic_hook();
    let context = tauri::generate_context!();
    #[cfg(windows)]
    let context = {
        let mut context = context;
        if let Some(directory) = std::env::var_os("METHEUS_SMOKE_DIR") {
            context.config_mut().app.app_directories_override = Some(tauri::utils::config::AppDirectoriesOverride::Root(directory.into()));
        }
        context
    };
    let log_directory = logging::directory(&context.config().identifier);
    let close_log_file = logging::init(log_directory.as_deref());
    #[cfg(desktop)]
    if daemon_only {
        let result = run_daemon_only(&context);
        if let Err(error) = &result {
            tracing::error!(?error, "Could not start the local Agent Daemon at sign-in");
        }
        close_log_file();
        if result.is_err() {
            std::process::exit(1);
        }
        return;
    }
    tracing::info!(pid = std::process::id(), "startup");
    let incoming = std::env::args_os()
        .skip(1)
        .find_map(|argument| pairing_request(argument.to_str()?));
    let loaded = read_connection();
    let error = loaded.as_ref().err().cloned();
    if error.is_some() {
        tracing::warn!(
            error_code = "connection_load_failed",
            "Could not load the saved Agent Daemon connection"
        );
    }
    let connection = loaded.ok().flatten();
    let saved_instance = connection
        .as_ref()
        .and_then(Connection::saved_local_instance);
    let builder = tauri::Builder::default();
    #[cfg(target_os = "macos")]
    let builder = builder.enable_macos_default_menu(false);
    #[cfg(desktop)]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, arguments, _| {
        if arguments.len() == 1 {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }
        for link in arguments.iter().skip(1) { receive_link(app, link); }
    }));
    #[cfg(desktop)]
    let builder = {
        let autostart = tauri_plugin_autostart::Builder::new().arg(agent_daemon::DAEMON_ONLY_ARG);
        #[cfg(dev)]
        let autostart = autostart.app_name("Metheus Development");
        builder
            .plugin(tauri_plugin_updater::Builder::new().build())
            .plugin(autostart.build())
    };
    let bindings = connection_ipc::bindings();
    let application = builder
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::Builder::new().open_js_links_on_click(false).build())
        .manage(UpdateExit::default())
        .manage(desktop_tools::DesktopTools::default())
        .manage(mcp_oauth_callback::McpOauthCallbacks::default())
        .manage(CurrentProxy::new(Proxy::new(
            connection.clone(),
            ConnectionGeneration::INITIAL,
        )))
        .invoke_handler(bindings.invoke_handler())
        .setup(move |app| {
            bindings.mount_events(app);
            notifications::install(app.handle())?;
            app.manage(desktop_tools::credentials::CredentialFiles::start(
                app.path().app_local_data_dir()?.join("credential-executions"),
            ));
            let daemon = LocalDaemon::for_desktop(
                app.path().app_local_data_dir()?.join(agent_daemon::PROFILE_DIRECTORY),
                app.path().resource_dir().ok(),
                saved_instance.clone(),
            );
            let local = tauri::async_runtime::block_on(daemon.info());
            app.manage(daemon);
            let revoked = if connection.is_none() {
                std::fs::read_to_string(app.path().app_config_dir()?.join("revoked-agent-daemon"))
                    .ok()
                    .and_then(|origin| service_origin(&origin).ok())
                    .map(|url| url.origin().ascii_serialization())
            } else {
                None
            };
            app.manage(ShellState::new(
                BootstrapState::initial(connection.as_ref(), local, error, revoked),
                incoming,
            ));
            if let Some(connection) = connection {
                app.state::<desktop_tools::DesktopTools>()
                    .start(app.handle().clone(), connection);
            }
            WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title(app.package_info().name.as_str()).inner_size(1200.0, 800.0).min_inner_size(480.0, 480.0)
                .disable_drag_drop_handler()
                .on_navigation(|url| allows_app_navigation(url, cfg!(dev)))
                .build()?;
            Ok(())
        })
        .on_window_event(|_, event| match event {
            tauri::WindowEvent::CloseRequested { .. } => tracing::info!("window-close-requested"),
            tauri::WindowEvent::Destroyed => tracing::info!("window-destroyed"),
            _ => {},
        })
        .build(context);
    let application = match application {
        Ok(application) => application,
        Err(_) => {
            tracing::error!(error_code = "native_app_build_failed", "Could not start the desktop app");
            std::process::exit(1);
        }
    };
    let handle = application.handle().clone();
    let mut environment = handle.env();
    // Rebuild argv at the process boundary so consumed pairing codes are never replayed.
    environment.args_os.truncate(1);
    let exit = application.run_return(|_app, event| {
        // Apple Events arrive after setup; the native queue retains links until the WebView subscribes.
        #[cfg(target_os = "macos")]
        if let tauri::RunEvent::Opened { urls } = &event {
            for url in urls {
                receive_link(_app, url.as_str());
            }
        }
        match event {
            tauri::RunEvent::ExitRequested { code, .. } => tracing::info!(?code, "exit-requested"),
            tauri::RunEvent::Exit => tracing::info!("exit"),
            _ => {}
        }
    });
    tracing::info!(code = exit, "event-loop-return");
    tauri::async_runtime::block_on(async {
        let shell = handle.state::<ShellState>();
        let _commit = shell.commit.lock().await;
        handle.state::<desktop_tools::DesktopTools>().stop().await;
        let update = handle.state::<UpdateExit>();
        if let Err(error) = handle
            .state::<LocalDaemon>()
            .shutdown_on_exit(exit, &update)
            .await
        {
            tracing::warn!(?error, "Could not shut down the local Agent Daemon");
        }
    });
    if exit == RESTART_EXIT_CODE {
        close_log_file();
        restart_process(&environment);
    }
    std::process::exit(exit);
}

#[cfg(test)]
mod bootstrap_tests;

#[test]
fn saved_local_pairing_requires_a_daemon_identity() {
    let unverified = r#"{"baseUrl":"http://127.0.0.1:8765","token":"fixture-token"}"#;
    assert!(decode_connection(unverified).is_err());
    let verified = r#"{"baseUrl":"http://127.0.0.1:8765","token":"fixture-token","localInstanceId":"36a5fcd7-34b8-41f5-9487-82aff9ad6469"}"#;
    assert!(decode_connection(verified).is_ok());
    let https = r#"{"baseUrl":"https://daemon.example","token":"fixture-token","localInstanceId":"36a5fcd7-34b8-41f5-9487-82aff9ad6469"}"#;
    assert!(decode_connection(https)
        .unwrap()
        .saved_local_instance()
        .is_none());
    assert!(decode_connection("{invalid").is_err());
}

#[test]
fn native_credential_round_trips_in_keychain_storage() {
    let legacy = decode_connection(r#"{"baseUrl":"https://daemon.example","token":"fixture-token"}"#).unwrap();
    assert!(legacy.native_credential.is_none());
    let paired = decode_connection(
        r#"{"baseUrl":"https://daemon.example","token":"fixture-token","nativeCredential":"native-fixture"}"#,
    ).unwrap();
    let stored = serde_json::to_string(&paired).unwrap();
    let restored = decode_connection(&stored).unwrap();
    assert_eq!(restored.native_credential.as_deref(), Some("native-fixture"));
    assert_eq!(restored.token, legacy.token);
}

#[test]
fn pairing_links_require_the_metheus_scheme() {
    let query = "pair?service=https%3A%2F%2Fdaemon.example&code=fixture-code";
    let request = pairing_request(&format!("metheus://{query}")).expect("valid pairing link");
    assert_eq!(request.service_url, "https://daemon.example");
    assert_eq!(request.code.as_str(), "fixture-code");
    assert!(pairing_request(&format!("omarchy-bot://{query}")).is_none());
    assert!(pairing_request(&format!("https://{query}")).is_none());
}

#[cfg(test)]
#[test]
fn navigation_allows_only_app_origins_and_the_exact_vite_origin_in_dev() {
    for app in ["tauri://localhost", "http://tauri.localhost", "https://tauri.localhost"] {
        let url = Url::parse(app).expect("app origin");
        assert!(allows_app_navigation(&url, false), "{app}");
        assert!(allows_app_navigation(&url, true), "{app}");
    }
    let vite = Url::parse("http://127.0.0.1:7322/index.html").expect("Vite dev URL");
    assert!(allows_app_navigation(&vite, true));
    assert!(!allows_app_navigation(&vite, false));
    for foreign in [
        "http://127.0.0.1:7323",
        "http://localhost:7322",
        "https://127.0.0.1:7322",
        "http://127.0.0.1",
        "http://user@127.0.0.1:7322",
        "https://tauri.localhost:7322",
        "https://example.test",
    ] {
        let url = Url::parse(foreign).expect("foreign origin");
        assert!(!allows_app_navigation(&url, true), "{foreign}");
        assert!(!allows_app_navigation(&url, false), "{foreign}");
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    #[test]
    fn certificate_probe_rejects_untrusted_ipv6_tls() { check_certificate_probe("[::1]:0"); }

    #[test]
    fn certificate_probe_distinguishes_untrusted_tls_from_an_unreachable_service() {
        check_certificate_probe("127.0.0.1:0");
    }

    fn check_certificate_probe(bind: &str) {
        let directory = std::env::temp_dir().join(format!("metheus-tls-{}-{}", std::process::id(), if bind.starts_with('[') { "ipv6" } else { "ipv4" }));
        std::fs::create_dir_all(&directory).unwrap();
        let certificate = directory.join("cert.pem");
        let key = directory.join("key.pem");
        let generated = Command::new("openssl").args(["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1", "-subj", "/CN=localhost", "-keyout"])
            .arg(&key).arg("-out").arg(&certificate).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap();
        assert!(generated.success());
        let listener = std::net::TcpListener::bind(bind).unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let mut server = Command::new("openssl").args(["s_server", "-accept", &address.to_string(), "-cert"])
            .arg(&certificate).arg("-key").arg(&key).arg("-quiet")
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        let result = std::panic::catch_unwind(|| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while std::net::TcpStream::connect(address).is_err() {
                assert!(std::time::Instant::now() < deadline, "TLS fixture did not start");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            assert!(probe_certificate(&Url::parse(&format!("https://{address}")).unwrap()).unwrap());
        });
        let _ = server.kill();
        let _ = server.wait();
        std::fs::remove_dir_all(directory).unwrap();
        result.unwrap();
        assert!(!probe_certificate(&Url::parse(&format!("https://{address}")).unwrap()).unwrap());
    }
}
