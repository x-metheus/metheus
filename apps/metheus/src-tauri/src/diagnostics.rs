//! Diagnostics for the desktop process.

use std::env::consts;

use metheus_logging::os_version;
use metheus_protocol::diagnostics::DesktopDiagnostics;
use metheus_protocol::PROTOCOL_VERSION;
use tauri::{Manager, Runtime, State, Webview};

use crate::{daemon_proxy, shell_error::ShellError};

/// Read desktop diagnostics from the main WebView, regardless of pairing state.
#[tauri::command]
#[specta::specta]
pub(super) fn desktop_diagnostics<R: Runtime>(
    webview: Webview<R>,
    diagnostics: State<'_, metheus_logging::Diagnostics>,
) -> Result<DesktopDiagnostics, ShellError> {
    daemon_proxy::require_main(&webview)?;
    Ok(DesktopDiagnostics {
        app_version: webview.package_info().version.to_string(),
        protocol_version: PROTOCOL_VERSION,
        os: consts::OS.into(),
        os_version: os_version(),
        arch: consts::ARCH.into(),
        recent_errors: diagnostics.recent_errors(),
        last_panic: diagnostics.last_panic(),
    })
}
