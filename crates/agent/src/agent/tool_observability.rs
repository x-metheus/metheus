//! Record tool settlements for corrections and execution activity for the daemon log.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use metheus_daemon_core::store::recovery::dispatch::{DispatchError, Settlement};
use metheus_protocol::{Problem, ProblemKind};
use rig_core::effect::{Answered, Disposition, EffectId, EffectRecord};
use rig_core::error::ErrorKind;
use rig_core::tool::{ExitStatus, ToolErrorKind, ToolExecutionError, ToolResult};
use rig_harness::prelude::*;
use uuid::Uuid;

use super::conversation::{BotAgent, owning_bot};
use super::execution::Target;
use metheus_daemon_core::activity_problems;
use metheus_daemon_core::desktop_tools::DesktopApproval;
use metheus_daemon_core::logging::{Activity, ActivityKind, DestinationKind, TerminalStatus};
use metheus_protocol::operation::OperationKind;

/// Rig's CallRef is the assistant MessageId and the tool's index in that reply.
/// Keep the receipts on the Agent that owns those conversation-local identities.
#[derive(Component, Default)]
pub(super) struct Receipts(pub(super) HashMap<CallRef, Settlement>);

/// The dispatch owner can settle a mutation even when its response is
/// useful model feedback. Keep that evidence on this invocation alone.
#[derive(Component, Clone, Default)]
pub(super) struct DispatchReceipt(pub(super) Arc<OnceLock<Settlement>>);

fn settlement(record: &EffectRecord, interrupted: Option<&Interrupted>) -> Settlement {
    if !matches!(
        record.disposition,
        Disposition::Ran | Disposition::AnsweredBeforeStart
    ) {
        return Settlement::Unknown;
    }
    // Use the original answer, before any model-facing review or compression.
    let result = match interrupted {
        Some(Interrupted::Started) => return Settlement::Unknown,
        Some(Interrupted::Settled(result)) => result,
        None => match &record.outcome {
            Ok(Answered::ToolResult { result }) => result,
            Err(report) if report.refusal => return refusal(report.code.as_deref()),
            _ => return Settlement::Unknown,
        },
    };
    if result.is_success() {
        if record.disposition == Disposition::AnsweredBeforeStart && interrupted.is_none() {
            // A gate can supply synthetic feedback without an execution receipt.
            return Settlement::Unknown;
        }
        // Host shells can return usable output even on a timeout or signal.
        // Only a normal exit is completed in host_tools::shell::settlement.
        return match record
            .published
            .as_ref()
            .map(|facts| facts.get::<ExitStatus>())
        {
            None | Some(Ok(None | Some(ExitStatus::Exited(_)))) => Settlement::Completed,
            _ => Settlement::Unknown,
        };
    }
    if let Some(error) = result.refusal() {
        return refusal(error.code());
    }
    if result.is_skipped() {
        return Settlement::Rejected;
    }
    Settlement::Unknown
}

fn refusal(refusal_code: Option<&str>) -> Settlement {
    // A failed guard settlement or a lost handler task (BoundTool::serve)
    // also travels through Rig as a refusal, potentially after dispatch.
    if refusal_code == Some(DispatchError::OutcomeUnknown.code())
        || refusal_code == Some("effect_storage_unavailable")
    {
        Settlement::Unknown
    } else {
        Settlement::Rejected
    }
}

type SettledReplyCalls = (Added<Settled>, With<InReply>);
type ReceiptEvidence = (
    &'static Effect,
    &'static ForAgent,
    Option<&'static Interrupted>,
    Option<&'static DispatchReceipt>,
);

/// Commit writes records before the next request is prepared, sometimes in this
/// very pass. Unlike activity logging, this includes calls that never started.
pub(super) fn capture_receipts(
    calls: Query<ReceiptEvidence, SettledReplyCalls>,
    mut records: MessageReader<EffectRecorded>,
    mut agents: Query<&mut Receipts>,
) {
    let replies: HashMap<_, _> = records
        .read()
        // A replacement owns the superseded call's place in the reply.
        .filter(|EffectRecorded(record)| record.disposition != Disposition::Superseded)
        .filter_map(|EffectRecorded(record)| Some((record.id, (record.call?, record))))
        .collect();
    for (effect, &ForAgent(agent), interrupted, dispatch) in &calls {
        if let Some(&(at, record)) = replies.get(&effect.id())
            && let Ok(mut receipts) = agents.get_mut(agent)
        {
            let evidence = dispatch
                .and_then(|receipt| receipt.0.get().copied())
                .unwrap_or_else(|| settlement(record, interrupted));
            receipts.0.insert(at, evidence);
        }
    }
}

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
