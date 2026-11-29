use std::sync::mpsc as sync;
use std::time::SystemTime;

use bevy_tasks::AsyncComputeTaskPool;
use chrono::{DateTime, Utc};
use rig_basics::subagents::{Awaiting, Report, SpawnSubagent, SpawnedAgent};
use rig_core::error::{ErrorKind, ErrorReport};
use rig_core::tool::ToolOutput;
use rig_ecs::agent::SpawnedBy;
use rig_harness::prelude::*;
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use super::conversation::{BotAgent, ConversationTools, ModelUserInput};
use super::observational_memory::ObservationalHistory;
use super::work_control::authored_evidence;
use crate::api::{ApiError, ConversationCommand, UNAVAILABLE};
use crate::store::{
    History,
    scheduled_tasks::{Action, Arguments, Plan, Run},
};

const TOOL: &str = "scheduled_tasks";
const AGENT_SUFFIX: &str = "-scheduled";

#[derive(Resource)]
struct Writer(mpsc::UnboundedSender<ConversationCommand>);

#[derive(Component)]
pub(super) struct Alarm {
    pub(super) id: Uuid,
    pub(super) bot: Uuid,
    pub(super) deadline: DateTime<Utc>,
}

#[derive(Component)]
struct ScheduledSpawn(Uuid);

#[derive(Component)]
struct CommittedReport(i64);

#[derive(Component)]
struct ModelFailure {
    turn: u64,
    reason: String,
}

pub(super) fn install(app: &mut App, outgoing: mpsc::UnboundedSender<ConversationCommand>) {
    app.world_mut()
        .resource_mut::<ConversationTools>()
        .root_only
        .push(TOOL);
    app.insert_resource(Writer(outgoing))
        .add_open_tool(
            TOOL,
            "List this Bot's Scheduled Tasks or create, edit, cancel, enable, or disable one. \
             Create only for a direct user request to execute work in the future. Supply localTime \
             for a one-time task, or recurrence for a daily, weekdays, monthly, or elapsed interval \
             schedule. Intervals are measured from creation and first run one interval later. For \
             relative dates call list first to read localNow in the requested or saved IANA zone. \
             Use the zone the user explicitly requested, or omit timeZone to keep the plan's zone \
             or use the saved default for a new task. If a usable zone is missing, ask the user. \
             After saving, confirm the name, saved zone and nextLocalOccurrence if enabled. \
             Identify the plan from list and ask when the target is ambiguous. Use cancel for \
             one-time plans and enable or disable for recurring plans. Cancelling or disabling also \
             stops the active Run. Edits affect future Runs. To correct an active Run, use \
             work_status and redirect_work. Results are delivered into this Conversation.",
            ToolOptions::default(),
            manage,
        )
        .add_observer(connect_spawned_run)
        .add_observer(on_spawn_settled)
        .add_observer(on_model_failure)
        .add_observer(on_report)
        .add_observer(record_delivery);
}

fn manage(
    called: On<ToolCalled<Arguments>>,
    bots: Query<(&BotAgent, &Conversation)>,
    inputs: Query<&ModelUserInput>,
    mut decisions: Query<&mut Decision>,
    writer: Res<Writer>,
    wake: Res<Wake>,
    mut commands: Commands,
) {
    let (Ok((bot, history)), Ok(mut decision)) =
        (bots.get(called.agent), decisions.get_mut(called.call))
    else {
        return;
    };
    if decision.is_decided() {
        return;
    }
    if !matches!(called.args.action, Action::List)
        && !inputs
            .get(called.call)
            .ok()
            .zip(called.args.evidence.as_deref())
            .is_some_and(|(input, evidence)| authored_evidence(*input, history, evidence))
    {
        decision.decide(
            Decider::plugin(TOOL),
            Outcome::refused(
                "Quote the current user request that explicitly asks for this change.",
            ),
        );
        return;
    }
    let (reply, result) = oneshot::channel();
    if writer
        .0
        .send(ConversationCommand::ManageScheduled {
            bot: bot.0,
            args: called.args.clone(),
            reply,
        })
        .is_err()
    {
        decision.decide(
            Decider::plugin(TOOL),
            Outcome::refused("The Conversation writer is unavailable."),
        );
        return;
    }
    commands.entity(called.call).insert(Running::answering(
        AsyncComputeTaskPool::get(),
        &wake,
        async move {
            match result.await {
                Ok(Ok(value)) => ToolResult::success(ToolOutput::json(value)),
                _ => ToolResult::failed(ToolExecutionError::other(
                    "Could not read or update Scheduled Tasks.",
                )),
            }
        },
    ));
}

