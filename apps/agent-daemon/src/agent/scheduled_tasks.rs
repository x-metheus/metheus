use std::sync::mpsc as sync;
use std::time::SystemTime;

use bevy_tasks::AsyncComputeTaskPool;
use chrono::{DateTime, Utc};
use rig_basics::subagents::{Awaiting, Report, SpawnSubagent, SpawnedAgent};
use rig_core::tool::ToolOutput;
use rig_harness::prelude::*;
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use super::conversation::{BotAgent, ConversationTools, ModelUserInput};
use super::subagent_retry::{CommittedReport, Work};
use super::work_control::authored_evidence;
use crate::api::{ApiError, ConversationCommand, UNAVAILABLE};
use crate::store::{
    History, SubagentFailure,
    scheduled_tasks::{
        Action, Arguments, INVALID_FINDINGS, Plan, Published, Report as ScheduledReport,
        ReportingMode, Run,
    },
};

const TOOL: &str = "scheduled_tasks";
const AGENT_SUFFIX: &str = "-scheduled";
const FINDINGS_PROMPT: &str = r#"Return a JSON object as your final answer.
Use this shape: {"findings":[{"key":"source:record-id","text":"User-facing finding in Markdown."}]}
Return {"findings":[]} when there are no findings to report.
Give each finding a stable key based on its source, such as a repository and release tag or a feed and entry ID.
Reuse that key every time you observe the same finding, even when its description changes.
Include the observed version when each version is a distinct finding. Follow any identity rules in the task instructions.
Keep wording and check timestamps out of the key. The Daemon filters previously reported keys before publishing."#;

#[derive(Resource)]
pub(super) struct Writer(mpsc::UnboundedSender<ConversationCommand>);

#[derive(Component)]
pub(super) struct Alarm {
    pub(super) id: Uuid,
    pub(super) bot: Uuid,
    pub(super) deadline: DateTime<Utc>,
}

#[derive(Component)]
struct ScheduledSpawn(ScheduledRun);

#[derive(Component, Clone, Copy)]
pub(super) struct ScheduledRun {
    pub(super) id: Uuid,
    pub(super) task: Uuid,
    pub(super) recurring: bool,
    pub(super) stopped: bool,
    reporting_mode: ReportingMode,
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
             Set reportingMode to new_findings when the user asks to hear only about new findings. \
             Preserve any user instructions on what counts as a distinct finding. Use every_action \
             when asked to report each completed Action. Omit reportingMode to keep the plan's mode \
             on edit or default to every_action on create. Confirm the saved reporting mode, \
             name, zone and nextLocalOccurrence if enabled. \
             Identify the plan from list and ask when the target is ambiguous. Use cancel for \
             one-time plans and enable or disable for recurring plans. Cancelling or disabling also \
             stops the active Run. Edits affect future Runs. Use work_status for active Run \
             progress, redirect_work to correct a Run, and stop_work to stop just the current \
             Run of a recurring task. Results are delivered into this Conversation.",
            ToolOptions::default(),
            manage,
        )
        .add_observer(connect_spawned_run)
        .add_observer(on_spawn_settled)
        .add_observer(on_report);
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
        if let Some(mut run) = world.get_mut::<ScheduledRun>(agent) {
            run.stopped = true;
        }
        world.trigger(StopTurn::new(agent));
        return;
    }
    let mut spawns = world.query::<(Entity, &ScheduledSpawn)>();
    if let Some((request, _)) = spawns.iter(world).find(|(_, request)| request.0.id == run) {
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
    let run = ScheduledRun {
        id: run,
        task: plan.id,
        recurring: plan.is_recurring(),
        stopped: false,
        reporting_mode: plan.reporting_mode,
    };
    let mut request = SpawnSubagent::task(plan.name, plan.instructions);
    request.id = Some(agent_id(run.id));
    world.spawn((request, ForAgent(root), ScheduledSpawn(run), model));
}

fn connect_spawned_run(
    spawned: On<Add<SpawnedAgent>>,
    runs: Query<(&SpawnedAgent, &Connection, &ScheduledSpawn)>,
    mut commands: Commands,
) {
    if let Ok((&SpawnedAgent(agent), model, run)) = runs.get(spawned.entity) {
        // The parent may still be using the connection of an older chat Turn.
        commands
            .entity(agent)
            .insert((model.clone(), ModelChoice(model.spec.reference()), run.0));
        if run.0.reporting_mode == ReportingMode::NewFindings {
            // Keep result formatting out of the work brief saved for a confirmed retry.
            commands.spawn((
                PromptSection::new(
                    PromptSection::ORDER_ROLE + 2,
                    "scheduled_findings",
                    FINDINGS_PROMPT,
                ),
                SectionOf(agent),
            ));
        }
    }
}

