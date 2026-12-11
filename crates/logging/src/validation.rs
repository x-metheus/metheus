use chrono::{DateTime, Datelike, SecondsFormat, Utc};
use metheus_protocol::diagnostics::{DaemonDiagnostics, DiagnosticPanic};
use semver::Version;

pub(crate) const ERROR_LIMIT: usize = 50;
pub(crate) const INVALID: &str = "invalid";

pub(crate) fn error_code(value: &str) -> &str {
    if (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        value
    } else {
        INVALID
    }
}

pub(crate) fn target(value: &str) -> &str {
    let mut modules = value.split("::");
    let first_party = matches!(
        modules.next(),
        Some(
            "metheus"
                | "metheus_agent"
                | "metheus_agent_daemon"
                | "metheus_credential_redaction"
                | "metheus_daemon_core"
                | "metheus_daemon_instance"
                | "metheus_egress"
                | "metheus_logging"
                | "metheus_private_fs"
                | "metheus_protocol"
        )
    );
    if first_party && modules.all(module_identifier) {
        value
    } else {
        INVALID
    }
}

fn module_identifier(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// Preserve a semantic version or substitute the diagnostics `invalid` marker.
pub fn diagnostic_version(value: &str) -> &str {
    if Version::parse(value).is_ok() {
        value
    } else {
        INVALID
    }
}

pub(crate) fn utc_timestamp(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::AutoSi, true)
}

fn parse_timestamp(value: &str) -> Option<String> {
    let time = DateTime::parse_from_rfc3339(value).ok()?.to_utc();
    (0..=9999)
        .contains(&time.year())
        .then(|| utc_timestamp(time))
}

pub(crate) fn panic_location(value: &str) -> String {
    let Some((path, line)) = value.rsplit_once(':') else {
        return "redacted".into();
    };
    let path = path.replace('\\', "/");
    let path = path.strip_prefix("./").unwrap_or(&path);
    let is_source = [
        "apps/agent-daemon/",
        "apps/metheus/src-tauri/",
        "crates/agent/",
        // Renamed to private-fs; panic records from earlier builds keep this path.
        "crates/credential-files/",
        "crates/credential-redaction/",
        "crates/daemon-core/",
        "crates/daemon-instance/",
        "crates/egress/",
        "crates/logging/",
        "crates/private-fs/",
        "crates/protocol/",
    ]
    .iter()
    .any(|root| path.starts_with(root));
    if is_source
        && path.ends_with(".rs")
        && path.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && !matches!(part, "rustc" | "home" | "Users")
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        })
        && line.bytes().all(|byte| byte.is_ascii_digit())
        && let Ok(line) = line.parse::<std::num::NonZeroU32>()
    {
        return format!("{path}:{line}");
    }
    "redacted".into()
}

pub(crate) fn validate_panic(panic: DiagnosticPanic) -> Option<DiagnosticPanic> {
    Some(DiagnosticPanic {
        timestamp: parse_timestamp(&panic.timestamp)?,
        version: diagnostic_version(&panic.version).into(),
        location: panic_location(&panic.location),
    })
}

/// Revalidate diagnostics received from an Agent Daemon before exposing them to the WebView.
pub fn sanitize_daemon_diagnostics(diagnostics: &mut DaemonDiagnostics) {
    diagnostics.build_version = diagnostic_version(&diagnostics.build_version).into();
    diagnostics.recent_errors.retain_mut(|error| {
        let Some(timestamp) = parse_timestamp(&error.timestamp) else {
            return false;
        };
        error.timestamp = timestamp;
        error.error_code = error_code(&error.error_code).into();
        error.target = target(&error.target).into();
        true
    });
    let excess = diagnostics.recent_errors.len().saturating_sub(ERROR_LIMIT);
    diagnostics.recent_errors.drain(..excess);
    diagnostics.last_panic = diagnostics.last_panic.take().and_then(validate_panic);
}
