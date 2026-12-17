use std::collections::HashMap;
use std::sync::Arc;

use bevy_ecs::relationship::RelationshipTarget;
use metheus_daemon_core::store::recovery::dispatch::Settlement;
use rig_basics::subagents::{Awaiting, MESSAGE, Request, TASK, WAIT};
use rig_core::message::{Message, ToolCall, ToolResultContent};
use rig_harness::prelude::*;
use schemars::JsonSchema;
use serde::Deserialize;

use super::conversation::{AuthoredInputs, BotAgent};
use super::tool_discovery::{Loading, Native};
use super::tool_observability::{Receipts, capture_receipts};
use super::work_control::{Tasks, activity};

#[cfg(test)]
mod tests;
mod waits;

pub(super) const REDIRECT_WORK: &str = "redirect_work";
const SUPERSEDED: &str = "Result superseded by the user's correction.";

pub(super) fn install(app: &mut App) {
    Native::root_only(Loading::Core, REDIRECT_WORK, "Redirect active work")
        .aliases(&[
            "change direction",
            "correct instructions",
            "调整工作方向",
            "纠正指令",
        ])
        .register(app);
    app.add_open_tool(
        REDIRECT_WORK,
        "Send a correction to one of your Subagents. Use only when a current user message \
         clearly identifies the operation to change. Earlier results for the affected work \
         are superseded. For a scheduled Run, use the active agent ID from work_status. \
         The correction applies to this Run only. Use message for ordinary communication \
         without a correction.",
        ToolOptions::default(),
        redirect,
    )
    .register_required_components::<SpawnedBy, Receipts>()
    .add_observer(waits::on_acceptance)
    .add_observer(waits::on_wait)
    .add_observer(skip_on_acceptance)
    .add_observer(record_delivery)
    .add_systems(
        AgentPass,
        (
            skip_while_pending
                .after(GateSystems::After)
                .before(GateSystems::Fallback),
            capture_receipts.in_set(PrepareSystems::Input),
            mask_superseded.in_set(PrepareSystems::Edit),
        ),
    );
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RedirectArgs {
    /// The single affected Subagent's ID from task or work_status.
    agent: String,
    /// The correction, with enough context for the Subagent to redo affected work.
    text: String,
    /// An exact quote of the change requested in a current user message.
    evidence: String,
}

#[derive(Component)]
pub(super) struct Correction;

#[derive(Component, Default)]
struct Revisions {
    // The entry that changed this operation. Earlier calls belong to its original instructions.
    received: Option<MessageId>,
    // An older report from this particular Subagent cannot answer its revised request.
    sent: HashMap<String, CallRef>,
}

fn redirect(
    called: On<ToolCalled<RedirectArgs>>,
    roots: Query<(&BotAgent, &Spawned)>,
    tasks: Tasks,
    calls: Query<&InReply>,
    inputs: AuthoredInputs,
    mut decisions: Query<&mut Decision>,
    mut commands: Commands,
) {
    let Ok(mut decision) = decisions.get_mut(called.call) else {
        return;
    };
    if decision.is_decided() {
        return;
    }
    let text = called.args.text.trim();
    let target = || {
        let (bot, children) = roots.get(called.agent).ok()?;
        let place = calls.get(called.call).ok()?;
        if text.is_empty() || inputs.evidence(called.call, &called.args.evidence)?.bot != bot.0 {
            return None;
        }
        let wanted = called.args.agent.trim();
        let mut matches = children
            .iter()
            .filter_map(|child| tasks.get(child).ok())
            .filter(|(_, id, ..)| id.0 == wanted || id.short() == wanted);
        let (entity, id, title, lifecycle, busy, scheduled) = matches.next()?;
        (matches.next().is_none()
            && (scheduled.is_none() || activity(lifecycle, busy, scheduled).is_some()))
        .then_some((entity, id, title, busy, place.at()))
    };
    let result = if let Some((target, id, title, busy, at)) = target() {
        // Use the same request identity and report contract as SubagentsPlugin::message.
        let request = super::recovery::request_id(&called.agent_id, at);
        let asked = Request {
            id: request.clone(),
            to: id.clone(),
        };
        let mut caller = commands.entity(called.agent);
        caller
            .entry::<Awaiting>()
            .or_default()
            .and_modify(|mut open| open.0.push(asked));
        let id = id.0.clone();
        caller
            .entry::<Revisions>()
            .or_default()
            .and_modify(move |mut revisions| {
                let previous = revisions.sent.entry(id).or_insert(at);
                *previous = (*previous).max(at);
            });
        if !busy {
            commands.entity(target).insert(EffectParent(called.effect));
        }
        let author = Author::agent(called.agent_id.clone(), Some(request));
        commands.spawn((
            Incoming::new(text, DeliveryMode::Steer).with_author(author),
            ForAgent(target),
            Effect::with_parent_id(Some(called.effect)),
            Correction,
        ));
        ToolResult::success(format!("Correction sent to {} for its next step.", title.0).into())
    } else {
        ToolResult::failed(ToolExecutionError::refused(
            "A correction requires an exact quote from a current user message and one Subagent ID \
             from this Conversation.",
        ))
    };
    decision.decide(Decider::plugin(REDIRECT_WORK), result);
}

// Like Rig's ReadyToStart, but include calls still Waiting behind a conflicting write.
// InReply keeps this scoped to model-requested tools, including their replacements.
type OpenReplyCalls = (
    ToolCalls,
    With<InReply>,
    With<Admitted>,
    Without<Started>,
    Without<Outcome>,
    Without<Settled>,
    Without<Holds>,
    Without<SupersededBy>,
    Without<Interrupted>,
);

// Rig 0.47.1 accepts messages after applying Gate decisions. Its start system
// checks Decision again before dispatch, so decide synchronously at acceptance.
fn skip_on_acceptance(
    accepted: On<Add<Started>>,
    corrections: Query<&ForAgent, With<Correction>>,
    mut calls: Query<(&ForAgent, &mut Decision), OpenReplyCalls>,
) {
    if let Ok(&ForAgent(target)) = corrections.get(accepted.entity) {
        skip_obsolete(target, &mut calls);
    }
}

// The old model may return tools later, or a held tool may become eligible.
// Delivery to the next model request answers the Incoming, ending this gate.
type PendingCorrection = (
    IncomingMessages,
    With<Correction>,
    With<Started>,
    Without<Outcome>,
    Without<Settled>,
    Without<SupersededBy>,
);

fn skip_while_pending(
    corrections: Query<(&ForAgent, &Decision), PendingCorrection>,
    mut calls: Query<(&ForAgent, &mut Decision), OpenReplyCalls>,
) {
    for (&ForAgent(target), decision) in &corrections {
        if !decision.is_decided() {
            skip_obsolete(target, &mut calls);
        }
    }
}

fn skip_obsolete(target: Entity, calls: &mut Query<(&ForAgent, &mut Decision), OpenReplyCalls>) {
    for (&ForAgent(agent), mut decision) in calls {
        if agent == target && !decision.is_decided() {
            decision.decide(
                Decider::plugin(REDIRECT_WORK),
                ToolResult::skipped("A parent correction arrived before this call started."),
            );
        }
    }
}

fn record_delivery(
    delivered: On<Add<DeliveredAs>>,
    corrections: Query<(&DeliveredAs, &ForAgent), With<Correction>>,
    mut commands: Commands,
) {
    if let Ok((&DeliveredAs(entry), &ForAgent(target))) = corrections.get(delivered.entity) {
        commands
            .entity(target)
            .entry::<Revisions>()
            .or_default()
            .and_modify(move |mut revisions| {
                revisions.received = revisions.received.max(Some(entry));
            });
    }
}

fn report_request<'a>(author: &'a Author, recipient: &AgentId) -> Option<(&'a str, CallRef)> {
    if author.kind != AuthorKind::Agent {
        return None;
    }
    let (owner, at) = author.request.as_ref()?.0.split_once(':')?;
    if owner != recipient.0 {
        return None;
    }
    let (reply, index) = at.split_once('/')?;
    Some((
        author.from.as_deref()?,
        CallRef {
            reply: reply.parse().ok()?,
            index: index.parse().ok()?,
        },
    ))
}

