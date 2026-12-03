//! Capture failed Subagent work and start a fresh execution after confirmation.

use std::sync::mpsc as sync;

use rig_basics::subagents::{
    Environment, MESSAGE, Report, Role, SpawnSubagent, SpawnedAgent, TASK, WAIT,
};
use rig_core::effect::Answered;
use rig_core::error::{ErrorKind, ErrorReport};
use rig_harness::prelude::*;
use tokio::sync::mpsc;
use uuid::Uuid;

use super::autonomous_tasks::BUDGET_EXHAUSTED;
use super::conversation::{BotAgent, ConversationTools};
use super::execution_permissions::{ExecutionScope, ExecutionScopes, PermissionMode};
use super::http_request::{self, scheduled_credential_failure};
use super::memory::LiveSources;
use super::scheduled_tasks::{FINDINGS_PROMPT, discard_report};
use super::tool_progress::owning_bot;
use crate::api::{ApiError, ConversationCommand, UNAVAILABLE};
use crate::store::scheduled_tasks::{INVALID_FINDINGS, Published, Report as ScheduledReport};
use crate::store::{SubagentFailure, SubagentInput, ToolProgress, ToolStatus};

#[derive(Resource)]
struct Writer(mpsc::UnboundedSender<ConversationCommand>);

#[derive(Component)]
struct RetryAttempt(ToolProgress);

#[derive(Component)]
pub(super) struct CommittedReport(pub(super) i64);

#[derive(Component)]
pub(super) struct Work {
    spawn: SpawnSubagent,
    execution: Option<ExecutionScope>,
    received_brief: bool,
    reported_turn: Option<u64>,
    awaiting_follow_up: bool,
    outcome_unknown: bool,
    model_failure: Option<(u64, String)>,
    credential_failure: Option<String>,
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
        .add_observer(record_delivery);
}

