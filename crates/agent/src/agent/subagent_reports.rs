//! Deliver Subagent reports and track their lifetime in the parent Agent's history.

use bevy_ecs::system::SystemParam;
use metheus_protocol::{Problem, ProblemKind};
use rig_basics::subagents::{Awaits, Report, Role, SpawnSubagent, SpawnedAgent};
use rig_core::effect::Answered;
use rig_core::error::{ErrorKind, ErrorReport};
use rig_core::tool::{ToolExecutionError, ToolResult};
use rig_harness::prelude::*;
use uuid::Uuid;

use super::Writer;
use super::autonomous_tasks::{BUDGET_EXHAUSTED, BUDGET_EXHAUSTED_CODE};
use super::conversation::{BotAgent, ReplyTurn, owning_bot, reply_entry_id, scheduler};
use super::execution_permissions::RunScope;
use super::http_request::{self, scheduled_credential_failure};
use super::memory::LiveSources;
use super::model_failure::classify_model_error;
use super::recovery::{Delegations, Journal, ResolvedDelegations};
use super::scheduled_tasks::{self, ScheduledRun};
use super::staged_reply::{self, StagedReply};
use metheus_daemon_core::logging::{Activity, ActivityKind, DestinationKind, TerminalStatus};
use metheus_daemon_core::store::scheduled_tasks::Report as ScheduledReport;
use metheus_daemon_core::store::work::TurnFailure;
use metheus_daemon_core::store::{ActiveExecution, ReplyParts, SubagentFailure};
use metheus_protocol::operation::OperationKind;

#[derive(Component)]
pub(super) struct CommittedReport(pub(super) i64);

#[derive(Component)]
struct TransientFailureReport;

#[derive(Component, Default)]
struct TransientFailureEntries(Vec<MessageId>);

#[derive(Component)]
pub(super) struct Work {
    title: String,
    received_brief: bool,
    reported_turn: Option<u64>,
    awaiting_follow_up: bool,
    model_failure: Option<ModelFailure>,
    recovery_settled: bool,
    bot: Option<Uuid>,
    activity: Option<(Activity, ActiveExecution)>,
}

pub(super) fn install(app: &mut App) {
    scheduler::install_reports(app);
    app.add_observer(on_spawned)
        .add_observer(on_instructions)
        .add_observer(on_model_failure)
        .add_observer(on_credential_failure)
        .add_observer(on_spawn_settled)
        .add_observer(on_report)
        .add_observer(record_delivery)
        .add_observer(track_failure_delivery)
        .add_observer(retire_failure_reports);
}

pub(super) enum FailureOrigin {
    ScheduledAction,
    Subagent,
}

struct ModelFailure {
    turn_index: u64,
    reason: String,
    action_problem: Problem,
    transient: bool,
}

impl Work {
    pub(super) fn has_transient_model_failure(&self, conversation: &Conversation) -> bool {
        let Some((_, turn)) = conversation.turns().next_back() else {
            return false;
        };
        matches!(turn.end, Some(TurnEnd::Failed { .. }))
            && self
                .model_failure
                .as_ref()
                .is_some_and(|failure| failure.turn_index == turn.index && failure.transient)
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
        let failure = SubagentFailure::new(reason);
        Some(match origin {
            FailureOrigin::ScheduledAction => failure.with_problem(
                model_failure.map_or(Problem::ScheduledActionFailed, |failure| {
                    failure.action_problem.clone()
                }),
            ),
            FailureOrigin::Subagent => failure,
        })
    }
}

fn on_spawned(
    added: On<Add<SpawnedAgent>>,
    requests: Query<(&SpawnSubagent, &SpawnedAgent, &ForAgent)>,
    owners: Query<(Option<&BotAgent>, Option<&SpawnedBy>)>,
    journal: Res<Journal>,
    mut commands: Commands,
) {
    let Ok((spawn, &SpawnedAgent(agent), &ForAgent(parent))) = requests.get(added.entity) else {
        return;
    };
    if spawn.role != Role::Task {
        return;
    }
    let bot = if spawn
        .id
        .as_ref()
        .is_some_and(|id| scheduled_tasks::scheduled_id(&id.0).is_some())
    {
        None
    } else {
        owning_bot(parent, &owners)
    };
    let activity = bot.map(|bot| start_subagent(&journal, bot, &spawn.title));
    commands.entity(agent).insert(Work {
        title: spawn.title.clone(),
        received_brief: false,
        reported_turn: None,
        awaiting_follow_up: false,
        model_failure: None,
        recovery_settled: false,
        bot,
        activity,
    });
}

