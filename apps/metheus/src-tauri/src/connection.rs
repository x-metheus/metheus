//! Native Agent Daemon connection ownership, OS Keychain persistence, pairing, and hot-swap state.

use std::future::Future;
use std::sync::Arc;

use metheus_protocol::ShellProblem::*;
use metheus_protocol::{ProblemBody, ProblemKind};
use metheus_protocol::{PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER};
use reqwest::{Client, Method, RequestBuilder};
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::{EventTarget, Manager};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_specta::Event;
use tokio::sync::{Mutex, MutexGuard};
use url::Url;
use zeroize::Zeroizing;

use crate::agent_daemon::{self, AutostartRegistrar, LocalDaemon, LocalLifecycleMode};
use crate::connection_ipc::{
    BootstrapState, ConnectionChanged, ConnectionGeneration, ConnectionScope,
};
use crate::daemon_proxy::{self, connection_changed, CurrentProxy, Proxy};
use crate::desktop_tools;
use crate::shell_error::ShellError;

const KEYCHAIN_SERVICE: &str = "com.metheus.desktop";
const KEYCHAIN_USER: &str = "agent-daemon-connection";

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Connection {
    pub(super) base_url: String,
    pub(super) token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) local_instance_id: Option<uuid::Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) native_credential: Option<String>,
}

impl Connection {
    pub(super) fn saved_local_instance(&self) -> Option<(uuid::Uuid, String)> {
        self.local_instance_id.map(|id| (id, self.base_url.clone()))
    }

    /// Local pairings verify the saved instance before sending the device token.
    pub(super) async fn daemon_request<'client>(
        &self,
        local: &LocalDaemon,
        method: Method,
        path: &str,
        remote: impl Future<Output = Result<&'client Client, ShellError>>,
    ) -> Result<RequestBuilder, ShellError> {
        let verified;
        let client = match self.local_instance_id {
            Some(id) => {
                verified = if is_daemon_update_request(&method, path) {
                    local.verified_connection(&self.base_url, id).await?.0
                } else {
                    local.verified_client(id, &self.base_url).await?
                };
                &verified
            }
            None => remote.await?,
        };
        Ok(client
            .request(method, format!("{}{path}", self.base_url))
            .bearer_auth(&self.token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION.to_string()))
    }
}

pub(super) fn is_daemon_update_request(method: &Method, path: &str) -> bool {
    matches!(
        (method.as_str(), path),
        ("GET", "/update") | ("POST", "/update/install")
    )
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(super) struct PairingRequest {
    pub(super) service_url: String,
    pub(super) code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) local_instance_id: Option<uuid::Uuid>,
}

/// Signals that the WebView can consume a queued deep-link pairing request.
#[derive(Clone, Serialize, Type, Event)]
pub(super) struct PairingRequestAvailable;

pub(super) struct ShellState {
    // Hold this lock across every connection commit, from persistence through event emission.
    pub(super) commit: Mutex<ConnectionState>,
}

pub(super) struct ConnectionState {
    pub(super) bootstrap: BootstrapState,
    pub(super) pending_pairing: Option<PendingPairing>,
}

pub(super) struct PairingLink {
    pub(super) service_url: String,
    pub(super) code: Zeroizing<String>,
}

pub(super) struct PendingPairing {
    pub(super) link: PairingLink,
    pub(super) info: PendingPairingInfo,
}

#[derive(Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(super) struct PendingPairingInfo {
    pub(super) id: uuid::Uuid,
    pub(super) service_url: String,
    pub(super) connection_generation: ConnectionGeneration,
    pub(super) requires_confirmation: bool,
}

#[derive(Deserialize, Type, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum PairingDecision {
    Pair,
    ConfirmSwitch,
    Cancel,
}

#[derive(Clone, Copy)]
pub(super) enum PairingSource {
    Manual,
    Link,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Type)]
#[serde(rename_all = "snake_case")]
pub(super) enum ConnectionLoadAction {
    Reload,
    ResetInvalid,
}

#[derive(Debug, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub(super) enum ClearConnectionReason {
    Disconnect,
    Revoked,
}

impl ShellState {
    pub(super) fn new(bootstrap: BootstrapState) -> Self {
        Self {
            commit: Mutex::new(ConnectionState {
                bootstrap,
                pending_pairing: None,
            }),
        }
    }