type NewTurnCall = (Added<Admitted>, With<TurnCall>);

#[derive(Component)]
pub(super) struct SupersededEntries(pub(super) Vec<MessageId>);

fn mask_superseded(
    mut requests: Query<(Entity, &ForAgent, &mut ModelRequest), NewTurnCall>,
    agents: Query<(&AgentId, &Revisions, Option<&Receipts>)>,
    mut commands: Commands,
) {
    for (call, &ForAgent(agent), mut request) in &mut requests {
        let (Ok((recipient, revisions, receipts)), Some(history)) =
            (agents.get(agent), &mut request.history)
        else {
            continue;
        };
        let mut prior_calls = None;
        let mut edits = Vec::new();
        let mut superseded = Vec::new();
        for entry in history.entries() {
            let content = match entry.message {
                Message::Assistant(reply) => {
                    prior_calls = revisions
                        .received
                        .filter(|correction| entry.id < *correction)
                        .map(|_| CallRef::calls(entry.id, reply).collect::<Vec<_>>());
                    continue;
                }
                Message::User { content } => content,
                _ => continue,
            };
            let report = entry
                .author
                .and_then(|author| report_request(author, recipient));
            let obsolete_report = report.is_some_and(|(sender, at)| {
                revisions
                    .received
                    .is_some_and(|correction| at.reply < correction)
                    || revisions
                        .sent
                        .get(sender)
                        .is_some_and(|cutoff| at < *cutoff)
            });
            let replacement = if obsolete_report {
                superseded.push(entry.id);
                let header = entry.author.and_then(Author::header).unwrap_or_default();
                Some((Message::user(format!("{header}\n{SUPERSEDED}")), false))
            } else {
                prior_calls
                    .as_mut()
                    .and_then(|calls| project_results(content, calls, receipts))
                    .map(|message| (message, true))
            };
            if let Some((replacement, clear_facts)) = replacement
                && let Some(mut revised) = history.entry(entry.index)
            {
                revised.message = Arc::new(replacement);
                if clear_facts {
                    revised.facts = Default::default();
                }
                edits.push((entry.index, revised));
            }
        }
        for (index, entry) in edits {
            history.restore(index..index + 1, [entry], Author::plugin(REDIRECT_WORK));
        }
        if !superseded.is_empty() {
            commands.entity(call).insert(SupersededEntries(superseded));
        }
    }
}

