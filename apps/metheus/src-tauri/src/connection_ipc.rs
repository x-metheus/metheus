//! Credential-free Agent Daemon connection metadata and its Tauri IPC bindings.

use metheus_protocol::{diagnostics::DaemonDiagnostics, Problem, ProblemBody};
use metheus_protocol::{MIN_DAEMON_PROTOCOL_VERSION, PROTOCOL_VERSION};
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::{Runtime, State, Webview};

use crate::{
    agent_daemon, application_menu, connection, daemon_proxy, desktop_tools, mcp_oauth_callback,
    notifications, remote_images, shell_error::ShellError, Connection, ShellState,
};

/// Monotonic within one App process. A decimal string on the wire preserves all 64 bits in JavaScript.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Type,
)]
#[serde(into = "String", try_from = "String")]
pub(super) struct ConnectionGeneration(u64);

impl ConnectionGeneration {
    pub(super) const INITIAL: Self = Self(0);

    pub(super) fn next(self) -> Self {
        Self(
            self.0
                .checked_add(1)
                .expect("connection generation exhausted"),
        )
    }
}

impl From<ConnectionGeneration> for String {
    fn from(generation: ConnectionGeneration) -> Self {
        generation.0.to_string()
    }
}

impl TryFrom<String> for ConnectionGeneration {
    type Error = std::num::ParseIntError;

    fn try_from(generation: String) -> Result<Self, Self::Error> {
        generation.parse().map(Self)
    }
}

/// Pins a request to one pairing at a canonical Agent Daemon origin.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(super) struct ConnectionScope {
    pub(super) expected_origin: String,
    pub(super) connection_generation: ConnectionGeneration,
}

/// A caller-generated UUID for one cancellable request or stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(transparent)]
pub(super) struct CancellationId(#[specta(type = String)] uuid::Uuid);

/// Identifies a request or stream to cancel within its original connection scope.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(super) struct CancellationHandle {
    #[serde(flatten)]
    pub(super) scope: ConnectionScope,
    pub(super) cancellation_id: CancellationId,
}

/// Local Agent Daemon address, desktop lifecycle preference and attachment ownership.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(super) struct LocalDaemonInfo {
    pub(super) base_url: String,
    /// No mode and no problem indicate legacy launch-on-open behavior.
    pub(super) mode: Option<agent_daemon::LocalLifecycleMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) problem: Option<ShellError>,
    pub(super) paired: bool,
    pub(super) managed: bool,
}

/// The desktop protocol version and the oldest Agent Daemon it supports.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
struct DaemonProtocol {
    version: u32,
    min_daemon_version: u32,
}

/// Connection metadata shared with the main WebView.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(super) struct BootstrapState {
    app_version: String,
    paired: bool,
    /// Canonical active origin, with a null value when unpaired.
    pub(super) base_url: Option<String>,
    pub(super) connection_generation: ConnectionGeneration,
    pub(super) local_daemon: LocalDaemonInfo,
    protocol: DaemonProtocol,
    pub(super) problem: Option<ShellError>,
    pub(super) revoked_origin: Option<String>,
    preferred_languages: Vec<String>,
    macos: bool,
}

impl BootstrapState {
    pub(super) fn initial(
        app_version: String,
        connection: Option<&Connection>,
        local_daemon: LocalDaemonInfo,
        problem: Option<ShellError>,
        revoked_origin: Option<String>,
    ) -> Self {
        let problem = problem.or_else(|| revoked_origin.as_ref().map(|_| revoked_problem()));
        Self {
            app_version,
            paired: connection.is_some(),
            base_url: connection.map(|saved| saved.base_url.clone()),
            connection_generation: ConnectionGeneration::INITIAL,
            local_daemon,
            protocol: DaemonProtocol {
                version: PROTOCOL_VERSION,
                min_daemon_version: MIN_DAEMON_PROTOCOL_VERSION,
            },
            problem,
            revoked_origin,
            preferred_languages: sys_locale::get_locales().collect(),
            macos: cfg!(target_os = "macos"),
        }
    }

    pub(super) fn replace_connection(
        &mut self,
        connection: Option<&Connection>,
        local_daemon: LocalDaemonInfo,
        revoked_origin: Option<String>,
    ) {
        self.paired = connection.is_some();
        self.base_url = connection.map(|saved| saved.base_url.clone());
        self.connection_generation = self.connection_generation.next();
        self.local_daemon = local_daemon;
        self.problem = revoked_origin.as_ref().map(|_| revoked_problem());
        self.revoked_origin = revoked_origin;
    }
}