    /// Acquires the connection commit lock and verifies that `generation` still matches the active proxy.
    pub(super) async fn lock_generation(
        &self,
        proxies: &CurrentProxy,
        generation: ConnectionGeneration,
    ) -> Result<(MutexGuard<'_, ConnectionState>, Arc<Proxy>), ShellError> {
        let commit = self.commit.lock().await;
        let proxy = proxies.get();
        proxy.require_generation(generation)?;
        Ok((commit, proxy))
    }
}

impl ConnectionState {
    pub(super) fn set_local_daemon_managed(&mut self, managed: bool) {
        self.bootstrap.local_daemon.managed = managed;
    }

    pub(super) fn set_local_daemon_mode(&mut self, mode: LocalLifecycleMode) {
        self.bootstrap.local_daemon.mode = Some(mode);
        self.bootstrap.local_daemon.problem = None;
    }

    pub(super) fn queue_pairing(&mut self, link: PairingLink) {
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

    pub(super) fn decide_pairing(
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
        if decision != PairingDecision::Cancel {
            self.check_pairing_commit(pending.info.connection_generation, PairingSource::Link)?;
        }
        let pending = self.pending_pairing.take();
        Ok(pending.filter(|_| decision != PairingDecision::Cancel))
    }

    pub(super) fn authorize_manual_pairing(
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

    fn load_problem(&self) -> Option<&ShellError> {
        if self.bootstrap.connection_generation != ConnectionGeneration::INITIAL
            || self.bootstrap.base_url.is_some()
        {
            return None;
        }
        self.bootstrap.problem.as_ref().filter(|error| {
            matches!(
                error,
                ShellError::Problem(ProblemBody {
                    problem: ProblemKind::Shell(
                        ShellSavedConnectionInvalid | ShellKeychainUnavailable
                    ),
                    ..
                })
            )
        })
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
        if let Some(error) = self.load_problem() {
            return Err(error.clone());
        }
        Ok(())
    }
}

pub(super) fn pairing_link_required() -> ShellError {
    ShellError::new(
        ShellPairingLinkRequired,
        "A confirmed pairing link is required to change the Agent Daemon",
    )
}

pub(super) fn pairing_origin(value: &str) -> Result<Url, ShellError> {
    let mut url = service_origin(value)?;
    // The local pairing exchange connects to the verified IPv4 loopback address.
    if url.scheme() == "http" && url.host_str() == Some("localhost") {
        url.set_ip_host(std::net::Ipv4Addr::LOCALHOST.into())
            .expect("valid loopback host");
    }
    Ok(url)
}

pub(super) fn service_origin(value: &str) -> Result<Url, ShellError> {
    let url = Url::parse(value).map_err(|error| {
        ShellError::new(ShellDaemonAddressInvalid, "Invalid Agent Daemon origin")
            .detail(error)
            .field("baseUrl")
    })?;
    if !transport_allowed(&url)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(ShellError::new(
            ShellDaemonAddressInvalid,
            "Agent Daemon origin is not allowed",
        )
        .field("baseUrl"));
    }
    Ok(url)
}

fn transport_allowed(url: &Url) -> bool {
    match (url.scheme(), url.host()) {
        ("https", Some(_)) | ("http", Some(url::Host::Domain(_))) => true,
        ("http", Some(url::Host::Ipv4(ip))) => metheus_egress::private_ip(ip.into()),
        ("http", Some(url::Host::Ipv6(ip))) => metheus_egress::private_ip(ip.into()),
        _ => false,
    }
}

pub(super) fn pairing_request(value: &str) -> Option<PairingLink> {
    let url = Url::parse(value).ok()?;
    if url.scheme() != "metheus"
        || url.host_str() != Some("pair")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || !matches!(url.path(), "" | "/")
        || url.fragment().is_some()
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
        keyring::Error::BadEncoding(_) => invalid_saved_connection(),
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

pub(super) fn read_connection() -> Result<Option<Connection>, ShellError> {
    let secret = match keychain()?.get_password() {
        Ok(secret) => secret,
        Err(keyring::Error::NoEntry) => return Ok(None),
        Err(error) => return Err(keychain_error(error)),
    };
    decode_connection(&Zeroizing::new(secret)).map(Some)
}

pub(super) fn decode_connection(secret: &str) -> Result<Connection, ShellError> {
    let mut connection: Connection =
        serde_json::from_str(secret).map_err(|_| invalid_saved_connection())?;
    let origin = service_origin(&connection.base_url).map_err(|_| invalid_saved_connection())?;
    // Only HTTPS pairing enrolls a native credential. A local pairing also pins its instance.
    let valid_credential = match connection.native_credential.as_deref() {
        Some(credential) => origin.scheme() == "https" && !credential.is_empty(),
        None => origin.scheme() == "http",
    };
    if connection.token.is_empty()
        || !valid_credential
        || (connection.local_instance_id.is_some()
            && !agent_daemon::is_local_endpoint_candidate(&origin))
    {
        return Err(invalid_saved_connection());
    }
    connection.base_url = origin.origin().ascii_serialization();
    Ok(connection)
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

pub(super) async fn save_connection<R: tauri::Runtime>(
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

/// Called after the keychain operation succeeds, with the connection commit lock held.
pub(super) async fn publish_connection<R: tauri::Runtime>(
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
    let login_problem = if connection
        .as_ref()
        .is_some_and(|paired| paired.local_instance_id.is_none())
    {
        agent_daemon::disable_login_startup(registrar).err()
    } else {
        None
    };
    daemon.set_saved_instance(connection.as_ref()).await;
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

pub(super) fn retry_login_startup_removal<R: tauri::Runtime>(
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

/// Queues a valid native pairing link and signals the main WebView when it exists.
pub(super) async fn receive_link<R: tauri::Runtime>(app: &tauri::AppHandle<R>, link: &str) -> bool {
    let Some(request) = pairing_request(link) else {
        return false;
    };
    let shell = app.state::<ShellState>();
    let mut state = shell.commit.lock().await;
    state.queue_pairing(request);
    if let Some(window) = app.get_webview_window("main") {
        let _ = PairingRequestAvailable.emit_to(app, EventTarget::webview("main"));
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
    true
}

#[tauri::command]
#[specta::specta]
pub(super) async fn pair_local_connection(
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
pub(super) async fn pair_remote_connection(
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

#[tauri::command]
#[specta::specta]
pub(super) async fn clear_connection(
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
    keychain_task(delete_connection).await?;
    let revoked_origin = match reason {
        ClearConnectionReason::Disconnect => None,
        ClearConnectionReason::Revoked => Some(scope.expected_origin),
    };
    Ok(publish_connection(&app, &mut state, None, revoked_origin, &*app.autolaunch()).await)
}

fn delete_connection() -> Result<(), ShellError> {
    match keychain()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(keychain_error(error)),
    }
}

fn is_invalid_record(error: &ShellError) -> bool {
    matches!(
        error,
        ShellError::Problem(ProblemBody {
            problem: ProblemKind::Shell(ShellSavedConnectionInvalid),
            ..
        })
    )
}

// Re-read under the connection commit lock. A repaired record wins over a stale reset request.
fn recover_connection(
    action: ConnectionLoadAction,
    read: impl FnOnce() -> Result<Option<Connection>, ShellError>,
    delete: impl FnOnce() -> Result<(), ShellError>,
) -> Result<Option<Connection>, ShellError> {
    match read() {
        Err(error) if action == ConnectionLoadAction::ResetInvalid && is_invalid_record(&error) => {
            delete()?;
            Ok(None)
        }
        result => result,
    }
}

#[tauri::command]
#[specta::specta]
pub(super) async fn retry_connection_load(
    webview: tauri::Webview,
    app: tauri::AppHandle,
    state: tauri::State<'_, ShellState>,
    action: ConnectionLoadAction,
) -> Result<BootstrapState, ShellError> {
    daemon_proxy::require_main(&webview)?;
    let mut state = state.commit.lock().await;
    let Some(problem) = state.load_problem() else {
        return Ok(state.bootstrap.clone());
    };
    if action == ConnectionLoadAction::ResetInvalid && !is_invalid_record(problem) {
        return Err(problem.clone());
    }
    let connection =
        keychain_task(move || recover_connection(action, read_connection, delete_connection))
            .await
            .inspect_err(|error| {
                if is_invalid_record(error) {
                    state.bootstrap.problem = Some(error.clone());
                }
            })?;
    let revoked = if connection.is_none() {
        state.bootstrap.revoked_origin.clone()
    } else {
        None
    };
    Ok(publish_connection(&app, &mut state, connection, revoked, &*app.autolaunch()).await)
}

#[tauri::command]
#[specta::specta]
pub(super) async fn retry_disable_local_login_startup(
    webview: tauri::Webview,
    app: tauri::AppHandle,
    state: tauri::State<'_, ShellState>,
) -> Result<BootstrapState, ShellError> {
    daemon_proxy::require_main(&webview)?;
    let mut state = state.commit.lock().await;
    retry_login_startup_removal(&app, &mut state.bootstrap, &*app.autolaunch())
}

#[tauri::command]
#[specta::specta]
pub(super) async fn pending_pairing_request<R: tauri::Runtime>(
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
pub(super) async fn resolve_pairing_request(
    webview: tauri::Webview,
    app: tauri::AppHandle,
    state: tauri::State<'_, ShellState>,
    daemon: tauri::State<'_, LocalDaemon>,
    id: uuid::Uuid,
    decision: PairingDecision,
) -> Result<Option<BootstrapState>, ShellError> {
    daemon_proxy::require_main(&webview)?;
    let (pending, proxy) = {
        let mut commit = state.commit.lock().await;
        let Some(pending) = commit.decide_pairing(id, decision)? else {
            return Ok(None);
        };
        let proxy = app.state::<CurrentProxy>().get();
        proxy.require_generation(pending.info.connection_generation)?;
        (pending, proxy)
    };
    let connection = daemon
        .exchange_pairing_link(pending.link, proxy.connection.as_ref())
        .await;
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

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use ConnectionLoadAction::{Reload, ResetInvalid};

    #[test]
    fn only_a_confirmed_reset_of_a_still_invalid_record_deletes_it() {
        let obsolete = || {
            decode_connection(r#"{"baseUrl":"https://daemon.example","token":"fixture"}"#).map(Some)
        };
        let never_delete =
            || -> Result<(), ShellError> { panic!("must not remove this credential") };
        assert!(recover_connection(Reload, obsolete, never_delete).is_err());
        let valid = || {
            Ok(Some(crate::saved_https_connection(
                "https://daemon.example",
                "fixture",
            )))
        };
        assert!(recover_connection(ResetInvalid, valid, never_delete)
            .unwrap()
            .is_some());
        assert!(recover_connection(ResetInvalid, || Ok(None), never_delete)
            .unwrap()
            .is_none());
        let unavailable = || ShellError::new(ShellKeychainUnavailable, "keychain locked");
        for result in [
            recover_connection(ResetInvalid, || Err(unavailable()), never_delete),
            recover_connection(ResetInvalid, obsolete, || Err(unavailable())),
        ] {
            let error = result.err().expect("keychain failure must propagate");
            assert_eq!(
                serde_json::to_value(error).unwrap()["code"],
                "shell_keychain_unavailable"
            );
        }
        let mut removed = false;
        assert!(recover_connection(ResetInvalid, obsolete, || {
            removed = true;
            Ok(())
        })
        .unwrap()
        .is_none());
        assert!(removed);
    }

    #[tokio::test]
    async fn failed_startup_blocks_pairing_until_recovery_advances_the_generation() {
        let profile = tempfile::tempdir().unwrap();
        let local = LocalDaemon::for_desktop(profile.path().into(), None, None)
            .info()
            .await;
        let initial = ConnectionGeneration::INITIAL;
        let mut state = ConnectionState {
            bootstrap: BootstrapState::initial(
                "1.2.3".into(),
                None,
                local.clone(),
                Some(invalid_saved_connection()),
                None,
            ),
            pending_pairing: None,
        };
        let origin = pairing_origin("https://daemon.example").unwrap();
        assert!(state.authorize_manual_pairing(initial, &origin).is_err());
        state.queue_pairing(
            pairing_request("metheus://pair?service=https://daemon.example&code=fixture").unwrap(),
        );
        let id = state.pending_pairing.as_ref().unwrap().info.id;
        assert!(state.decide_pairing(id, PairingDecision::Pair).is_err());
        assert!(state
            .decide_pairing(id, PairingDecision::Cancel)
            .unwrap()
            .is_none());
        state.bootstrap.replace_connection(None, local, None);
        assert!(state.load_problem().is_none());
        assert!(state.authorize_manual_pairing(initial, &origin).is_err());
        state
            .authorize_manual_pairing(state.bootstrap.connection_generation, &origin)
            .unwrap();
    }
}
