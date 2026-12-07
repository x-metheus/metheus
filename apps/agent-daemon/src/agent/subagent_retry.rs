//! Capture failed Subagent work and start a fresh execution after confirmation.

use std::sync::mpsc as sync;

use metheus_protocol::Problem;
use rig_basics::subagents::{
    Environment, MESSAGE, Report, Role, SpawnSubagent, SpawnedAgent, TASK, WAIT,
};
use rig_core::effect::Answered;
use rig_core::error::{ErrorKind, ErrorReport};
use rig_core::tool::ToolResult;
use rig_harness::prelude::*;
use tokio::sync::mpsc;
use uuid::Uuid;

use super::autonomous_tasks::BUDGET_EXHAUSTED;
use super::conversation::{BotAgent, ConversationTools};
use super::execution_permissions::{ExecutionScope, ExecutionScopes, PermissionMode};
use super::http_request::{self, scheduled_credential_failure};
use super::memory::LiveSources;
use super::reply_images;
use super::scheduled_tasks::{self, FINDINGS_PROMPT, ScheduledRun, discard_report};
use super::staged_reply::{self, CARD_TOOLS, StagedReply};
use super::tool_progress::owning_bot;
use crate::api::{ApiError, ConversationCommand, writer_unavailable};
use crate::desktop_tools::DESKTOP_SHELL;
use crate::logging::agent_wait;
use crate::store::scheduled_tasks::{INVALID_FINDINGS, Published, Report as ScheduledReport};
use crate::store::work::TurnFailure;
use crate::store::{
    ReplyParts, SubagentFailure, SubagentInput, SubagentReport, ToolProgress, ToolStatus,
};

#[derive(Resource)]
struct Writer(mpsc::UnboundedSender<ConversationCommand>);

#[derive(Component)]
struct RetryAttempt(ToolProgress);

#[derive(Component)]
pub(super) struct CommittedReport(pub(super) i64);

#[derive(Component)]
struct TransientFailureReport;

#[derive(Component, Default)]
struct TransientFailureEntries(Vec<MessageId>);

#[derive(Component)]
pub(super) struct Work {
    spawn: SpawnSubagent,
    execution: Option<ExecutionScope>,
    received_brief: bool,
    reported_turn: Option<u64>,
    awaiting_follow_up: bool,
    outcome_unknown: bool,
    model_failure: Option<ModelFailure>,
    recovery_settled: bool,
    attempt: Option<ToolProgress>,
}

pub(super) fn install(app: &mut App, outgoing: mpsc::UnboundedSender<ConversationCommand>) {
    app.insert_resource(Writer(outgoing))
        .add_observer(on_spawned)
        .add_observer(on_instructions)
        .add_observer(on_tool_started)
        .add_observer(on_model_failure)
        .add_observer(on_credential_failure)
        .add_observer(on_spawn_settled)
        .add_observer(on_report)
        .add_observer(record_delivery)
        .add_observer(track_failure_delivery)
        .add_observer(retire_failure_reports);
}

pub(super) fn spawn(world: &mut World, root: Entity, input: SubagentInput, event: ToolProgress) {
    let mut spawn = input.spawn;
    if let Some(tools) = &mut spawn.tools {
        let shared = &world.resource::<ConversationTools>().shared;
        let access = world.get::<ToolAccess>(root);
        tools.retain(|name| {
            (shared.contains(&name.as_str()) || input.execution.is_some() && name == DESKTOP_SHELL)
                && access.is_some_and(|access| access.keeps(name))
        });
        // Saved Scheduled Task failures can predate card tools in Runs.
        if input.execution.is_some() {
            for &tool in CARD_TOOLS {
                if access.is_some_and(|access| access.keeps(tool))
                    && !tools.iter().any(|name| name == tool)
                {
                    tools.push(tool.to_owned());
                }
            }
        }
    }
    if input
        .execution
        .is_some_and(|scope| scope.mode == PermissionMode::ReadOnly)
    {
        // This retry starts beside other work under the Bot root. Keep Rig from sending
        // automatic peer notifications outside its original Scheduled Task.
        spawn.peers = false;
    }
    let mut request = world.spawn((spawn, ForAgent(root), RetryAttempt(event)));
    if let Some(scope) = input.execution {
        request.insert(scope);
    }
}

