#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agent_daemon;
#[cfg(target_os = "macos")]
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

use agent_daemon::LocalDaemon;
#[cfg(target_os = "linux")]
use gio::prelude::*;
use metheus_credential_redaction::Scrubber;
use metheus_daemon_instance::{PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER};
use metheus_protocol::ShellProblem::*;
use serde::{Deserialize, Serialize};
use shell_error::ShellError;
use std::sync::Mutex;
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_opener::OpenerExt;
#[cfg(desktop)]
use tauri_plugin_updater::UpdaterExt;
use url::Url;
use zeroize::Zeroizing;

const KEYCHAIN_SERVICE: &str = "com.metheus.desktop";
const KEYCHAIN_USER: &str = "agent-daemon-connection";
const RESTART_EXIT_CODE: i32 = 75;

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

    fn webview_connection(&self) -> serde_json::Value {
        serde_json::json!({"baseUrl": self.base_url, "token": self.token})
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PairingRequest {
    service_url: String,
    code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    local_instance_id: Option<uuid::Uuid>,
}

struct ShellState {
    origin: Option<String>,
    pairing_origin: Option<String>,
    keychain: Mutex<()>,
    pending_pairing: Mutex<Option<PairingRequest>>,
    restart_link: Mutex<Option<String>>,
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

fn pairing_request(value: &str) -> Option<PairingRequest> {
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
    let service = service_origin(&service?).ok()?;
    let code = code?;
    if code.is_empty() || code.len() > 256 || code.chars().any(char::is_control) { return None; }
    Some(PairingRequest { service_url: service.origin().ascii_serialization(), code, local_instance_id: None })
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
async fn pair_local_connection(
    webview: tauri::Webview,
    app: tauri::AppHandle,
    state: tauri::State<'_, ShellState>,
    daemon: tauri::State<'_, LocalDaemon>,
    base_url: String,
    code: String,
    local_instance_id: Option<uuid::Uuid>,
) -> Result<(), ShellError> {
    daemon_proxy::require_main(&webview)?;
    let connection = daemon
        .exchange_pairing_code(&base_url, &code, local_instance_id)
        .await?;
    save_paired_connection(&app, &state, connection)
}

#[tauri::command]
async fn pair_remote_connection(
    webview: tauri::Webview,
    app: tauri::AppHandle,
    state: tauri::State<'_, ShellState>,
    base_url: String,
    code: String,
) -> Result<(), ShellError> {
    daemon_proxy::require_main(&webview)?;
    let origin = service_origin(&base_url)?;
    let base_url = origin.origin().ascii_serialization();
    if state.origin.as_ref().is_some_and(|paired| paired != &base_url)
        && state.pairing_origin.as_ref() != Some(&base_url)
    {
        return Err(ShellError::new(
            ShellPairingLinkRequired,
            "A pairing link is required to change the Agent Daemon",
        ));
    }
    let connection = agent_daemon::exchange_remote_pairing_code(&origin, &code).await?;
    save_paired_connection(&app, &state, connection)
}

fn save_paired_connection(
    app: &tauri::AppHandle,
    state: &ShellState,
    connection: Connection,
) -> Result<(), ShellError> {
    save_connection(app, state, connection).map_err(ShellError::pairing_save)
}

fn save_connection(
    app: &tauri::AppHandle,
    state: &ShellState,
    connection: Connection,
) -> Result<(), ShellError> {
    if connection.token.is_empty() || connection.token.len() > 4096 {
        return Err(ShellError::new(
            ShellDaemonResponseInvalid,
            "Pairing returned an invalid device token",
        ));
    }
    let _guard = state
        .keychain
        .lock()
        .map_err(|_| ShellError::new(ShellCommandFailed, "The keychain lock is unavailable"))?;
    let proxy = app.state::<daemon_proxy::Proxy>();
    proxy.require_current(None)?;
    let secret = Zeroizing::new(serde_json::to_string(&connection).map_err(|error| {
        ShellError::new(
            ShellCommandFailed,
            "Could not encode the Agent Daemon connection",
        )
        .detail(error)
    })?);
    keychain()?.set_password(&secret).map_err(keychain_error)?;
    proxy.retire();
    if let Ok(directory) = app.path().app_config_dir() { let _ = std::fs::remove_file(directory.join("revoked-agent-daemon")); }
    app.exit(RESTART_EXIT_CODE);
    Ok(())
}

#[tauri::command]
fn clear_connection(
    webview: tauri::Webview,
    app: tauri::AppHandle,
    state: tauri::State<ShellState>,
    proxy: tauri::State<daemon_proxy::Proxy>,
    revoked: Option<bool>,
    scope: Option<connection_ipc::ConnectionScope>,
) -> Result<(), ShellError> {
    daemon_proxy::require_main(&webview)?;
    let _guard = state
        .keychain
        .lock()
        .map_err(|_| ShellError::new(ShellCommandFailed, "The keychain lock is unavailable"))?;
    proxy.require_current(None)?;
    if let Some(scope) = &scope {
        proxy.paired_connection(scope)?;
    }
    // A restart notice is optional; it must never prevent credential removal.
    match keychain()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => {},
        Err(error) => return Err(keychain_error(error)),
    }
    proxy.retire();
    if revoked.unwrap_or(true) {
        if let (Some(origin), Ok(directory)) = (&state.origin, app.path().app_config_dir()) {
            let notice = std::fs::create_dir_all(&directory).and_then(|_| std::fs::write(directory.join("revoked-agent-daemon"), origin));
            if notice.is_err() {
                tracing::warn!(
                    error_code = "revoked_notice_write_failed",
                    "The revoked credential was cleared, but its Service address could not be retained"
                );
            }
        }
    }
    app.exit(RESTART_EXIT_CODE);
    Ok(())
}

#[tauri::command]
fn open_browser(app: tauri::AppHandle, value: String) -> Result<(), ShellError> {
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
async fn certificate_untrusted(
    state: tauri::State<'_, ShellState>,
    origin: String,
) -> Result<bool, ShellError> {
    let url = service_origin(&origin).map_err(|error| error.field("origin"))?;
    if url.scheme() != "https" {
        return Ok(false);
    }
    let origin = url.origin().ascii_serialization();
    if state.origin.as_ref().is_some_and(|paired| paired != &origin)
        && state.pairing_origin.as_ref() != Some(&origin)
    {
        return Err(ShellError::new(
            ShellPairingLinkRequired,
            "Certificate probe is restricted to the paired Agent Daemon",
        )
        .field("origin"));
    }
    tauri::async_runtime::spawn_blocking(move || probe_certificate(&url))
        .await
        .map_err(|error| {
            ShellError::new(ShellCommandFailed, "The TLS certificate check failed").detail(error)
        })?
}

#[tauri::command]
fn save_attachment(
    app: tauri::AppHandle,
    filename: String,
    bytes: Vec<u8>,
) -> Result<String, ShellError> {
    let directory = app.path().download_dir().map_err(|error| {
        ShellError::new(ShellDownloadSaveFailed, "Could not locate Downloads").detail(error)
    })?;
    attachments::write_attachment(&directory, &filename, &bytes)
        .map(|path| path.display().to_string())
}

#[tauri::command]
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

#[tauri::command]
fn restart_app(app: tauri::AppHandle) -> Result<(), ShellError> {
    app.exit(RESTART_EXIT_CODE);
    Ok(())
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
async fn check_update(app: tauri::AppHandle) -> Result<Option<String>, ShellError> {
    Ok(available_update(&app).await?.map(|update| update.version))
}

#[cfg(desktop)]
#[tauri::command]
async fn install_update(app: tauri::AppHandle) -> Result<(), ShellError> {
    let update = available_update(&app).await?.ok_or_else(|| {
        ShellError::new(ShellUpdateUnavailable, "No newer app release is available")
    })?;
    update
        .download_and_install(|_, _| {}, || {})
        .await
        .map_err(|error| {
            ShellError::new(
                ShellUpdateInstallFailed,
                "Could not verify and install the app update",
            )
            .detail(error)
        })
}

#[tauri::command]
fn take_pairing_request(
    state: tauri::State<ShellState>,
) -> Result<Option<PairingRequest>, ShellError> {
    let mut pending = state.pending_pairing.lock().map_err(|_| {
        ShellError::new(
            ShellCommandFailed,
            "The pending pairing request is unavailable",
        )
    })?;
    Ok(pending.take())
}


fn receive_link(app: &tauri::AppHandle, link: &str) {
    let Some(request) = pairing_request(link) else { return; };
    let state = app.state::<ShellState>();
    if state.origin.as_ref().is_some_and(|origin| origin != &request.service_url) {
        if let Ok(mut next) = state.restart_link.lock() { *next = Some(link.to_string()); }
        app.exit(RESTART_EXIT_CODE);
        return;
    }
    if let Ok(mut pending) = state.pending_pairing.lock() { *pending = Some(request); }
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.eval("window.dispatchEvent(new Event('metheus-pair')); ");
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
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
    let mut context = tauri::generate_context!();
    #[cfg(windows)]
    if let Some(directory) = std::env::var_os("METHEUS_SMOKE_DIR") {
        context.config_mut().app.app_directories_override = Some(tauri::utils::config::AppDirectoriesOverride::Root(directory.into()));
    }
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
    let pairing_origin = incoming.as_ref().map(|request| request.service_url.clone());
    let origin = connection
        .as_ref()
        .map(|connection| connection.base_url.clone());
    let saved_instance = connection
        .as_ref()
        .and_then(Connection::saved_local_instance);
    let mut policy = context.config().app.security.csp.clone().expect("CSP configured").to_string();
    // The paired origin is still used by the legacy attachment transport.
    if let Some(origin) = &origin {
        policy = policy.replace("connect-src 'self' ipc: http://ipc.localhost", &format!("connect-src 'self' ipc: http://ipc.localhost {origin}"));
        policy = policy.replace("img-src 'self' data: blob:", &format!("img-src 'self' data: blob: {origin}"));
    }
    context.config_mut().app.security.csp = Some(tauri::utils::config::Csp::Policy(policy));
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
    let connection_bindings = connection_ipc::bindings();
    let application = builder
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::Builder::new().open_js_links_on_click(false).build())
        .manage(desktop_tools::DesktopTools::default())
        .manage(mcp_oauth_callback::McpOauthCallbacks::default())
        .manage(daemon_proxy::Proxy::new(connection.clone(), pairing_origin.clone()))
        .manage(ShellState { origin, pairing_origin, keychain: Mutex::new(()), pending_pairing: Mutex::new(None), restart_link: Mutex::new(None) })
        .invoke_handler(tauri::generate_handler![
            connection_ipc::bootstrap,
            daemon_proxy::daemon_json_request,
            daemon_proxy::sse::stream_daemon_events,
            daemon_proxy::sse::acknowledge_daemon_stream,
            daemon_proxy::probe_daemon_protocol,
            daemon_proxy::register_daemon_request,
            daemon_proxy::cancel_daemon_request,
            pair_local_connection,
            pair_remote_connection,
            clear_connection,
            open_browser,
            certificate_untrusted,
            restart_app,
            take_pairing_request,
            save_attachment,
            save_remote_image,
            check_update,
            install_update,
            agent_daemon::ensure_local_daemon,
            #[cfg(desktop)]
            agent_daemon::set_daemon_autostart,
            #[cfg(desktop)]
            agent_daemon::set_daemon_lifecycle_mode,
            desktop_tools::set_desktop_tools_enabled,
            agent_daemon::local_daemon_pairing_code,
            mcp_oauth_callback::prepare_mcp_oauth_callback,
            mcp_oauth_callback::receive_mcp_oauth_callback,
            mcp_oauth_callback::cancel_mcp_oauth_callback,
            notifications::show_device_notification,
            #[cfg(target_os = "macos")]
            application_menu::set_application_menu_labels,
        ])
        .setup(move |app| {
            connection_bindings.mount_events(app);
            notifications::install(app.handle())?;
            app.manage(desktop_tools::credentials::CredentialFiles::start(
                app.path().app_local_data_dir()?.join("credential-executions"),
            ));
            let daemon = LocalDaemon::for_desktop(
                app.path().app_local_data_dir()?.join(agent_daemon::PROFILE_DIRECTORY),
                app.path().resource_dir().ok(),
                saved_instance.clone(),
            );
            let autostart = daemon.autostart().unwrap_or_else(|error| {
                tracing::warn!(?error, "Could not load the local Agent Daemon lifecycle mode");
                false
            });
            let local = connection_ipc::LocalDaemonInfo {
                base_url: daemon.origin(),
                autostart,
                paired: saved_instance.is_some(),
            };
            app.manage(daemon);
            let revoked = if connection.is_none() {
                std::fs::read_to_string(app.path().app_config_dir()?.join("revoked-agent-daemon")).ok()
                    .and_then(|origin| service_origin(&origin).ok()).map(|url| url.origin().ascii_serialization())
            } else { None };
            app.manage(connection_ipc::BootstrapState::initial(
                connection.as_ref(),
                local.clone(),
                error.clone(),
                revoked.clone(),
            ));
            let webview_connection = connection.as_ref().map(Connection::webview_connection);
            let initial = serde_json::json!({
                "connection": webview_connection, "pairing": incoming, "error": error, "revoked": revoked,
                "localDaemon": local, "protocolVersion": PROTOCOL_VERSION,
                "protocolVersionHeader": PROTOCOL_VERSION_HEADER,
                "preferredLanguages": sys_locale::get_locales().collect::<Vec<_>>(),
                "macos": cfg!(target_os = "macos"),
            });
            let script = format!("({})({});", include_str!("shell.js"), initial);
            WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title(app.package_info().name.as_str()).inner_size(1200.0, 800.0).min_inner_size(480.0, 480.0)
                .disable_drag_drop_handler()
                .initialization_script(script)
                .on_navigation(|url| allows_app_navigation(url, cfg!(dev)))
                .build()?;
            if let Some(connection) = connection {
                app.state::<desktop_tools::DesktopTools>().start(app.handle().clone(), connection);
            }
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
    let exit = application.run_return(|app, event| {
        // Apple Events arrive after setup; the native queue retains links until the WebView subscribes.
        #[cfg(target_os = "macos")]
        if let tauri::RunEvent::Opened { urls } = &event {
            for url in urls { receive_link(app, url.as_str()); }
        }
        match event {
            tauri::RunEvent::ExitRequested { code, .. } => tracing::info!(?code, "exit-requested"),
            tauri::RunEvent::Exit => {
                tracing::info!("exit");
                app.state::<desktop_tools::DesktopTools>().stop();
            },
            _ => {},
        }
    });
    tracing::info!(code = exit, "event-loop-return");
    if exit == RESTART_EXIT_CODE {
        if let Ok(mut link) = handle.state::<ShellState>().restart_link.lock() {
            if let Some(link) = link.take() { environment.args_os.push(link.into()); }
        }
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
fn saved_native_credential_stays_out_of_webview_connection() {
    let legacy = decode_connection(r#"{"baseUrl":"https://daemon.example","token":"fixture-token"}"#).unwrap();
    assert!(legacy.native_credential.is_none());
    let paired = decode_connection(
        r#"{"baseUrl":"https://daemon.example","token":"fixture-token","nativeCredential":"native-fixture"}"#,
    ).unwrap();
    let stored = serde_json::to_string(&paired).unwrap();
    let restored = decode_connection(&stored).unwrap();
    assert_eq!(restored.native_credential.as_deref(), Some("native-fixture"));
    assert_eq!(restored.webview_connection(), legacy.webview_connection());
}

#[test]
fn pairing_links_require_the_metheus_scheme() {
    let query = "pair?service=https%3A%2F%2Fdaemon.example&code=fixture-code";
    let request = pairing_request(&format!("metheus://{query}")).expect("valid pairing link");
    assert_eq!(request.service_url, "https://daemon.example");
    assert_eq!(request.code, "fixture-code");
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