fn agent_id(id: Uuid) -> AgentId {
    AgentId(format!("{id}{AGENT_SUFFIX}"))
}

pub(super) fn failed(world: &mut World, run: Uuid, plan: Plan, reason: &str) {
    let failure = SubagentFailure::new(
        SpawnSubagent::task(plan.name, plan.instructions),
        reason.to_owned(),
        false,
    );
    if world
        .resource::<Writer>()
        .finish(run, ScheduledReport::Failed(Box::new(failure)))
        .is_err()
    {
        world.write_message(rig_harness::AppExit::error());
    }
}

impl Writer {
    pub(super) fn stop_run(&self, bot: Uuid, run: Uuid) -> Result<bool, ApiError> {
        let (reply, result) = sync::sync_channel(1);
        self.0
            .send(ConversationCommand::StopScheduledRun { bot, run, reply })
            .map_err(|_| UNAVAILABLE)?;
        result.recv().map_err(|_| UNAVAILABLE)?
    }

    fn finish(&self, id: Uuid, report: ScheduledReport) -> Result<Option<Published>, ApiError> {
        let (reply, result) = sync::sync_channel(1);
        self.0
            .send(ConversationCommand::FinishScheduled { id, report, reply })
            .map_err(|_| UNAVAILABLE)?;
        result.recv().map_err(|_| UNAVAILABLE)?
    }
}

fn on_spawn_settled(
    settled: On<Add<Settled>>,
    spawns: Query<(&ScheduledSpawn, &SpawnSubagent, &Outcome), Without<SpawnedAgent>>,
    writer: Res<Writer>,
    mut commands: Commands,
) {
    let Ok((scheduled, spawn, outcome)) = spawns.get(settled.entity) else {
        return;
    };
    let reason = outcome
        .0
        .as_ref()
        .err()
        .map_or("Rig did not start a Subagent.", |err| &err.message);
    let failure = SubagentFailure::new(spawn.clone(), reason.to_owned(), false);
    if writer
        .finish(scheduled.0.id, ScheduledReport::Failed(Box::new(failure)))
        .is_err()
    {
        commands.write_message(rig_harness::AppExit::error());
    }
}

pub(super) fn scheduled_id(agent: &str) -> Option<Uuid> {
    agent.strip_suffix(AGENT_SUFFIX)?.parse().ok()
}

fn on_report(
    added: On<Add<Report>>,
    mut reports: Query<(&mut Incoming, &ForAgent)>,
    roots: Query<&BotAgent>,
    work: Query<(&AgentId, &Conversation, Option<&Work>, &ScheduledRun)>,
    writer: Res<Writer>,
    mut commands: Commands,
) {
    let Ok((mut incoming, &ForAgent(root))) = reports.get_mut(added.entity) else {
        return;
    };
    let Some(sender) = incoming.author.from.as_deref() else {
        return;
    };
    let (Some(id), Ok(&BotAgent(bot))) = (scheduled_id(sender), roots.get(root)) else {
        return;
    };
    let execution = work.iter().find(|(agent, ..)| agent.0 == sender);
    let failure = execution.and_then(|(_, conversation, work, _)| work?.failure(conversation));
    let report = if let Some(failure) = failure {
        ScheduledReport::Failed(Box::new(failure))
    } else if let Some((_, _, work, run)) = execution
        && run.reporting_mode == ReportingMode::NewFindings
        && !matches!(incoming.author.kind, AuthorKind::Plugin(_))
    {
        ScheduledReport::findings(incoming.text()).unwrap_or_else(|| match work {
            Some(work) => {
                ScheduledReport::Failed(Box::new(work.failed(INVALID_FINDINGS.to_owned())))
            }
            None => ScheduledReport::InvalidFindings,
        })
    } else {
        ScheduledReport::Completed(incoming.text().to_owned())
    };
    // Rig emits this Report after the Subagent is finished, including when it was waiting
    // for delegated work. Commit before Inbox delivery can wake or steer the parent.
    let committed = writer.finish(id, report);
    if let Ok(Some(published)) = committed {
        *incoming.text_mut() = published.text;
        incoming.mode = DeliveryMode::Inform;
        commands
            .entity(added.entity)
            .insert(CommittedReport(published.message));
    } else {
        if committed.is_err() {
            commands.write_message(rig_harness::AppExit::error());
        }
        // Quiet completions and ineligible Reports also skip model delivery.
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