pub(super) enum FailureOrigin {
    ScheduledAction,
    Subagent,
}

struct ModelFailure {
    turn_index: u64,
    reason: String,
    action_problem: Problem,
}

impl Work {
    pub(super) fn is_retry(&self) -> bool {
        self.attempt.is_some()
    }

    pub(super) fn failure(
        &self,
        conversation: &Conversation,
        parts: &ReplyParts,
        origin: FailureOrigin,
    ) -> Option<SubagentFailure> {
        let (_, turn) = conversation.turns().next_back()?;
        let end = turn.end?;
        let model_failure = self
            .model_failure
            .as_ref()
            .filter(|failure| failure.turn_index == turn.index);
        let reason = match end {
            TurnEnd::Failed { why } => model_failure
                .map(|failure| failure.reason.clone())
                .unwrap_or_else(|| match why.as_str() {
                    "the model ended the turn without a message" => {
                        "The model ended the turn without a message.".to_owned()
                    }
                    _ => "Rig could not complete the Subagent's work.".to_owned(),
                }),
            TurnEnd::Answered { answer }
                if parts.is_empty()
                    && answer
                        .and_then(|id| conversation.index_of(id))
                        .and_then(|at| conversation.messages().get(at))
                        .and_then(|message| message.final_answer())
                        .is_none() =>
            {
                "The Subagent ended without a final message.".to_owned()
            }
            _ => return None,
        };
        let failure = self.failed(reason);
        Some(match origin {
            FailureOrigin::ScheduledAction => failure.with_problem(
                model_failure.map_or(Problem::ScheduledActionFailed, |failure| {
                    failure.action_problem.clone()
                }),
            ),
            FailureOrigin::Subagent => failure,
        })
    }

    pub(super) fn failed(&self, reason: String) -> SubagentFailure {
        SubagentFailure::new(
            self.spawn.clone(),
            reason,
            self.outcome_unknown,
            self.execution,
        )
    }
}

fn on_spawned(
    added: On<Add<SpawnedAgent>>,
    requests: Query<(
        &SpawnSubagent,
        &SpawnedAgent,
        &ForAgent,
        Option<&RetryAttempt>,
    )>,
    scopes: ExecutionScopes,
    agents: Query<(&ToolAccess, Option<&Environment>)>,
    tools: Res<ConversationTools>,
    mut commands: Commands,
) {
    let Ok((spawn, &SpawnedAgent(agent), &ForAgent(parent), attempt)) = requests.get(added.entity)
    else {
        return;
    };
    if spawn.role != Role::Task {
        return;
    }
    let Ok((access, environment)) = agents.get(agent) else {
        return;
    };
    let mut spawn = spawn.clone();
    // A nested retry starts under the Bot root. Preserve the child's narrower access
    // and let Rig intersect it with the root's current permissions.
    let execution = scopes.for_call(added.entity, parent);
    spawn.tools = Some(
        tools
            .shared
            .iter()
            .copied()
            .chain(execution.is_some().then_some(DESKTOP_SHELL))
            .filter(|tool| access.keeps(tool))
            .map(str::to_owned)
            .collect(),
    );
    spawn.environment = environment.map(|environment| environment.0.clone());
    if attempt.is_some() && execution.is_some_and(ExecutionScope::reports_new_findings) {
        commands.spawn((
            PromptSection::new(
                PromptSection::ORDER_ROLE + 2,
                "scheduled_findings",
                FINDINGS_PROMPT.join("\n"),
            ),
            SectionOf(agent),
        ));
    }
    if attempt.is_some_and(|attempt| attempt.0.credential_recovery) {
        commands.spawn((
            PromptSection::new(
                PromptSection::ORDER_ROLE + 3,
                "scheduled_credential_retry",
                "The user confirmed Retry after a credential failure. Use vault_list to find the current saved credential for the original task. Keep the original destination and Run permissions.",
            ),
            SectionOf(agent),
        ));
    }
    commands.entity(agent).insert(Work {
        spawn,
        execution,
        received_brief: false,
        reported_turn: None,
        awaiting_follow_up: false,
        outcome_unknown: false,
        model_failure: None,
        recovery_settled: false,
        attempt: attempt.map(|attempt| attempt.0.clone()),
    });
}

