use bevy_ecs::relationship::RelationshipTarget;
use rig_basics::subagents::{Lifecycle, Subtask};
use rig_harness::prelude::{
    ActiveTurn, Add, AgentId, AgentTitle, App, AppToolsExt, Commands, Conversation, Decider,
    Decision, Entity, Has, On, PromptSection, Query, Res, SectionOf, Spawned, StopTurn, ToolCalled,
    ToolExecutionError, ToolOptions, ToolResult, Touches, With, World,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use super::Writer;
use super::conversation::{BotAgent, ModelUserInput};
use super::scheduled_tasks::{self, Checking, ScheduledRun};

const WORK_STATUS: &str = "work_status";
const STOP_WORK: &str = "stop_work";

const BOT_GUIDANCE: &str = "When the user asks about ongoing work, use work_status and the reports \
    you have received. Say what is running or waiting without interrupting it. If a progress, \
    correction, or stop request could refer to several operations or to a saved plan and its \
    active Run, ask which one before acting. For a clear correction, use redirect_work on the \
    specific Subagent, including every dependent part it must update. Use message for ordinary \
    coordination. Leave independent Subagents working. Acknowledge the correction and let the \
    work report back. Use current results for the revised answer. When the user explicitly asks to stop one operation, use \
    stop_work on its Subagent or Precheck. For scheduled work, use the agent ID from work_status. \
    A Run correction is only for that occurrence. Stopping the current recurring Run keeps the \
    schedule enabled. Use discover_scheduled_tasks to load scheduled_tasks for saved plan changes. \
    Explain any uncertainty about side effects already in flight.";

const SUBAGENT_GUIDANCE: &str = "Follow corrections from your parent Agent before acting on or \
    reporting results. A result from earlier instructions can arrive after a correction. Treat \
    it as obsolete where it conflicts with the correction, redo the affected lookup or work, \
    and update any conclusions that depend on it before you report.";

pub(super) fn install(app: &mut App) {
    use super::tool_discovery::Native;
    Native::root_only(WORK_STATUS, "Check work and plan status")
        .core()
        .register(app);
    Native::root_only(STOP_WORK, "Stop active work or a Run")
        .core()
        .register(app);
    app.add_observer(|added: On<Add<BotAgent>>, mut commands: Commands| {
        commands.spawn((guidance(BOT_GUIDANCE), SectionOf(added.entity)));
    })
    .add_observer(|added: On<Add<Subtask>>, mut commands: Commands| {
        commands.spawn((guidance(SUBAGENT_GUIDANCE), SectionOf(added.entity)));
    })
    .add_open_tool(
        WORK_STATUS,
        "List the IDs, titles, and current activity of your ongoing Subagents and Scheduled Task \
         Runs, including the plan ID and current stage for a Precheck, without affecting them. Ask which operation the user means if \
         more than one is plausible.",
        ToolOptions { footprint: Some(Touches::Independent) },
        work_status,
    )
    .add_open_tool(
        STOP_WORK,
        "Stop one ongoing Subagent or Scheduled Task Run and the work it delegated. For a recurring Scheduled Task, \
         stop only its current Run and keep future occurrences enabled. Use only for an explicit \
         user cancellation that identifies one operation. Ask for clarification if the target is unclear.",
        ToolOptions::default(),
        stop_work,
    );
}

fn guidance(text: &str) -> PromptSection {
    PromptSection::new(PromptSection::ORDER_ROLE + 2, "conversation_work", text)
}

pub(super) type Tasks<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static AgentId,
        &'static AgentTitle,
        &'static Lifecycle,
        Has<ActiveTurn>,
        Option<&'static ScheduledRun>,
    ),
    With<Subtask>,
>;

