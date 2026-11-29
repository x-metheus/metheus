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

use super::conversation::{BotAgent, ConversationTools, ModelUserInput};
use super::scheduled_tasks::{self, ScheduledRun, Writer};

const WORK_STATUS: &str = "work_status";
const STOP_WORK: &str = "stop_work";

const BOT_GUIDANCE: &str = "When the user asks about ongoing work, use work_status and the reports \
    you have received. Say what is running or waiting without interrupting it. If a progress, \
    correction, or stop request could refer to more than one operation, ask which one and leave \
    them running. For a clear correction, use redirect_work on the specific Subagent, including every \
    dependent part it must update. Use message for ordinary coordination. Leave independent \
    Subagents working. Acknowledge the change and let the corrected work report back. Use current \
    results for the revised answer. When the user explicitly asks to stop one operation, use \
    stop_work on its Subagent. For scheduled work, use the agent ID from work_status. A Run \
    correction is only for that occurrence. Stopping the current recurring Run keeps the \
    schedule enabled. Use scheduled_tasks to edit or disable the saved plan. Explain any \
    uncertainty about side effects already in flight.";

const SUBAGENT_GUIDANCE: &str = "Follow corrections from your parent Agent before acting on or \
    reporting results. A result from earlier instructions can arrive after a correction. Treat \
    it as obsolete where it conflicts with the correction, redo the affected lookup or work, \
    and update any conclusions that depend on it before you report.";

pub(super) fn install(app: &mut App) {
    app.world_mut()
        .resource_mut::<ConversationTools>()
        .root_only
        .extend([WORK_STATUS, STOP_WORK]);
    app.add_observer(|added: On<Add<BotAgent>>, mut commands: Commands| {
        commands.spawn((guidance(BOT_GUIDANCE), SectionOf(added.entity)));
    })
    .add_observer(|added: On<Add<Subtask>>, mut commands: Commands| {
        commands.spawn((guidance(SUBAGENT_GUIDANCE), SectionOf(added.entity)));
    })
    .add_open_tool(
        WORK_STATUS,
        "List the IDs, titles, and current activity of your ongoing Subagents, including scheduled \
         Runs and their plan IDs, without affecting them. Ask which operation the user means if \
         more than one is plausible.",
        ToolOptions { footprint: Some(Touches::Independent) },
        work_status,
    )
    .add_open_tool(
        STOP_WORK,
        "Stop one ongoing Subagent and the work it delegated. For a recurring Scheduled Task, \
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
    roots: Query<Option<&Spawned>, With<BotAgent>>,
    tasks: Tasks,
    mut decisions: Query<&mut Decision>,
) {
    let (Ok(children), Ok(mut decision)) =
        (roots.get(called.agent), decisions.get_mut(called.call))
    else {
        return;
    };
    if decision.is_decided() {
        return;
    }
    let work: Vec<_> = children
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
    tasks: Tasks,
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
        .filter(|(_, id, ..)| id.0 == wanted || id.short() == wanted);
    let (target, title, scheduled) = match (from_user, targets.next(), targets.next()) {
        (true, Some((target, _, title, lifecycle, active, scheduled)), None)
            if activity(lifecycle, active, scheduled).is_some() =>
        {
            (target, title, scheduled)
        }
        _ => {
            decision.decide(
                Decider::plugin(STOP_WORK),
                ToolResult::failed(ToolExecutionError::refused(
                    "Stopping work requires an exact cancellation quote from the latest user message \
                     and one ongoing Subagent ID from this Conversation. Use work_status to check the target.",
                )),
            );
            return;
        }
    };
    let result = match scheduled {
        None => {
            commands.trigger(StopTurn::new(target));
            ToolResult::success(
                format!(
                    "Stop requested for {}. Any external action already dispatched may have run.",
                    title.0
                )
                .into(),
            )
        }
        Some(run) if !run.recurring => ToolResult::failed(ToolExecutionError::refused(
            "Use scheduled_tasks to cancel a one-time plan and its Run.",
        )),
        Some(run) => {
            let run = run.id;
            match writer.stop_run(bot.0, run) {
                Ok(true) => {
                    commands.queue(move |world: &mut World| scheduled_tasks::stop(world, run));
                    ToolResult::success(
                        format!(
                            "Stopped the current Run of {}. Future occurrences remain enabled. \
                         Any external action already dispatched may have run.",
                            title.0
                        )
                        .into(),
                    )
                }
                Ok(false) => ToolResult::failed(ToolExecutionError::refused(
                    "That Run is no longer active. Use work_status to check ongoing work.",
                )),
                Err(_) => ToolResult::failed(ToolExecutionError::other(
                    "Could not stop the scheduled Run.",
                )),
            }
        }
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