fn start_subagent(journal: &Journal, bot: Uuid, name: &str) -> (Activity, ActiveExecution) {
    let execution = journal.store.admit_execution();
    let activity = Activity::start(
        bot,
        Uuid::new_v4(),
        ActivityKind::Subagent,
        name,
        DestinationKind::Model,
    );
    (activity, execution)
}

fn on_instructions(
    delivered: On<Add<DeliveredAs>>,
    incoming: Query<(&Incoming, &ForAgent), Without<Report>>,
    parents: Query<&SpawnedBy>,
    ids: Query<&AgentId>,
    journal: Res<Journal>,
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
    if !work.received_brief {
        work.received_brief = true;
    } else if work.awaiting_follow_up
        && incoming.author.kind == AuthorKind::Agent
        && (incoming.author.request.is_some()
            || ids.get(parent.parent()).is_ok_and(|id| id.0 == from))
    {
        work.activity = work
            .bot
            .map(|bot| start_subagent(&journal, bot, &work.title));
        work.awaiting_follow_up = false;
    }
}

fn credential_failure<'a>(name: &str, result: &'a ToolResult) -> Option<&'a str> {
    if name == http_request::REQUEST {
        return scheduled_credential_failure(result);
    }
    let refusal = result.refusal()?;
    let code = refusal.code()?;
    let unattended = match super::execution::operation(name) {
        Some(OperationKind::Shell) => matches!(
            code,
            metheus_daemon_core::host_tools::UNATTENDED
                | metheus_daemon_core::activity_problems::DESKTOP_CREDENTIAL_APPROVAL_REQUIRED
        ),
        _ => {
            name == super::credential_requests::NAME
                && code == super::credential_requests::UNATTENDED
        }
    };
    unattended.then(|| refusal.message())
}

