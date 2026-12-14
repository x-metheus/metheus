//! Record Rig tool execution in the daemon's structured log.

use std::collections::HashMap;

use metheus_protocol::{Problem, ProblemKind};
use rig_core::effect::{Answered, Disposition, EffectId};
use rig_core::error::ErrorKind;
use rig_core::tool::{ToolErrorKind, ToolExecutionError, ToolResult};
use rig_harness::prelude::*;
use uuid::Uuid;

use super::conversation::{BotAgent, owning_bot};
use super::execution::Target;
use metheus_daemon_core::activity_problems;
use metheus_daemon_core::desktop_tools::DesktopApproval;
use metheus_daemon_core::logging::{Activity, ActivityKind, DestinationKind, TerminalStatus};
use metheus_protocol::operation::OperationKind;

struct Execution {
    bot: Uuid,
    credential_request: bool,
    operation: Option<OperationKind>,
    activity: Activity,
    desktop_approval: Option<DesktopApproval>,
}

#[derive(Default, Resource)]
pub(super) struct ToolExecutions(HashMap<EffectId, Execution>);

const RECOVERY_GUIDANCE: &str = "After tool or Subagent failure, continue, ask, or explain in Chat. \
    For missing saved credentials, direct the user to the Credential Vault in Desktop Settings. \
    Renew expired one-time credentials with a Credential Request. For unknown outcomes, \
    verify external state or consult the user in Chat. Repeating requires fresh approval.";

pub(super) fn add(app: &mut App) {
    app.init_resource::<ToolExecutions>()
        .add_observer(started)
        .add_observer(|added: On<Add<BotAgent>>, mut commands: Commands| {
            commands.spawn((
                PromptSection::new(
                    PromptSection::ORDER_ROLE + 3,
                    "tool_recovery",
                    RECOVERY_GUIDANCE,
                ),
                SectionOf(added.entity),
            ));
        });
}

fn started(
    started: On<Add<Started>>,
    calls: Query<(&Effect, &ForAgent, &ToolRequest, Option<&Target>)>,
    agents: Query<(Option<&BotAgent>, Option<&SpawnedBy>)>,
    mut executions: ResMut<ToolExecutions>,
    mut status: super::activity_status::ToolStarts,
) {
    let Ok((effect, &ForAgent(agent), request, target)) = calls.get(started.entity) else {
        return;
    };
    let name = request.call.function.name.as_str();
    if agents.get(agent).is_ok_and(|(root, _)| root.is_some()) {
        status.select(started.entity, agent, effect, name);
    }
    // MCP logs its actual dispatch inside the registry.
    if name == metheus_daemon_core::mcp::CALL {
        return;
    }
    let Some(bot) = owning_bot(agent, &agents) else {
        return;
    };
    let operation = super::execution::operation(name);
    let target = target.filter(|target| target.device().is_some());
    let destination = if target.is_some() {
        DestinationKind::Desktop
    } else if name == super::http_request::REQUEST {
        DestinationKind::Http
    } else {
        DestinationKind::Daemon
    };
    executions
        .0
        .entry(effect.id())
        .or_insert_with(|| Execution {
            bot,
            credential_request: name == super::credential_requests::NAME,
            operation,
            activity: Activity::start(
                bot,
                Uuid::new_v4(),
                ActivityKind::Tool,
                operation.map(OperationKind::name).unwrap_or(name),
                destination,
            ),
            desktop_approval: target.map(|target| target.approval.clone()),
        });
}

pub(super) fn discard_bot(world: &mut World, bot: Uuid) {
    world
        .resource_mut::<ToolExecutions>()
        .0
        .retain(|_, execution| {
            if execution.bot != bot {
                return true;
            }
            if let Some(approval) = &execution.desktop_approval {
                approval.cancel();
            }
            false
        });
}