pub(super) fn arm(world: &mut World, id: Uuid, bot: Uuid, deadline: Option<DateTime<Utc>>) {
    remove_alarm(world, id);
    if let Some(deadline) = deadline {
        world.spawn((
            WakeAt(SystemTime::from(deadline)),
            Alarm { id, bot, deadline },
        ));
    }
}

pub(super) fn remove_alarm(world: &mut World, id: Uuid) {
    let mut alarms = world.query::<(Entity, &Alarm)>();
    if let Some((entity, _)) = alarms.iter(world).find(|(_, alarm)| alarm.id == id) {
        world.despawn(entity);
    }
}

pub(super) fn discard_alarms(world: &mut World, bot: Uuid) {
    let mut alarms = world.query::<(Entity, &Alarm)>();
    let matching: Vec<_> = alarms
        .iter(world)
        .filter(|(_, alarm)| alarm.bot == bot)
        .map(|(entity, _)| entity)
        .collect();
    for entity in matching {
        world.despawn(entity);
    }
}

pub(super) fn stop(world: &mut World, run: Uuid) {
    let wanted = agent_id(run);
    let mut agents = world.query::<(Entity, &AgentId)>();
    if let Some((agent, _)) = agents.iter(world).find(|(_, agent)| **agent == wanted) {
        world.trigger(StopTurn::new(agent));
        return;
    }
    let mut spawns = world.query::<(Entity, &ScheduledSpawn)>();
    if let Some((request, _)) = spawns.iter(world).find(|(_, request)| request.0 == run) {
        world.despawn(request);
    }
}

pub(super) fn admit(
    outgoing: &mpsc::UnboundedSender<ConversationCommand>,
    alarm: &Alarm,
    history: History,
) -> Result<Option<Run>, ApiError> {
    let (reply, result) = sync::sync_channel(1);
    outgoing
        .send(ConversationCommand::StartScheduled {
            bot: alarm.bot,
            id: alarm.id,
            deadline: alarm.deadline,
            history,
            reply,
        })
        .map_err(|_| UNAVAILABLE)?;
    result.recv().map_err(|_| UNAVAILABLE)?
}

pub(super) fn spawn(world: &mut World, root: Entity, run: Uuid, plan: Plan, model: Connection) {
    let mut request = SpawnSubagent::task(plan.name, plan.instructions);
    request.id = Some(agent_id(run));
    world.spawn((request, ForAgent(root), ScheduledSpawn(run), model));
}

fn connect_spawned_run(
    spawned: On<Add<SpawnedAgent>>,
    runs: Query<(&SpawnedAgent, &Connection), With<ScheduledSpawn>>,
    mut commands: Commands,
) {
    if let Ok((&SpawnedAgent(agent), model)) = runs.get(spawned.entity) {
        // The parent may still be using the connection of an older chat Turn.
        commands
            .entity(agent)
            .insert((model.clone(), ModelChoice(model.spec.reference())));
    }
}

fn agent_id(id: Uuid) -> AgentId {
    AgentId(format!("{id}{AGENT_SUFFIX}"))
}

pub(super) fn failed(world: &mut World, id: Uuid, reason: &str) {
    if world
        .resource::<Writer>()
        .finish(id, format!("Failed: {reason}"))
        .is_err()
    {
        world.write_message(rig_harness::AppExit::error());
    }
}

impl Writer {
    fn finish(&self, id: Uuid, text: String) -> Result<Option<i64>, ApiError> {
        let (reply, result) = sync::sync_channel(1);
        self.0
            .send(ConversationCommand::FinishScheduled { id, text, reply })
            .map_err(|_| UNAVAILABLE)?;
        result.recv().map_err(|_| UNAVAILABLE)?
    }
}

fn on_spawn_settled(
    settled: On<Add<Settled>>,
    spawns: Query<(&ScheduledSpawn, &Outcome), Without<SpawnedAgent>>,
    writer: Res<Writer>,
    mut commands: Commands,
) {
    let Ok((spawn, outcome)) = spawns.get(settled.entity) else {
        return;
    };
    let reason = outcome
        .0
        .as_ref()
        .err()
        .map_or("Rig did not start a Subagent.", |err| &err.message);
    if writer.finish(spawn.0, format!("Failed: {reason}")).is_err() {
        commands.write_message(rig_harness::AppExit::error());
    }
}