fn revoked_problem() -> ShellError {
    ShellError::Problem(ProblemBody::new(
        Problem::DevicePairingRequired,
        "This device must pair with the Agent Daemon again".into(),
    ))
}

/// A complete connection snapshot for the new generation after pair, switch, or disconnect.
#[derive(Debug, Clone, Serialize, Type, tauri_specta::Event)]
#[serde(transparent)]
pub(super) struct ConnectionChanged(pub(super) BootstrapState);

/// Read the latest committed native connection metadata.
#[tauri::command]
#[specta::specta]
pub(super) async fn bootstrap<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, ShellState>,
) -> Result<BootstrapState, ShellError> {
    daemon_proxy::require_main(&webview)?;
    Ok(state.commit.lock().await.bootstrap.clone())
}

pub(super) fn bindings() -> tauri_specta::Builder<tauri::Wry> {
    tauri_specta::Builder::new()
        .commands(tauri_specta::collect_commands![
            bootstrap::<tauri::Wry>,
            crate::diagnostics::desktop_diagnostics::<tauri::Wry>,
            crate::logging::folders::open_log_folder::<tauri::Wry>,
            daemon_proxy::daemon_json_request::<tauri::Wry>,
            daemon_proxy::attachments::preview_daemon_attachment::<tauri::Wry>,
            daemon_proxy::attachments::open_daemon_attachment::<tauri::Wry>,
            daemon_proxy::attachments::cancel_daemon_upload::<tauri::Wry>,
            daemon_proxy::attachments::upload::upload_daemon_attachment::<tauri::Wry>,
            daemon_proxy::attachments::upload::write_daemon_upload_chunk::<tauri::Wry>,
            daemon_proxy::attachments::download_daemon_attachment::<tauri::Wry>,
            daemon_proxy::sse::stream_daemon_events::<tauri::Wry>,
            daemon_proxy::screen::watch_bot_screen::<tauri::Wry>,
            daemon_proxy::screen::write_bot_screen::<tauri::Wry>,
            daemon_proxy::sse::acknowledge_daemon_stream::<tauri::Wry>,
            daemon_proxy::probe_daemon_protocol::<tauri::Wry>,
            daemon_proxy::register_daemon_request::<tauri::Wry>,
            daemon_proxy::cancel_daemon_request::<tauri::Wry>,
            connection::pair_local_connection,
            connection::pair_remote_connection,
            connection::clear_connection,
            crate::open_browser::<tauri::Wry>,
            connection::retry_connection_load,
            connection::retry_disable_local_login_startup,
            connection::pending_pairing_request::<tauri::Wry>,
            connection::resolve_pairing_request,
            remote_images::save_remote_image,
            crate::updates::app_update_state::<tauri::Wry>,
            crate::updates::check_for_app_update::<tauri::Wry>,
            crate::updates::install_update::<tauri::Wry>,
            crate::updates::resolve_install_recovery::<tauri::Wry>,
            crate::updates::set_automatic_update_checks::<tauri::Wry>,
            agent_daemon::ensure_local_daemon,
            agent_daemon::set_local_daemon_mode,
            desktop_tools::set_desktop_tools_enabled,
            desktop_tools::set_native_display_language,
            agent_daemon::local_daemon_pairing_code,
            mcp_oauth_callback::prepare_mcp_oauth_callback,
            mcp_oauth_callback::receive_mcp_oauth_callback,
            mcp_oauth_callback::cancel_mcp_oauth_callback,
            notifications::show_device_notification,
            application_menu::set_application_menu_labels,
        ])
        .events(tauri_specta::collect_events![
            ConnectionChanged,
            connection::PairingRequestAvailable,
            notifications::DeviceNotificationOpened,
            application_menu::AboutRequested,
            crate::updates::UpdateStateChanged,
        ])
        .typ::<CancellationHandle>()
        .typ::<DaemonDiagnostics>()
        .error_handling(tauri_specta::ErrorHandlingMode::Result)
        // Match the protocol problem snapshot's unified Serde representation.
        .disable_serde_phases()
}
