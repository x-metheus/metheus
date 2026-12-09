//! Allowlisted diagnostics contracts shared by the Agent Daemon and desktop.

use serde::{Deserialize, Serialize};
use specta::Type;

/// One recent first-party error event, with its stable code and no message text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticError {
    /// Stable error code or `invalid` if it fails validation.
    pub error_code: String,
    /// First-party tracing target or `invalid` if it fails validation.
    pub target: String,
    /// UTC event time in RFC 3339 format.
    pub timestamp: String,
}

/// The most recent panic recorded by the process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticPanic {
    /// UTC panic time in RFC 3339 format.
    pub timestamp: String,
    /// Build version of the process that panicked.
    pub version: String,
    /// Workspace-relative `file:line`, or `redacted`.
    pub location: String,
}

/// Response to paired `GET /diagnostics` with the current protocol header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DaemonDiagnostics {
    /// Release version embedded in this binary, or the crate version in development.
    pub build_version: String,
    pub protocol_version: u32,
    /// Rust target operating system, such as `macos`, `linux`, or `windows`.
    pub os: String,
    /// macOS product version, Windows build version, or Linux kernel release number when available.
    pub os_version: Option<String>,
    /// Rust target architecture, such as `aarch64` or `x86_64`.
    pub arch: String,
    /// Whole seconds elapsed since the daemon began startup.
    pub uptime_seconds: u32,
    /// Up to 50 recent coded errors. Empty until diagnostics capture is installed.
    pub recent_errors: Vec<DiagnosticError>,
    /// Null when no panic has been recorded.
    pub last_panic: Option<DiagnosticPanic>,
}

/// Diagnostics for the desktop process, independent of its Agent Daemon connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DesktopDiagnostics {
    pub app_version: String,
    pub protocol_version: u32,
    /// Rust target operating system, such as `macos`, `linux`, or `windows`.
    pub os: String,
    /// macOS product version, Windows build version, or Linux kernel release number when available.
    pub os_version: Option<String>,
    /// Rust target architecture, such as `aarch64` or `x86_64`.
    pub arch: String,
    /// Up to 50 recent coded errors. Empty until diagnostics capture is installed.
    pub recent_errors: Vec<DiagnosticError>,
    /// Null when no panic has been recorded.
    pub last_panic: Option<DiagnosticPanic>,
}