fn on_instructions(
    delivered: On<Add<DeliveredAs>>,
    incoming: Query<(&Incoming, &ForAgent), Without<Report>>,
    parents: Query<&SpawnedBy>,
    ids: Query<&AgentId>,
    mut work: Query<&mut Work>,
) {
    let Ok((incoming, &ForAgent(agent))) = incoming.get(delivered.entity) else {
        return;
    };
    let (Ok(parent), Ok(mut work)) = (parents.get(agent), work.get_mut(agent)) else {
        return;
    };
    let Some(from) = incoming.author.from.as_deref() else {
        return;
    };
    // The initial brief is already saved. Add subsequent instructions that actually
    // reached this agent, including a correction delivered while a Turn was active.
    if !work.received_brief {
        work.received_brief = true;
    } else if incoming.author.kind == AuthorKind::Agent
        && (incoming.author.request.is_some()
            || ids.get(parent.parent()).is_ok_and(|id| id.0 == from))
    {
        if work.awaiting_follow_up {
            // A request made after a final Report is its own operation.
            work.spawn.brief = incoming.text().to_owned();
            work.awaiting_follow_up = false;
            work.outcome_unknown = false;
        } else {
            work.spawn.brief.push_str("\n\nFollow-up instructions:\n");
            work.spawn.brief.push_str(incoming.text());
        }
    }
}

fn on_tool_started(
    started: On<Add<Started>>,
    calls: Query<(&ToolRequest, &ForAgent, Option<&Footprint>)>,
    parents: Query<&SpawnedBy>,
    tools: Res<ConversationTools>,
    mut work: Query<&mut Work>,
) {
    let Ok((request, &ForAgent(mut agent), footprint)) = calls.get(started.entity) else {
        return;
    };
    let name = request.call.function.name.as_str();
    if matches!(name, TASK | MESSAGE | WAIT | reply_images::NAME)
        || CARD_TOOLS.contains(&name)
        || crate::host_tools::credential_attempt(name, &request.call.function.arguments)
            && work.get(agent).is_ok_and(|work| work.execution.is_some())
        || !tools.shared.contains(&name)
        || footprint.is_some_and(|footprint| footprint.0.reads_only())
    {
        return;
    }
    while let Ok(parent) = parents.get(agent) {
        if let Ok(mut work) = work.get_mut(agent)
            && work
                .execution
                .is_none_or(|scope| scope.mode == PermissionMode::Normal)
        {
            // A failed operation cannot guarantee that its external effects were undone.
            work.outcome_unknown = true;
        }
        agent = parent.parent();
    }
}

pub(super) fn credential_failure<'a>(name: &str, result: &'a ToolResult) -> Option<&'a str> {
    match name {
        http_request::REQUEST => scheduled_credential_failure(result),
        DESKTOP_SHELL => crate::desktop_tools::scheduled_credential_failure(name, result),
        "shell" | super::credential_requests::NAME => {
            let refusal = result.refusal()?;
            matches!(
                refusal.code(),
                Some(crate::host_tools::UNATTENDED | super::credential_requests::UNATTENDED)
            )
            .then(|| refusal.message())
        }
        _ => None,
    }
}