fn model_failure(error: &ErrorReport) -> String {
    if let Some(status) = error.http_status {
        return format!("Failed: the model provider returned HTTP {status}.");
    }
    let reason = match error.kind {
        ErrorKind::Http => "the model provider could not be reached",
        ErrorKind::Timeout => "the model request timed out",
        ErrorKind::Response | ErrorKind::Json => "the model provider returned an invalid response",
        ErrorKind::Provider | ErrorKind::ProviderResponse => {
            "the model provider rejected the request"
        }
        ErrorKind::HandlerUnavailable => "the model connection was unavailable",
        _ => "Rig could not complete the model request",
    };
    format!("Failed: {reason}.")
}

fn scheduled_id(agent: &str) -> Option<Uuid> {
    agent.strip_suffix(AGENT_SUFFIX)?.parse().ok()
}

fn on_model_failure(
    settled: On<Add<Settled>>,
    calls: Query<(&ForAgent, &CallOf, &Outcome), With<ModelRequest>>,
    turns: Query<&Turn>,
    agents: Query<(&AgentId, Option<&SpawnedBy>)>,
    mut commands: Commands,
) {
    let Ok((&ForAgent(agent), &CallOf(turn), outcome)) = calls.get(settled.entity) else {
        return;
    };
    let (Err(error), Ok(turn)) = (&outcome.0, turns.get(turn)) else {
        return;
    };
    let mut parent = agent;
    while let Ok((id, Some(spawned_by))) = agents.get(parent) {
        if scheduled_id(&id.0).is_some() {
            // Provider diagnostics may contain response bodies and credentials.
            commands.entity(agent).insert(ModelFailure {
                turn: turn.index,
                reason: model_failure(error),
            });
            break;
        }
        parent = spawned_by.parent();
    }
}

fn on_report(
    added: On<Add<Report>>,
    mut reports: Query<(&mut Incoming, &ForAgent)>,
    roots: Query<&BotAgent>,
    failures: Query<(&AgentId, &Conversation, &ModelFailure)>,
    writer: Res<Writer>,
    mut commands: Commands,
) {
    let Ok((mut incoming, &ForAgent(root))) = reports.get_mut(added.entity) else {
        return;
    };
    let Some(sender) = incoming.author.from.as_deref() else {
        return;
    };
    let id = scheduled_id(sender);
    if let Some((_, _, failure)) = failures.iter().find(|(agent, conversation, failure)| {
        agent.0 == sender
            && conversation.turns().next_back().is_some_and(|(_, turn)| {
                turn.index == failure.turn && matches!(turn.end, Some(TurnEnd::Failed { .. }))
            })
    }) {
        *incoming.text_mut() = failure.reason.clone();
    }
    let (Some(id), Ok(&BotAgent(bot))) = (id, roots.get(root)) else {
        return;
    };
    // Rig emits this Report after the Subagent is finished, including when it was waiting
    // for delegated work. Commit before Inbox delivery can wake or steer the parent.
    let committed = writer.finish(id, incoming.text().to_owned());
    if let Ok(Some(message)) = committed {
        incoming.mode = DeliveryMode::Inform;
        commands
            .entity(added.entity)
            .insert(CommittedReport(message));
    } else {
        if committed.is_err() {
            commands.write_message(rig_harness::AppExit::error());
        }
        // A committed cancellation (or a duplicate Report) wins over model delivery too.
        if let (Some(agent), Some(request)) = (&incoming.author.from, &incoming.author.request) {
            let _ = writer.0.send(ConversationCommand::ConsumedReport {
                bot,
                report: crate::store::work::Report {
                    request: request.0.clone(),
                    agent: agent.clone(),
                },
            });
        }
        let sender = incoming.author.from.clone();
        let entity = added.entity;
        commands.queue(move |world: &mut World| {
            if let Some(mut awaiting) = world.get_mut::<Awaiting>(root) {
                awaiting
                    .0
                    .retain(|request| sender.as_deref() != Some(request.to.0.as_str()));
            }
            world.despawn(entity);
        });
    }
}

fn record_delivery(
    delivered: On<Add<DeliveredAs>>,
    reports: Query<(&CommittedReport, &DeliveredAs, &ForAgent)>,
    mut histories: Query<&mut ObservationalHistory>,
) {
    if let Ok((report, entry, agent)) = reports.get(delivered.entity)
        && let Ok(mut history) = histories.get_mut(agent.0)
    {
        history.committed(entry.0, report.0);
    }
}