fn on_credential_failure(
    settled: On<Add<Settled>>,
    calls: Query<(&ForAgent, &ToolRequest, &Outcome), With<CallOf>>,
    parents: Query<&SpawnedBy>,
    mut runs: Query<(&mut Work, &ScheduledRun, &mut Delegations), With<RunScope>>,
    writer: Res<Writer>,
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
    // A nested call belongs to the Action that inherited the Run.
    while let Ok(parent) = parents.get(agent) {
        if let Ok((mut work, run, mut delegations)) = runs.get_mut(agent) {
            if work.recovery_settled || run.stopped {
                return;
            }
            let failure = SubagentFailure::new(reason.to_owned()).with_problem(
                result
                    .refusal()
                    .and_then(ToolExecutionError::code)
                    .and_then(metheus_daemon_core::activity_problems::credential_problem_code)
                    .unwrap_or(Problem::ToolVaultCredentialMissing),
            );
            let id = run.id;
            let finished = writer.0.finish_scheduled(
                id,
                ScheduledReport::Failed(Box::new(failure)),
                delegations.finish_pending(),
            );
            commands.queue(move |world: &mut World| scheduled_tasks::stop(world, id));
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
        work.model_failure = outcome
            .0
            .as_ref()
            .err()
            .map(|error| ModelFailure::classify(turn.index, error));
    }
}

impl ModelFailure {
    fn classify(turn_index: u64, error: &ErrorReport) -> Self {
        let (action_problem, transient) = match classify_model_error(error) {
            TurnFailure::ProviderAuthentication => {
                (Problem::ScheduledActionProviderSetupRequired, false)
            }
            TurnFailure::ProviderRateLimit => (Problem::TurnProviderRateLimited, true),
            TurnFailure::ProviderUnavailable => (Problem::TurnProviderUnavailable, true),
            _ if error.kind == ErrorKind::Denied
                && error.code.as_deref() == Some(BUDGET_EXHAUSTED_CODE) =>
            {
                (Problem::ScheduledActionBudgetExceeded, false)
            }
            _ if error.kind == ErrorKind::Denied
                && error.code.as_deref() == Some(super::memory::AFTER_TOOLS_CODE) =>
            {
                (Problem::TurnContextAfterTools, false)
            }
            _ => (Problem::ScheduledActionFailed, false),
        };
        let reason = model_failure_reason(error, &action_problem);
        Self {
            turn_index,
            reason,
            action_problem,
            transient,
        }
    }
}

#[test]
fn scheduled_action_model_failure_uses_one_classification_for_retry_and_notice() {
    for (status, problem, transient) in [
        (None, Problem::TurnProviderUnavailable, true),
        (
            Some(401),
            Problem::ScheduledActionProviderSetupRequired,
            false,
        ),
        (Some(429), Problem::TurnProviderRateLimited, true),
        (Some(503), Problem::TurnProviderUnavailable, true),
        (Some(400), Problem::ScheduledActionFailed, false),
    ] {
        let mut error = ErrorReport::new(ErrorKind::Http, "private provider diagnostic");
        error.http_status = status;
        let failure = ModelFailure::classify(3, &error);
        assert_eq!(failure.turn_index, 3);
        assert_eq!(failure.action_problem, problem);
        assert_eq!(failure.transient, transient);
        assert!(!failure.reason.contains("private provider diagnostic"));
    }
}

#[test]
fn scheduled_action_budget_refusals_are_identified_by_code() {
    let refusal = ErrorReport::new(ErrorKind::Denied, "private diagnostic")
        .refused()
        .with_code("scheduled_action_budget_exceeded");
    let failure = ModelFailure::classify(3, &refusal);
    assert_eq!(
        failure.action_problem,
        Problem::ScheduledActionBudgetExceeded
    );
    assert!(!failure.transient);
    assert_eq!(failure.reason, BUDGET_EXHAUSTED);

    let other = ErrorReport::new(ErrorKind::Denied, BUDGET_EXHAUSTED).refused();
    assert_eq!(
        ModelFailure::classify(3, &other).action_problem,
        Problem::ScheduledActionFailed
    );
}

fn model_failure_reason(error: &ErrorReport, problem: &Problem) -> String {
    if matches!(problem, Problem::TurnContextAfterTools) {
        return super::memory::AFTER_TOOLS.to_owned();
    }
    if matches!(problem, Problem::ScheduledActionBudgetExceeded) {
        return BUDGET_EXHAUSTED.to_owned();
    }
    if let Some(status) = error.http_status {
        return format!("The model provider returned HTTP {status}.");
    }
    // Provider diagnostics may contain raw response bodies or credentials.
    match error.kind {
        ErrorKind::Http => "The model provider could not be reached.",
        ErrorKind::Timeout => "The model request timed out.",
        ErrorKind::Response | ErrorKind::Json => "The model provider returned an invalid response.",
        ErrorKind::Provider | ErrorKind::ProviderResponse => {
            "The model provider rejected the request."
        }
        ErrorKind::HandlerUnavailable => "The model connection was unavailable.",
        _ => "Rig could not complete the model request.",
    }
    .to_owned()
}

pub(super) fn action_spawn_failure() -> SubagentFailure {
    SubagentFailure::new("The Agent Daemon could not start the Scheduled Action.".to_owned())
        .with_problem(Problem::ScheduledActionFailed)
}

fn on_spawn_settled(
    settled: On<Add<Settled>>,
    spawns: Query<(&SpawnSubagent, &ForAgent), Without<SpawnedAgent>>,
    owners: Query<(Option<&BotAgent>, Option<&SpawnedBy>)>,
) {
    let Ok((spawn, &ForAgent(root))) = spawns.get(settled.entity) else {
        return;
    };
    if spawn.role != Role::Task
        || spawn
            .id
            .as_ref()
            .is_some_and(|id| scheduled_tasks::scheduled_id(&id.0).is_some())
    {
        return;
    }
    let Some(bot) = owning_bot(root, &owners) else {
        return;
    };
    let problem = ProblemKind::Daemon(Problem::ToolSubagentFailed);
    Activity::start(
        bot,
        Uuid::new_v4(),
        ActivityKind::Subagent,
        &spawn.title,
        DestinationKind::Model,
    )
    .finish(TerminalStatus::Failed, Some(&problem));
}

type ReportingAgents<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static AgentId,
        &'static SpawnedBy,
        &'static Conversation,
        &'static mut Work,
        Option<&'static mut StagedReply>,
        Option<&'static mut Delegations>,
    ),