pub(super) fn spawn(world: &mut World, root: Entity, input: SubagentInput, event: ToolProgress) {
    let mut spawn = input.spawn;
    if let Some(tools) = &mut spawn.tools {
        let shared = &world.resource::<ConversationTools>().shared;
        let access = world.get::<ToolAccess>(root);
        tools.retain(|name| {
            shared.contains(&name.as_str()) && access.is_some_and(|access| access.keeps(name))
        });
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

impl Work {
    pub(super) fn failure(&self, conversation: &Conversation) -> Option<SubagentFailure> {
        let (_, turn) = conversation.turns().next_back()?;
        let end = turn.end?;
        if !matches!(end, TurnEnd::Stopped { .. })
            && let Some(reason) = &self.credential_failure
        {
            let mut failure = self.failed(format!(
                "{reason} Add or adjust the credential in Desktop Settings, then confirm Retry."
            ));
            failure.credential_recovery = true;
            return Some(failure);
        }
        let reason = match end {
            TurnEnd::Failed { why } => self
                .model_failure
                .as_ref()
                .filter(|(index, _)| *index == turn.index)
                .map(|(_, reason)| reason.clone())
                .unwrap_or_else(|| match why.as_str() {
                    "the model ended the turn without a message" => {
                        "The model ended the turn without a message.".to_owned()
                    }
                    _ => "Rig could not complete the Subagent's work.".to_owned(),
                }),
            TurnEnd::Answered { answer }
                if answer
                    .and_then(|id| conversation.index_of(id))
                    .and_then(|at| conversation.messages().get(at))
                    .and_then(|message| message.final_answer())
                    .is_none() =>
            {
                "The Subagent ended without a final message.".to_owned()
            }
            _ => return None,
        };
        Some(self.failed(reason))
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
    spawn.tools = Some(
        tools
            .shared
            .iter()
            .copied()
            .filter(|tool| access.keeps(tool))
            .map(str::to_owned)
            .collect(),
    );
    spawn.environment = environment.map(|environment| environment.0.clone());
    let execution = scopes.for_call(added.entity, parent);
    if attempt.is_some() && execution.is_some_and(ExecutionScope::reports_new_findings) {
        commands.spawn((
            PromptSection::new(
                PromptSection::ORDER_ROLE + 2,
                "scheduled_findings",
                FINDINGS_PROMPT,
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
        credential_failure: None,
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
    if matches!(name, TASK | MESSAGE | WAIT)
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

fn on_credential_failure(
    settled: On<Add<Settled>>,
    calls: Query<(&ForAgent, &ToolRequest, &Outcome), With<CallOf>>,
    parents: Query<&SpawnedBy>,
    mut runs: Query<&mut Work, With<ExecutionScope>>,
) {
    let Ok((&ForAgent(mut agent), request, outcome)) = calls.get(settled.entity) else {
        return;
    };
    let Ok(Answered::ToolResult { result }) = &outcome.0 else {
        return;
    };
    let name = request.call.function.name.as_str();
    let reason = if name == http_request::REQUEST {
        scheduled_credential_failure(result)
    } else {
        crate::desktop_tools::scheduled_credential_failure(name, result)
    };
    let Some(reason) = reason else {
        return;
    };
    // A nested call belongs to the Action that inherited the Run, or its confirmed retry.
    while let Ok(parent) = parents.get(agent) {
        if let Ok(mut work) = runs.get_mut(agent) {
            work.credential_failure
                .get_or_insert_with(|| reason.to_owned());
            break;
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
    if let (Err(error), Ok(turn), Ok(mut work)) = (&outcome.0, turns.get(turn), work.get_mut(agent))
    {
        work.model_failure = Some((turn.index, model_failure(error)));
    }
}

fn model_failure(error: &ErrorReport) -> String {
    if error.kind == ErrorKind::Denied && error.message == BUDGET_EXHAUSTED {
        return BUDGET_EXHAUSTED.to_owned();
    }
    if let Some(status) = error.http_status {
        return format!("The model provider returned HTTP {status}.");
    }
    // Provider diagnostics may contain raw response bodies or credentials.
    let reason = match error.kind {
        ErrorKind::Http => "The model provider could not be reached",
        ErrorKind::Timeout => "The model request timed out",
        ErrorKind::Response | ErrorKind::Json => "The model provider returned an invalid response",
        ErrorKind::Provider | ErrorKind::ProviderResponse => {
            "The model provider rejected the request"
        }
        ErrorKind::HandlerUnavailable => "The model connection was unavailable",
        _ => "Rig could not complete the model request",
    };
    format!("{reason}.")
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
    let reason = "Rig could not start the Subagent.".to_owned();
    let text = format!("Failed: {reason}");
    let failure = SubagentFailure::new(spawn.clone(), reason, false, scope.copied());
    if writer
        .finish(
            bot,
            Some(attempt.0.clone()),
            text,
            Some(failure),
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
    mut agents: Query<(&AgentId, &SpawnedBy, &Conversation, &mut Work)>,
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
    let Some((_, _, conversation, mut work)) = agents
        .iter_mut()
        .find(|(id, parent, ..)| id.0 == sender && parent.parent() == recipient)
    else {
        return;
    };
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
    let findings_retry =
        work.attempt.is_some() && execution.is_some_and(ExecutionScope::reports_new_findings);
    let failure = work.failure(conversation).or_else(|| {
        (findings_retry
            && matches!(turn.end, Some(TurnEnd::Answered { .. }))
            && ScheduledReport::findings(incoming.text()).is_none())
        .then(|| work.failed(INVALID_FINDINGS.to_owned()))
    });
    if let Some(failure) = &failure {
        *incoming.text_mut() = format!("Failed: {}", failure.reason);
    }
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
    match writer.finish(
        bot,
        attempt,
        incoming.text().to_owned(),
        failure,
        execution,
        source,
    ) {
        Ok(Some(published)) => {
            *incoming.text_mut() = published.text;
            if !ordinary {
                incoming.mode = DeliveryMode::Inform;
            }
            commands
                .entity(added.entity)
                .insert(CommittedReport(published.message));
        }
        Ok(None) if findings_retry => {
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
        text: String,
        failure: Option<SubagentFailure>,
        execution: Option<ExecutionScope>,
        source: Option<crate::store::work::Report>,
    ) -> Result<Option<Published>, ApiError> {
        let (reply, result) = sync::sync_channel(1);
        self.0
            .send(ConversationCommand::FinishSubagent {
                bot,
                attempt,
                text,
                failure: failure.map(Box::new),
                execution,
                source,
                reply,
            })
            .map_err(|_| UNAVAILABLE)?;
        result.recv().map_err(|_| UNAVAILABLE)?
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