fn on_credential_failure(
    settled: On<Add<Settled>>,
    calls: Query<(&ForAgent, &ToolRequest, &Outcome), With<CallOf>>,
    parents: Query<&SpawnedBy>,
    mut runs: Query<(&mut Work, Option<&ScheduledRun>), With<ExecutionScope>>,
    owners: Query<(Option<&BotAgent>, Option<&SpawnedBy>)>,
    (scheduled_writer, writer): (Res<scheduled_tasks::Writer>, Res<Writer>),
    mut commands: Commands,
) {
    let Ok((&ForAgent(mut agent), request, outcome)) = calls.get(settled.entity) else {
        return;
    };
    let Ok(Answered::ToolResult { result }) = &outcome.0 else {
        return;
    };
    let Some(reason) = credential_failure(request.call.function.name.as_str(), result) else {
        return;
    };
    // A nested call belongs to the Action that inherited the Run, or its confirmed retry.
    while let Ok(parent) = parents.get(agent) {
        if let Ok((mut work, run)) = runs.get_mut(agent) {
            if work.recovery_settled || run.is_some_and(|run| run.stopped) {
                return;
            }
            let reason = if request.call.function.name.as_str() == http_request::REQUEST {
                format!(
                    "{reason} Add or adjust the credential in Desktop Settings, then confirm Retry in Conversation activity."
                )
            } else {
                reason.to_owned()
            };
            let mut failure = work.failed(reason);
            failure.credential_recovery = true;
            failure.problem_code = result
                .refusal()
                .and_then(crate::activity_problems::credential_problem_code)
                .unwrap_or(Problem::ToolVaultCredentialMissing);
            let finished = if let Some(run) = run {
                let id = run.id;
                let finished =
                    scheduled_writer.finish(id, ScheduledReport::Failed(Box::new(failure)));
                commands.queue(move |world: &mut World| scheduled_tasks::stop(world, id));
                finished
            } else if let (Some(attempt), Some(bot)) =
                (work.attempt.take(), owning_bot(agent, &owners))
            {
                commands.trigger(StopTurn::plugin(
                    agent,
                    "scheduled_tasks",
                    "Credential recovery required",
                ));
                writer.finish(
                    bot,
                    Some(attempt),
                    SubagentReport::Failed(Box::new(failure)),
                    work.execution,
                    None,
                )
            } else {
                return;
            };
            work.recovery_settled = true;
            if finished.is_err() {
                commands.write_message(rig_harness::AppExit::error());
            }
            return;
        }
        agent = parent.parent();
    }
}

fn on_model_failure(
    settled: On<Add<Settled>>,
    calls: Query<(&ForAgent, &CallOf, &Outcome), With<ModelRequest>>,
    turns: Query<&Turn>,
    mut work: Query<&mut Work>,
) {
    let Ok((&ForAgent(agent), &CallOf(turn), outcome)) = calls.get(settled.entity) else {
        return;
    };
    if let (Ok(turn), Ok(mut work)) = (turns.get(turn), work.get_mut(agent)) {
        work.model_failure = outcome.0.as_ref().err().map(|error| {
            let (reason, action_problem) = model_failure(error);
            ModelFailure {
                turn_index: turn.index,
                reason,
                action_problem,
            }
        });
    }
}

fn model_failure(error: &ErrorReport) -> (String, Problem) {
    if error.kind == ErrorKind::Denied && error.message == BUDGET_EXHAUSTED {
        return (
            BUDGET_EXHAUSTED.to_owned(),
            Problem::ScheduledActionBudgetExceeded,
        );
    }
    if let Some(status) = error.http_status {
        let problem = match TurnFailure::from_provider_status(Some(status)) {
            Some(TurnFailure::ProviderAuthentication) => {
                Problem::ScheduledActionProviderSetupRequired
            }
            _ => Problem::ScheduledActionFailed,
        };
        return (
            format!("The model provider returned HTTP {status}."),
            problem,
        );
    }
    // Provider diagnostics may contain raw response bodies or credentials.
    let reason = match error.kind {
        ErrorKind::Http => "The model provider could not be reached.",
        ErrorKind::Timeout => "The model request timed out.",
        ErrorKind::Response | ErrorKind::Json => "The model provider returned an invalid response.",
        ErrorKind::Provider | ErrorKind::ProviderResponse => {
            "The model provider rejected the request."
        }
        ErrorKind::HandlerUnavailable => "The model connection was unavailable.",
        _ => "Rig could not complete the model request.",
    };
    (reason.to_owned(), Problem::ScheduledActionFailed)
}

