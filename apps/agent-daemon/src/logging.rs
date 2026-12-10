//! Agent Daemon log destination selection and allowlisted activity events.

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use metheus_daemon_instance::DaemonHomeError;
use metheus_protocol::ProblemKind;
use uuid::Uuid;

use crate::store::InvalidTimelineItem;
use crate::store::schema::{BackupOperation, OpenError};

pub(super) fn init(
    directory: Option<std::io::Result<PathBuf>>,
    diagnostics: &metheus_logging::Diagnostics,
) {
    let (file, error) = match directory {
        Some(Ok(directory)) => (Some(directory.join("agent-daemon.log")), None),
        Some(Err(error)) => (None, Some(error.kind())),
        None => (None, None),
    };
    metheus_logging::init(
        env!("CARGO_CRATE_NAME"),
        metheus_logging::Destination {
            file: file.as_deref(),
            always_stderr: false,
        },
        diagnostics,
    );
    if let Some(kind) = error {
        tracing::warn!(
            error_code = "log_open_failed",
            ?kind,
            "runtime log file unavailable"
        );
    }
}

/// Give dynamic tool names and user-authored titles a fixed label. Their contents can be secrets.
pub(crate) fn tool_name(name: &str) -> &'static str {
    match name {
        "shell" => "shell",
        "read" => "read",
        "edit" => "edit",
        "write" => "write",
        "desktop_read" => "desktop_read",
        "desktop_edit" => "desktop_edit",
        "desktop_write" => "desktop_write",
        "desktop_shell" => "desktop_shell",
        "http_request" => "http_request",
        "vault_list" => "vault_list",
        "mcp_call" => "mcp_call",
        "attach_images" => "attach_images",
        "ask_question" => "ask_question",
        "recall" => "recall",
        "scheduled_tasks" => "scheduled_tasks",
        "request_credential" => "request_credential",
        _ => "tool",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ActivityKind {
    Tool,
    Subagent,
    Precheck,
    ScheduledTask,
}

impl ActivityKind {
    fn label(self) -> &'static str {
        match self {
            Self::Tool => "tool",
            Self::Subagent => "subagent",
            Self::Precheck => "precheck",
            Self::ScheduledTask => "scheduled_task",
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum DestinationKind {
    Daemon,
    Desktop,
    Http,
    Mcp,
    Model,
}

impl DestinationKind {
    fn label(self) -> &'static str {
        match self {
            Self::Daemon => "daemon",
            Self::Desktop => "desktop",
            Self::Http => "http",
            Self::Mcp => "mcp",
            Self::Model => "model",
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum TerminalStatus {
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

impl TerminalStatus {
    fn label(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }
}

/// One execution's allowlisted log fields. Drop covers cancellation and abandoned work.
pub(crate) struct Activity {
    bot: Uuid,
    correlation_id: Uuid,
    kind: ActivityKind,
    name: &'static str,
    destination: DestinationKind,
    start: Option<Instant>,
}

impl Activity {
    pub(crate) fn start(
        bot: Uuid,
        correlation_id: Uuid,
        kind: ActivityKind,
        name: &str,
        destination: DestinationKind,
    ) -> Self {
        let name = activity_name(kind, name);
        log_activity_start(bot, correlation_id, kind, name, destination);
        Self {
            bot,
            correlation_id,
            kind,
            name,
            destination,
            start: Some(Instant::now()),
        }
    }

    pub(crate) fn finish(mut self, status: TerminalStatus, problem: Option<&ProblemKind>) {
        self.log_completion(status, problem);
    }

    fn log_completion(&mut self, status: TerminalStatus, problem: Option<&ProblemKind>) {
        let Some(start) = self.start.take() else {
            return;
        };
        // Serialize just the typed code. Problem bodies, parameters, and output are never log fields.
        let problem = problem.and_then(|problem| serde_json::to_value(problem).ok());
        let error_code = problem
            .as_ref()
            .and_then(|problem| problem["code"].as_str());
        tracing::debug!(
            bot = %self.bot, correlation_id = %self.correlation_id,
            activity_kind = self.kind.label(), activity_name = self.name,
            destination_kind = self.destination.label(), duration_ms = start.elapsed().as_millis() as u64,
            terminal_status = status.label(), error_code, "Activity completed"
        );
    }
}

impl Drop for Activity {
    fn drop(&mut self) {
        self.log_completion(TerminalStatus::Cancelled, None);
    }
}

fn activity_name(kind: ActivityKind, name: &str) -> &'static str {
    match kind {
        ActivityKind::Tool => tool_name(name),
        _ => kind.label(),
    }
}

fn log_activity_start(
    bot: Uuid,
    correlation_id: Uuid,
    kind: ActivityKind,
    name: &'static str,
    destination: DestinationKind,
) {
    tracing::debug!(
        %bot, %correlation_id, activity_kind = kind.label(), activity_name = name,
        destination_kind = destination.label(), "Activity started"
    );
}

type ActivityKey = (Uuid, Uuid, ActivityKind);

/// Keeps start times for activity whose settlement crosses a task or writer boundary.
#[derive(Clone, Default)]
pub(crate) struct Activities(Arc<Mutex<HashMap<ActivityKey, Activity>>>);

impl Activities {
    pub(crate) fn start(
        &self,
        bot: Uuid,
        id: Uuid,
        kind: ActivityKind,
        name: &str,
        destination: DestinationKind,
    ) {
        let name = activity_name(kind, name);
        {
            let mut activities = self.0.lock().expect("activity lock poisoned");
            let std::collections::hash_map::Entry::Vacant(entry) =
                activities.entry((bot, id, kind))
            else {
                return;
            };
            entry.insert(Activity {
                bot,
                correlation_id: id,
                kind,
                name,
                destination,
                start: Some(Instant::now()),
            });
        }
        log_activity_start(bot, id, kind, name, destination);
    }

    pub(crate) fn finish(
        &self,
        bot: Uuid,
        id: Uuid,
        kind: ActivityKind,
        status: TerminalStatus,
        problem: Option<&ProblemKind>,
    ) -> bool {
        let activity = self
            .0
            .lock()
            .expect("activity lock poisoned")
            .remove(&(bot, id, kind));
        if let Some(activity) = activity {
            activity.finish(status, problem);
            true
        } else {
            false
        }
    }

    pub(crate) fn discard_bot(&self, bot: Uuid) {
        let cancelled: Vec<_> = self
            .0
            .lock()
            .expect("activity lock poisoned")
            .extract_if(|(owner, _, _), _| *owner == bot)
            .collect();
        drop(cancelled);
    }

    pub(crate) fn cancel_run(&self, run: Uuid) {
        let cancelled: Vec<_> = self
            .0
            .lock()
            .expect("activity lock poisoned")
            .extract_if(|(_, id, kind), _| *kind == ActivityKind::ScheduledTask && *id == run)
            .collect();
        drop(cancelled);
    }
}

/// Time an ordering barrier or direct store call on the Agent schedule.
pub(crate) fn agent_wait<T>(operation: &'static str, wait: impl FnOnce() -> T) -> T {
    const SLOW_WAIT: Duration = Duration::from_millis(100);
    let start = Instant::now();
    let result = wait();
    let elapsed = start.elapsed();
    if elapsed > SLOW_WAIT {
        tracing::warn!(
            code = "agent_slow_wait",
            operation,
            elapsed_ms = elapsed.as_millis() as u64,
            "Synchronous wait on the Agent schedule exceeded 100 ms"
        );
    }
    result
}

pub(super) fn startup_failure(error: &anyhow::Error) {
    const MESSAGE: &str = "Agent Daemon startup failed";
    if let Some(open_error) = error.downcast_ref::<OpenError>() {
        let error_code = open_error.code();
        match open_error {
            OpenError::SchemaTooNew {
                found_version,
                supported_version,
            } => tracing::error!(error_code, found_version, supported_version, "{MESSAGE}"),
            OpenError::SchemaUnversioned {
                application_id,
                found_version,
            } => tracing::error!(error_code, application_id, found_version, "{MESSAGE}"),
            OpenError::MigrationFailed {
                from,
                to,
                backup_path,
                cause,
            } => {
                let (sqlite_code, io_kind) = cause_codes(cause);
                let vault_code = cause
                    .downcast_ref::<crate::store::vault::ProtectionError>()
                    .map(|cause| cause.diagnostic().0);
                tracing::error!(
                    error_code,
                    vault_code,
                    from,
                    to,
                    backup_path = backup_path
                        .as_ref()
                        .map(|path| tracing::field::display(path.display())),
                    ?sqlite_code,
                    ?io_kind,
                    "{MESSAGE}"
                );
            }
            OpenError::BackupFailed(cause) | OpenError::BackupPermissionsFailed(cause) => {
                let operation = cause
                    .downcast_ref::<BackupOperation>()
                    .map(|operation| operation.0);
                let (sqlite_code, io_kind) = cause_codes(cause);
                tracing::error!(error_code, operation, ?sqlite_code, ?io_kind, "{MESSAGE}");
            }
            OpenError::OpenFailed(_) => failure(error_code, MESSAGE, error),
        }
        return;
    }
    if let Some(error) = error.downcast_ref::<crate::store::vault::ProtectionError>() {
        let (error_code, _, remedy) = error.diagnostic();
        tracing::error!(error_code, remedy, "{MESSAGE}");
        return;
    }
    let error_code = error
        .downcast_ref::<DaemonHomeError>()
        .map(DaemonHomeError::code)
        .or_else(|| error.downcast_ref::<&str>().copied())
        .unwrap_or("startup_failed");
    failure(error_code, MESSAGE, error);
}

pub(crate) fn failure(error_code: &str, message: &str, error: &anyhow::Error) {
    let (sqlite_code, io_kind) = cause_codes(error);
    // Raw database diagnostics can include submitted values. Log typed causes and static context.
    let sqlite_reason = error.chain().find_map(|cause| {
        use rusqlite::Error;
        match cause.downcast_ref::<Error>()? {
            Error::FromSqlConversionFailure(..) | Error::InvalidColumnType(..) => {
                Some("unexpected stored value type")
            }
            Error::ToSqlConversionFailure(..) => Some("could not encode a stored value"),
            Error::IntegralValueOutOfRange(..) => Some("stored integer out of range"),
            Error::Utf8Error(..) => Some("stored text is not UTF-8"),
            Error::QueryReturnedNoRows => Some("expected row missing"),
            _ => None,
        }
    });
    let json_kind = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<serde_json::Error>())
        .map(serde_json::Error::classify);
    let worker_cause = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<tokio::task::JoinError>())
        .map(|error| {
            if error.is_panic() {
                "panicked"
            } else {
                "cancelled"
            }
        });
    let invalid_timeline_position = error
        .downcast_ref::<InvalidTimelineItem>()
        .map(|error| error.position);
    let context = error.downcast_ref::<&'static str>();
    tracing::error!(
        error_code,
        ?sqlite_code,
        ?sqlite_reason,
        ?io_kind,
        ?json_kind,
        ?worker_cause,
        ?invalid_timeline_position,
        ?context,
        "{message}"
    );
}

fn cause_codes(error: &anyhow::Error) -> (Option<rusqlite::ErrorCode>, Option<std::io::ErrorKind>) {
    let sqlite_code = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<rusqlite::Error>())
        .and_then(rusqlite::Error::sqlite_error_code);
    let io_kind = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<std::io::Error>())
        .map(std::io::Error::kind);
    (sqlite_code, io_kind)
}