pub(super) fn activity(
    lifecycle: &Lifecycle,
    active: bool,
    scheduled: Option<&ScheduledRun>,
) -> Option<&'static str> {
    if scheduled.is_some_and(|run| run.stopped) {
        return None;
    }
    match (lifecycle, active) {
        (_, true) | (Lifecycle::Working, false) => Some("running"),
        (Lifecycle::WaitingOn(_), false) => Some("waiting for delegated work"),
        (Lifecycle::Finished(_), false) => None,
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StatusArgs {}

fn work_status(
    called: On<ToolCalled<StatusArgs>>,
    roots: Query<(&BotAgent, Option<&Spawned>)>,
    tasks: Tasks,
    checks: Query<&Checking>,
    mut decisions: Query<&mut Decision>,
) {
    let (Ok((bot, children)), Ok(mut decision)) =
        (roots.get(called.agent), decisions.get_mut(called.call))
    else {
        return;
    };
    if decision.is_decided() {
        return;
    }
    let mut work: Vec<_> = children
        .into_iter()
        .flat_map(Spawned::iter)
        .filter_map(|child| {
            let (_, id, title, lifecycle, active, scheduled) = tasks.get(child).ok()?;
            let state = activity(lifecycle, active, scheduled)?;
            let mut work = json!({"agent": id.0, "title": title.0, "state": state});
            if let Some(run) = scheduled {
                work["scheduledTask"] = json!({"id": run.task, "recurring": run.recurring});
            }
            Some(work)
        })
        .collect();
    work.extend(
        checks
            .iter()
            .filter(|check| check.bot == bot.0)
            .map(|check| {
                json!({
                    "agent": check.agent().0, "title": check.title, "state": "running precheck",
                    "scheduledTask": {"id": check.run.task, "recurring": check.run.recurring},
                })
            }),
    );
    decision.decide(
        Decider::plugin(WORK_STATUS),
        ToolResult::success(json!(work).into()),
    );
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StopArgs {
    /// The ID from task or work_status for the one operation the user identified.
    agent: String,
    /// An exact quote of the cancellation request from the latest user message.
    evidence: String,
}

fn stop_work(
    called: On<ToolCalled<StopArgs>>,
    roots: Query<(&BotAgent, &Conversation, Option<&Spawned>)>,
    (tasks, checks): (Tasks, Query<&Checking>),
    inputs: Query<&ModelUserInput>,
    mut decisions: Query<&mut Decision>,
    writer: Res<Writer>,
    mut commands: Commands,
) {
    let (Ok((bot, conversation, children)), Ok(mut decision)) =
        (roots.get(called.agent), decisions.get_mut(called.call))
    else {
        return;
    };
    if decision.is_decided() {
        return;
    }
    let from_user = inputs
        .get(called.call)
        .ok()
        .is_some_and(|input| authored_evidence(*input, conversation, &called.args.evidence));
    let wanted = called.args.agent.trim();
    let mut targets = children
        .into_iter()
        .flat_map(Spawned::iter)
        .filter_map(|child| tasks.get(child).ok())
        .filter(|(_, id, ..)| id.0 == wanted || id.short() == wanted)
        .filter(|(_, _, _, lifecycle, active, scheduled)| {
            activity(lifecycle, *active, *scheduled).is_some()
        })
        .map(|(target, _, title, _, _, scheduled)| (Some(target), title.0.as_str(), scheduled))
        .chain(checks.iter().filter_map(|check| {
            let id = check.agent();
            (check.bot == bot.0 && (id.0 == wanted || id.short() == wanted)).then_some((
                None,
                check.title.as_str(),
                Some(&check.run),
            ))
        }));
    let (target, title, scheduled) = match (from_user, targets.next(), targets.next()) {
        (true, Some(target), None) => target,
        _ => {
            decision.decide(
                Decider::plugin(STOP_WORK),
                ToolResult::failed(ToolExecutionError::refused(
                    "Stopping work requires an exact cancellation quote from the latest user message \
                     and one ongoing operation ID from this Conversation. Use work_status to check the target.",
                )),
            );
            return;
        }
    };
    let result = if let Some(run) = scheduled {
        match writer.0.stop_scheduled_run(bot.0, run.id) {
            Ok(true) => {
                let id = run.id;
                commands.queue(move |world: &mut World| scheduled_tasks::stop(world, id));
                let future = if run.recurring {
                    " Future occurrences remain enabled."
                } else {
                    ""
                };
                let dispatched = if target.is_some() {
                    " Any external action already dispatched may have run."
                } else {
                    ""
                };
                ToolResult::success(
                    format!("Stopped the current Run of {title}.{future}{dispatched}").into(),
                )
            }
            Ok(false) if !run.recurring => ToolResult::failed(ToolExecutionError::refused(
                "Call discover_scheduled_tasks, then cancel the one-time plan and its Run with scheduled_tasks.",
            )),
            Ok(false) => ToolResult::failed(ToolExecutionError::refused(
                "That Run is no longer active. Use work_status to check ongoing work.",
            )),
            Err(_) => ToolResult::failed(ToolExecutionError::other(
                "Could not stop the scheduled Run.",
            )),
        }
    } else {
        commands.trigger(StopTurn::new(
            target.expect("a non-scheduled Subagent has an entity"),
        ));
        ToolResult::success(
            format!(
                "Stop requested for {title}. Any external action already dispatched may have run."
            )
            .into(),
        )
    };
    decision.decide(Decider::plugin(STOP_WORK), result);
}

pub(super) fn authored_evidence(
    input: ModelUserInput,
    conversation: &Conversation,
    evidence: &str,
) -> bool {
    let evidence = evidence.trim();
    !evidence.is_empty()
        && input
            .text(conversation)
            .is_some_and(|text| text.contains(evidence))
}