pub(super) fn action_spawn_failure(
    spawn: &SpawnSubagent,
    scope: Option<ExecutionScope>,
) -> SubagentFailure {
    SubagentFailure::new(
        spawn.clone(),
        "The Agent Daemon could not start the Scheduled Action.".to_owned(),
        false,
        scope,
    )
    .with_problem(Problem::ScheduledActionFailed)
}

fn on_spawn_settled(
    settled: On<Add<Settled>>,
    spawns: Query<
        (
            &RetryAttempt,
            &SpawnSubagent,
            &ForAgent,
            Option<&ExecutionScope>,
        ),
        Without<SpawnedAgent>,
    >,
    roots: Query<&BotAgent>,
    writer: Res<Writer>,
    mut commands: Commands,
) {
    let Ok((attempt, spawn, &ForAgent(root), scope)) = spawns.get(settled.entity) else {
        return;
    };
    let Ok(&BotAgent(bot)) = roots.get(root) else {
        return;
    };
    let failure = if attempt.0.is_scheduled_action() {
        action_spawn_failure(spawn, scope.copied())
    } else {
        SubagentFailure::new(
            spawn.clone(),
            "Rig could not start the Subagent.".to_owned(),
            false,
            scope.copied(),
        )
    };
    if writer
        .finish(
            bot,
            Some(attempt.0.clone()),
            SubagentReport::Failed(Box::new(failure)),
            scope.copied(),
            None,
        )
        .is_err()
    {
        commands.write_message(rig_harness::AppExit::error());
    }
}

fn on_report(
    added: On<Add<Report>>,
    mut reports: Query<(&mut Incoming, &ForAgent)>,
    mut agents: Query<(
        &AgentId,
        &SpawnedBy,
        &Conversation,
        &mut Work,
        Option<&mut StagedReply>,
    )>,
    owners: Query<(Option<&BotAgent>, Option<&SpawnedBy>)>,
    writer: Res<Writer>,
    mut commands: Commands,
) {
    let Ok((mut incoming, &ForAgent(recipient))) = reports.get_mut(added.entity) else {
        return;
    };
    let Some(sender) = incoming.author.from.as_deref() else {
        return;
    };
    if super::scheduled_tasks::scheduled_id(sender).is_some() {
        return;
    }
    let Some((_, _, conversation, mut work, staged)) = agents
        .iter_mut()
        .find(|(id, parent, ..)| id.0 == sender && parent.parent() == recipient)
    else {
        return;
    };
    if work.recovery_settled {
        discard_report(&mut commands, recipient, added.entity, sender.to_owned());
        return;
    }
    let Some((_, turn)) = conversation.turns().next_back() else {
        return;
    };
    if work.reported_turn == Some(turn.index) {
        return;
    }
    work.reported_turn = Some(turn.index);
    work.awaiting_follow_up = true;
    let sender = sender.to_owned();
    let execution = work.execution;
    let scheduled_retry = work
        .attempt
        .as_ref()
        .is_some_and(ToolProgress::is_scheduled_action);
    let origin = if scheduled_retry {
        FailureOrigin::ScheduledAction
    } else {
        FailureOrigin::Subagent
    };
    let findings_retry =
        work.attempt.is_some() && execution.is_some_and(ExecutionScope::reports_new_findings);
    let reply = staged_reply::report(conversation, staged, &incoming);
    let failure = work
        .failure(conversation, &reply.parts, origin)
        .or_else(|| {
            (findings_retry
                && matches!(turn.end, Some(TurnEnd::Answered { .. }))
                && ScheduledReport::parse_findings(&reply).is_none())
            .then(|| {
                let failure = work.failed(INVALID_FINDINGS.to_owned());
                if scheduled_retry {
                    failure.with_problem(Problem::ScheduledActionInvalidFindings)
                } else {
                    failure
                }
            })
        });
    let mut attempt = work.attempt.take();
    if let Some(event) = &mut attempt
        && matches!(turn.end, Some(TurnEnd::Stopped { .. }))
    {
        event.status = ToolStatus::Cancelled;
    }
    let ordinary = attempt.is_none();
    let source = match (owners.get(recipient), &incoming.author.request) {
        (Ok((Some(_), _)), Some(request)) if ordinary => Some(crate::store::work::Report {
            agent: sender.clone(),
            request: request.0.clone(),
        }),
        _ => None,
    };
    if ordinary && failure.is_none() && source.is_none() {
        return;
    }
    let Some(bot) = owning_bot(recipient, &owners) else {
        return;
    };
    let failed_retry = !ordinary && failure.is_some();
    let report = match failure {
        Some(failure) => {
            if ordinary {
                *incoming.text_mut() = failure.report_text();
                commands.entity(added.entity).insert(TransientFailureReport);
            }
            SubagentReport::Failed(Box::new(failure))
        }
        None => SubagentReport::Completed(reply),
    };
    match writer.finish(bot, attempt, report, execution, source) {
        Ok(Some(published)) => {
            *incoming.text_mut() = published.text;
            if !ordinary {
                incoming.mode = DeliveryMode::Inform;
            }
            commands
                .entity(added.entity)
                .insert(CommittedReport(published.message));
        }
        Ok(None) if failed_retry || scheduled_retry || findings_retry => {
            discard_report(&mut commands, recipient, added.entity, sender)
        }
        Ok(None) => {}
        Err(_) => {
            commands.write_message(rig_harness::AppExit::error());
        }
    }
}

