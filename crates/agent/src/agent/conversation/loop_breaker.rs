//! Detect consecutive calls in the order the assistant requested them.

use std::collections::VecDeque;
use std::sync::Arc;

use rig_core::completion::Section;
use rig_core::effect::Answered;
use rig_core::message::{ToolChoice, ToolFunction, ToolResultContent};
use rig_core::tool::{ToolErrorKind, ToolOutput};
use rig_harness::prelude::*;
use serde_json::json;

use crate::agent::credential_requests;
use crate::agent::staged_reply::CARD_TOOLS;
use crate::agent::tool_discovery::SEARCH;

const SUMMARY: &str = "Repeated tool call refused. Use no tools. Summarize progress and check with the user before continuing.";

/// On the Turn from refusal through the terminal summary step.
#[derive(Component)]
pub(crate) struct ToolFreeSummary;

pub(super) fn install(app: &mut App) {
    app.register_required_components::<Turn, Tracker>()
        .add_observer(reset_on_input)
        .add_observer(finish_summary)
        .add_systems(
            AgentPass,
            (
                enqueue.in_set(Stage::Prepare).before(PrepareSystems::Input),
                release.in_set(PrepareSystems::Adapt),
                review.in_set(Stage::Review).after(ReviewSystems::Act),
                restrict_summary.in_set(PrepareSystems::Adapt),
                guard_summary.in_set(ReviewSystems::Edit),
            ),
        );
}

fn reset_on_input(
    delivered: On<Add<DeliveredIn>>,
    incoming: Query<(
        &DeliveredIn,
        &Incoming,
        Has<crate::agent::redirect::Correction>,
    )>,
    mut turns: Query<&mut Tracker>,
) {
    let Ok((&DeliveredIn(turn), message, correction)) = incoming.get(delivered.entity) else {
        return;
    };
    if (message.author.kind == AuthorKind::User || correction)
        && let Ok(mut tracker) = turns.get_mut(turn)
    {
        tracker.streak = None;
    }
}

fn finish_summary(
    settled: On<Add<Settled>>,
    summaries: Query<(), With<ToolFreeSummary>>,
    mut commands: Commands,
) {
    if summaries.contains(settled.entity) {
        commands
            .entity(settled.entity)
            .remove::<(ToolFreeSummary, Tracker)>();
    }
}

type NewRequest = (With<TurnCall>, Added<ModelRequest>);
type SettlingModel = (With<TurnCall>, ReadyToSettle, Without<SupersededBy>);

fn restrict_summary(
    mut requests: Query<(&CallOf, &mut ModelRequest), NewRequest>,
    summaries: Query<(), With<ToolFreeSummary>>,
) {
    for (&CallOf(turn), mut model) in &mut requests {
        if !summaries.contains(turn) {
            continue;
        }
        if let Some(prompt) = &mut model.prompt {
            prompt.sections.push(Section::new("tool_loop", SUMMARY));
        }
        let request = model.request_mut();
        // Rig needs a definition to preserve tool history and transmit None.
        // Prefer a non-discovery definition. No name is executable.
        if let Some(index) = request
            .tools
            .iter()
            .position(|tool| tool.name.as_str() != SEARCH)
        {
            request.tools.swap(0, index);
        }
        request.tools.truncate(1);
        request.tool_choice = Some(ToolChoice::None);
    }
}

// A provider may ignore tool_choice. Reject that completion before Commit
// can spawn a new batch and another model step. Keep its reported usage.
fn guard_summary(
    mut calls: Query<(&CallOf, &mut Outcome), SettlingModel>,
    summaries: Query<(), With<ToolFreeSummary>>,
) {
    for (&CallOf(turn), mut outcome) in &mut calls {
        if summaries.contains(turn)
            && let Ok(Answered::Completion(response)) = &mut outcome.0
            && response.tool_calls().next().is_some()
        {
            Arc::make_mut(response).error =
                Some("Tool calls are prohibited in the final progress summary.".into());
        }
    }
}

#[derive(Component, Default)]
struct Tracker {
    streak: Option<Streak>,
    pending: VecDeque<Pending>,
}

struct Pending {
    call: Entity,
    function: ToolFunction,
    hold: Option<Entity>,
}

struct Streak {
    function: ToolFunction,
    result: Signature,
    count: usize,
}

#[derive(PartialEq)]
enum Disposition {
    Success,
    Error(ToolErrorKind),
    Refused,
    Skipped,
}

#[derive(PartialEq)]
struct Signature {
    disposition: Disposition,
    output: ToolOutput,
}