>;

#[derive(SystemParam)]
struct ReportRecipients<'w, 's> {
    roots: Query<'w, 's, (&'static BotAgent, Option<&'static ActiveTurn>)>,
    turns: Query<'w, 's, &'static ReplyTurn>,
    waits: Query<'w, 's, (&'static CallOf, &'static Awaits, &'static Decision), Without<Outcome>>,
}

fn on_report(
    added: On<Add<Report>>,
    mut reports: Query<(&mut Incoming, &ForAgent)>,
    mut agents: ReportingAgents,
    recipients: ReportRecipients,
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
    let Some((child, _, _, conversation, mut work, staged, delegations)) = agents
        .iter_mut()
        .find(|(_, id, parent, ..)| id.0 == sender && parent.parent() == recipient)
    else {
        return;
    };
    let Some((_, turn)) = conversation.turns().next_back() else {
        return;
    };
    if work.reported_turn == Some(turn.index) {
        return;
    }
    let root = recipients.roots.get(recipient).ok();
    let coverage = if let Some(mut delegations) = delegations {
        let active = root.and_then(|(_, active)| active.map(ActiveTurn::turn));
        let current = active
            .and_then(|turn| recipients.turns.get(turn).ok())
            .map(|reply| reply.id);
        let Some((coverage, created_here)) = delegations.reported_for(&incoming.author, current)
        else {
            return;
        };
        let awaited = recipients.waits.iter().any(|(call, target, decision)| {
            Some(call.0) == active && target.0 == child && !decision.is_decided()
        });
        // Preserve Rig's Agent author for relevant reports. Only a User
        // Steer triggers skip_steered.
        if root.is_some() && !created_here && !awaited {
            let report = added.entity;
            commands
                .queue(move |world: &mut World| scheduler::defer_report(world, recipient, report));
        }
        Some(coverage)
    } else {
        None
    };
    work.reported_turn = Some(turn.index);
    work.awaiting_follow_up = true;
    let reply = staged_reply::report(conversation, staged, &incoming);
    let failure = work.failure(conversation, &reply.parts, FailureOrigin::Subagent);
    let status = match (&failure, turn.end.as_ref()) {
        (Some(_), _) => TerminalStatus::Failed,
        (_, Some(TurnEnd::Stopped { .. })) => TerminalStatus::Cancelled,
        _ => TerminalStatus::Completed,
    };
    let source = coverage.map(|coverage| {
        let named = coverage.named;
        let outcome = match status {
            TerminalStatus::Completed => Ok(()),
            _ => Err(TurnFailure::BotFailed),
        };
        commands
            .entity(added.entity)
            .insert(ResolvedDelegations { coverage, outcome });
        named
    });
    let activity = work.activity.take();
    let _execution = activity.map(|(activity, execution)| {
        let problem = failure
            .as_ref()
            .map(|failure| ProblemKind::Daemon(failure.problem_code.clone()));
        activity.finish(status, problem.as_ref());
        execution
    });
    if let Some(failure) = failure {
        *incoming.text_mut() = failure.report_text();
        commands.entity(added.entity).insert(TransientFailureReport);
        return;
    }
    let (Some((bot, _)), Some(source)) = (root, source) else {
        return;
    };
    match writer
        .0
        .commit_subagent_report(bot.0, reply, source, work.title.clone())
    {
        Ok(published) => {
            *incoming.text_mut() = published.text;
            commands
                .entity(added.entity)
                .insert(CommittedReport(published.message));
        }
        Err(_) => {
            commands.write_message(rig_harness::AppExit::error());
        }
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
        history.committed(reply_entry_id(entry.0), report.0);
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