pub(super) fn settled(
    mut records: MessageReader<EffectRecorded>,
    mut executions: ResMut<ToolExecutions>,
) {
    for EffectRecorded(record) in records.read() {
        let Some(execution) = executions.0.remove(&record.id) else {
            continue;
        };
        let outcome = record.reviewed.as_ref().unwrap_or(&record.outcome);
        let (status, problem) = if matches!(
            record.disposition,
            Disposition::Cancelled | Disposition::Superseded | Disposition::AnsweredWhileRunning
        ) {
            if execution.credential_request {
                (
                    TerminalStatus::Interrupted,
                    Some(Problem::ToolCredentialCaptureInterrupted),
                )
            } else if execution
                .desktop_approval
                .is_some_and(|approval| approval.cancel())
            {
                (
                    TerminalStatus::Interrupted,
                    Some(Problem::ToolDesktopOutcomeUnknown),
                )
            } else {
                (TerminalStatus::Cancelled, None)
            }
        } else {
            match outcome {
                Ok(Answered::ToolResult { result }) => tool_result(&execution, result),
                Err(report) => {
                    let kind = match report.kind {
                        ErrorKind::Tool(kind) => kind,
                        ErrorKind::Denied => ToolErrorKind::PermissionDenied,
                        ErrorKind::Timeout => ToolErrorKind::Timeout,
                        _ => ToolErrorKind::Other,
                    };
                    (TerminalStatus::Failed, Some(tool_problem(kind)))
                }
                _ => (TerminalStatus::Failed, Some(Problem::ToolFailed)),
            }
        };
        execution
            .activity
            .finish(status, problem.map(ProblemKind::Daemon).as_ref());
    }
}

fn tool_result(execution: &Execution, result: &ToolResult) -> (TerminalStatus, Option<Problem>) {
    if result.is_skipped() {
        return (TerminalStatus::Cancelled, None);
    }
    if result.is_success() {
        let status = if execution.operation == Some(OperationKind::Shell) {
            result
                .output()
                .as_text()
                .and_then(|text| rig_harness::rig_tools::split_status(text).1)
        } else {
            None
        };
        return match status {
            None | Some("[exit code 0]") => (TerminalStatus::Completed, None),
            Some(status) => {
                let exit_code = status
                    .strip_prefix("[exit code ")
                    .and_then(|code| code.strip_suffix(']'))
                    .and_then(|code| code.parse().ok());
                let problem = exit_code.map_or(Problem::ToolFailed, |exit_code| {
                    Problem::ToolCommandFailed { exit_code }
                });
                (TerminalStatus::Failed, Some(problem))
            }
        };
    }
    let status = if execution.desktop_approval.is_some()
        && (result.is_error_kind(ToolErrorKind::Cancelled)
            || result.is_error_kind(ToolErrorKind::Network))
    {
        TerminalStatus::Interrupted
    } else {
        TerminalStatus::Failed
    };
    let error = result.error().or_else(|| result.refusal());
    let kind = error.map_or(ToolErrorKind::Other, |error| error.kind());
    let problem = error
        .and_then(ToolExecutionError::code)
        .and_then(activity_problems::credential_problem_code)
        .unwrap_or_else(|| tool_problem(kind));
    (status, Some(problem))
}

fn tool_problem(kind: ToolErrorKind) -> Problem {
    match kind {
        ToolErrorKind::InvalidArgs => Problem::ToolInvalidArguments,
        ToolErrorKind::Timeout => Problem::ToolTimedOut,
        ToolErrorKind::Cancelled => Problem::ToolCancelled,
        ToolErrorKind::NotFound => Problem::ToolNotFound,
        ToolErrorKind::PermissionDenied => Problem::ToolPermissionDenied,
        ToolErrorKind::RateLimited => Problem::ToolRateLimited,
        ToolErrorKind::Provider => Problem::ToolProviderFailed,
        ToolErrorKind::Network => Problem::ToolNetworkFailed,
        ToolErrorKind::Other => Problem::ToolFailed,
    }
}