impl Writer {
    fn finish(
        &self,
        bot: Uuid,
        attempt: Option<ToolProgress>,
        report: SubagentReport,
        execution: Option<ExecutionScope>,
        source: Option<crate::store::work::Report>,
    ) -> Result<Option<Published>, ApiError> {
        let (reply, result) = sync::sync_channel(1);
        self.0
            .send(ConversationCommand::FinishSubagent {
                bot,
                attempt,
                report,
                execution,
                source,
                reply,
            })
            .map_err(writer_unavailable)?;
        agent_wait("finish_subagent", || result.recv()).map_err(writer_unavailable)?
    }
}

fn record_delivery(
    delivered: On<Add<DeliveredAs>>,
    reports: Query<(&CommittedReport, &DeliveredAs, &ForAgent)>,
    mut histories: Query<&mut LiveSources>,
) {
    if let Ok((report, entry, agent)) = reports.get(delivered.entity)
        && let Ok(mut history) = histories.get_mut(agent.0)
    {
        history.committed(entry.0, report.0);
    }
}

fn track_failure_delivery(
    delivered: On<Add<DeliveredAs>>,
    reports: Query<(&DeliveredAs, &DeliveredIn, &ForAgent), With<TransientFailureReport>>,
    histories: Query<(), With<LiveSources>>,
    mut commands: Commands,
) {
    if let Ok((&DeliveredAs(entry), &DeliveredIn(turn), &ForAgent(agent))) =
        reports.get(delivered.entity)
        && histories.contains(agent)
    {
        commands
            .entity(turn)
            .entry::<TransientFailureEntries>()
            .or_default()
            .and_modify(move |mut reports| reports.0.push(entry));
    }
}

fn retire_failure_reports(
    settled: On<Add<Settled>>,
    turns: Query<(&ForAgent, &TransientFailureEntries), With<Turn>>,
    mut histories: Query<&mut LiveSources>,
) {
    if let Ok((&ForAgent(agent), reports)) = turns.get(settled.entity)
        && let Ok(mut history) = histories.get_mut(agent)
    {
        // The live report is input for this Turn. Later Turns use the Bot's own reply.
        history.retire(reports.0.iter().copied());
    }
}
