//! Keep correction attempts on the originating Turn. Only a failed show_card
//! result advances the budget, never a model request or transport retry.

use rig_core::{message::ToolChoice, tool::ToolErrorKind};
use rig_harness::prelude::*;
use serde_json::json;

use super::{ReplyAccess, SHOW_CARD};
use crate::agent::staged_reply::CARD_TOOLS;

const FALLBACK: &str = "No corrections left. Give the useful result and any necessary question in prose or Markdown. Keep staged items. Do not repeat completed work.";
const PRESENTATION_ONLY: &str =
    "Correct only the failed presentation. Keep staged items. Do not repeat completed work.";

pub(super) fn register(app: &mut App) {
    app.add_systems(
        AgentPass,
        (
            review.in_set(ReviewSystems::Edit),
            restrict_requests.in_set(PrepareSystems::Edit),
            guard.in_set(PrepareSystems::Input),
        ),
    );
}

// A reply can request several independent cards together. Reserve one slot per
// correction before any of them run, so parallel calls cannot spend it twice.
#[derive(Component, Default)]
struct Repairs {
    first: usize,
    second: usize,
}

#[derive(Component, Clone, Copy)]
enum Correction {
    First,
    Second,
}

impl Repairs {
    fn allows(&self, name: &str) -> bool {
        (self.first > 0 || self.second > 0) && CARD_TOOLS.contains(&name)
    }

    fn reserve(&mut self) -> Option<Correction> {
        if self.second > 0 {
            self.second -= 1;
            Some(Correction::Second)
        } else if self.first > 0 {
            self.first -= 1;
            Some(Correction::First)
        } else {
            None
        }
    }
}

type NewRequest = (With<TurnCall>, Added<ModelRequest>);

fn restrict_requests(
    mut requests: Query<(&CallOf, &mut ModelRequest), NewRequest>,
    repairs: Query<&Repairs>,
) {
    for (&CallOf(turn), mut request) in &mut requests {
        if let Ok(repairs) = repairs.get(turn) {
            let request = request.request_mut();
            if repairs.allows(SHOW_CARD) {
                request
                    .tools
                    .retain(|tool| repairs.allows(tool.name.as_str()));
            } else {
                // Rig flattens tool history to ordinary text if no tools are declared.
                // Keep the smallest reference tool and prohibit calls explicitly.
                request
                    .tools
                    .retain(|tool| tool.name.as_str() == super::CARD_COMPONENTS);
                request.tool_choice = Some(ToolChoice::None);
            }
        }
    }
}

// Refreshes and withdrawals have a separate conflict path. A creation correction
// must never gain permission to mutate an already published card.
fn refresh(request: &ToolRequest) -> bool {
    request.call.function.name.as_str() == SHOW_CARD
        && ["card_id", "base_revision", "withdraw_reason"]
            .iter()
            .any(|key| {
                request
                    .call
                    .function
                    .arguments
                    .get(*key)
                    .is_some_and(|value| !value.is_null())
            })
}

// Rig permits calls by name even when omitted from the model's tool list.
fn guard(
    mut calls: Query<(Entity, &CallOf, &InReply, &ToolRequest, &mut Decision), Added<Admitted>>,
    mut repairs: Query<&mut Repairs>,
    mut commands: Commands,
) {
    if repairs.is_empty() {
        return;
    }
    let mut calls = calls.iter_mut().collect::<Vec<_>>();
    calls.sort_unstable_by_key(|(_, _, at, ..)| at.at());
    for (entity, &CallOf(turn), _, request, mut decision) in calls {
        let Ok(mut repairs) = repairs.get_mut(turn) else {
            continue;
        };
        let name = request.call.function.name.as_str();
        if repairs.allows(name) && !refresh(request) {
            if name == SHOW_CARD
                && let Some(slot) = repairs.reserve()
            {
                commands.entity(entity).insert(slot);
            }
            continue;
        }
        let why = if repairs.allows(SHOW_CARD) {
            PRESENTATION_ONLY
        } else {
            FALLBACK
        };
        decision.decide(Decider::plugin(SHOW_CARD), Outcome::refused(why));
    }
}

#[derive(Component)]
struct Reviewed;

type CardResults<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static CallOf,
        &'static ForAgent,
        &'static ToolRequest,
        Option<&'static Correction>,
        &'static mut Outcome,
    ),
    (
        ReadyToSettle,
        With<InReply>,
        Without<SupersededBy>,
        Without<Reviewed>,
    ),
>;

// Include argument failures that Rig detects before opening the typed tool.
fn review(mut calls: CardResults, access: ReplyAccess, mut commands: Commands) {
    for (entity, &CallOf(turn), &ForAgent(agent), request, correction, mut outcome) in &mut calls {
        if request.call.function.name.as_str() != SHOW_CARD
            || !access.allows(agent)
            || refresh(request)
        {
            continue;
        }
        let result = outcome.tool_result();
        if !result.is_error_kind(ToolErrorKind::InvalidArgs) {
            continue;
        }
        commands.entity(entity).insert(Reviewed);
        let correction = correction.copied();
        commands
            .entity(turn)
            .entry::<Repairs>()
            .or_default()
            .and_modify(move |mut repairs| match correction {
                None => repairs.first += 1,
                Some(Correction::First) => repairs.second += 1,
                Some(Correction::Second) => {}
            });
        let mut feedback = result
            .output()
            .as_json()
            .cloned()
            .unwrap_or_else(|| json!({"error":result.output().render()}));
        feedback["next"] = match correction {
            None => json!(format!("2 corrections left. {PRESENTATION_ONLY}")),
            Some(Correction::First) => json!(format!("1 correction left. {PRESENTATION_ONLY}")),
            Some(Correction::Second) => json!(FALLBACK),
        };
        *outcome = Outcome::from(result.with_output(feedback.into()));
    }
}