fn candidate(request: &ToolRequest) -> ToolFunction {
    let mut function = request.call.function.clone();
    // JSON map equality ignores key order. The nested payload (including an
    // MCP server's own purpose or timestamp) belongs to the operation.
    for key in ["purpose", "request_id", "timestamp"] {
        function.arguments.remove(key);
    }
    function
}

impl Tracker {
    fn repeats_four(&self, function: &ToolFunction) -> bool {
        self.streak
            .as_ref()
            .is_some_and(|last| last.count >= 4 && last.function == *function)
    }

    fn record(&mut self, function: ToolFunction, outcome: &mut Outcome) {
        let result = outcome.tool_result();
        let signature = Signature {
            disposition: if let Some(error) = result.error() {
                Disposition::Error(error.kind())
            } else if result.is_refused() {
                Disposition::Refused
            } else if result.is_skipped() {
                Disposition::Skipped
            } else {
                Disposition::Success
            },
            output: result.output().clone(),
        };
        let count = self
            .streak
            .as_ref()
            .filter(|last| last.function == function && last.result == signature)
            .map_or(1, |last| last.count + 1);
        self.streak = Some(Streak {
            function,
            result: signature,
            count,
        });
        if count == 3 {
            let mut content = result.output().as_content().to_vec();
            content.push(ToolResultContent::json(json!({
                "warning": "repeated_tool_call", "consecutive_results": count,
                "guidance": "This call is making no progress. Change approach or check with the user."
            })));
            if let Ok(output) = ToolOutput::content(content) {
                *outcome = result.with_output(output).into();
            }
        }
    }
}

// Capture the assistant's arguments before any Prepare edits (e.g. repair_id).
fn enqueue(
    calls: Query<(Entity, &CallOf, &InReply, &ToolRequest), Added<InReply>>,
    mut turns: Query<(&mut Tracker, Has<ToolFreeSummary>), Without<TurnOutcome>>,
    mut commands: Commands,
) {
    let mut calls = calls.iter().collect::<Vec<_>>();
    calls.sort_unstable_by_key(|(_, _, place, _)| place.at());
    for (call, &CallOf(turn), _, request) in calls {
        let Ok((mut tracker, summary)) = turns.get_mut(turn) else {
            continue;
        };
        if summary {
            commands.entity(call).insert(Outcome::refused(SUMMARY));
            continue;
        }
        let function = candidate(request);
        let deferred = if tracker.pending.is_empty() {
            tracker.repeats_four(&function)
        } else {
            // Staged parts share an ordered reply and size budget. A later
            // card must not overtake a deferred sibling and spend its space.
            let card = CARD_TOOLS.contains(&function.name.as_str());
            tracker.pending.iter().any(|earlier| {
                earlier.function == function
                    || (card
                        && earlier.hold.is_some()
                        && CARD_TOOLS.contains(&earlier.function.name.as_str()))
            })
        };
        let hold = deferred.then(|| commands.spawn(HoldOf(call)).id());
        tracker.pending.push_back(Pending {
            call,
            function,
            hold,
        });
    }
}

// Release after Commit so even an already-answered refusal gets its own
// Review before it can settle. Never release another plugin's hold.
fn release(
    mut turns: Query<(Entity, &mut Tracker, Has<ToolFreeSummary>), Without<TurnOutcome>>,
    mut commands: Commands,
) {
    for (turn, mut tracker, summary) in &mut turns {
        let Some(next) = tracker.pending.front() else {
            continue;
        };
        let refuse = summary || tracker.repeats_four(&next.function);
        if let Some(next) = tracker.pending.front_mut()
            && let Some(hold) = next.hold.take()
        {
            commands.entity(hold).try_despawn();
            if refuse {
                commands.entity(turn).insert(ToolFreeSummary);
                commands.entity(next.call).insert(Outcome::refused(SUMMARY));
            } else if next.function.name.as_str() == credential_requests::NAME {
                // This capture was requested alongside an identical one.
                // Deferral must not turn a busy refusal into a second prompt.
                commands
                    .entity(next.call)
                    .try_insert_if_new(Outcome::from(credential_requests::busy()));
            }
        }
    }
}

fn review(
    mut calls: Query<&mut Outcome, (Without<Holds>, Without<SupersededBy>)>,
    mut turns: Query<&mut Tracker, Without<TurnOutcome>>,
) {
    for mut tracker in &mut turns {
        // Rig retains settled siblings until it commits the complete batch.
        // A later independent call can finish first, but only a deferred
        // duplicate can reach the warning threshold within that batch.
        while let Some(next) = tracker.pending.front()
            && let Ok(mut outcome) = calls.get_mut(next.call)
            && let Some(next) = tracker.pending.pop_front()
        {
            tracker.record(next.function, &mut outcome);
        }
    }
}