fn project_results(
    content: &[UserContent],
    calls: &mut Vec<(CallRef, &ToolCall)>,
    receipts: Option<&Receipts>,
) -> Option<Message> {
    let mut revised = None;
    for (index, item) in content.iter().enumerate() {
        let Some(result) = item.as_tool_result() else {
            continue;
        };
        // Rig pairs the nth result for an id with the nth call for that id.
        // Coordination calls also occupy a place in the assistant reply.
        let at = calls
            .iter()
            .position(|(_, call)| call.id == result.call)
            .map(|index| calls.remove(index).0);
        let name = result.name.as_str();
        if matches!(name, TASK | MESSAGE | WAIT) {
            continue;
        }
        let settlement = at
            .and_then(|at| receipts?.0.get(&at).copied())
            .unwrap_or(Settlement::Unknown);
        let text = match settlement {
            Settlement::Completed => {
                format!("Executed. {name} completed. Earlier conclusions are obsolete.")
            }
            Settlement::Rejected => format!("Not executed. {name} did not run."),
            Settlement::Unknown => format!(
                "Outcome unknown for {name}. Verify external state before repeating. Fresh approval is required."
            ),
        };
        revised.get_or_insert_with(|| content.to_vec())[index] =
            UserContent::ToolResult(rig_core::message::ToolResult {
                name: result.name.clone(),
                call: result.call.clone(),
                content: vec![ToolResultContent::text(text)],
                is_error: !matches!(settlement, Settlement::Completed),
            });
    }
    revised.map(|content| Message::User { content })
}
