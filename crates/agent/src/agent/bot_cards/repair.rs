//! Keep correction attempts on the originating Turn. Only a failed show_card
//! result advances the budget, never a model request or transport retry.

use std::collections::BTreeMap;

use rig_core::{message::ToolChoice, tool::ToolErrorKind};
use rig_harness::prelude::*;
use serde_json::json;

use super::{ReplyAccess, SHOW_CARD};
use crate::agent::conversation::Repairing;
use crate::agent::staged_reply::CARD_TOOLS;
use crate::agent::tool_discovery::{Eligibility, SEARCH};

const FALLBACK: &str = "No corrections left. Give the useful result and any necessary question in prose or Markdown. Keep staged items. Do not repeat completed work.";
const PRESENTATION_ONLY: &str =
    "Correct only the failed presentation. Keep staged items. Do not repeat completed work.";

pub(super) fn register(app: &mut App) {
    app.add_systems(
        AgentPass,
        (
            review.in_set(ReviewSystems::Edit),
            restrict_requests.in_set(Eligibility),
            guard.in_set(PrepareSystems::Input),
        ),
    );
}

// A reply can request several independent cards together. Reserve one slot per
// correction before any of them run, so parallel calls cannot spend it twice.
#[derive(Component, Default)]
#[require(Repairing)]
struct Repairs {
    pending: BTreeMap<String, Correction>,
    presentations: usize,
}

#[derive(Component, Clone)]
struct Correction {
    id: String,
    index: u32,
    target: Target,
    remaining: u8,
}

impl Repairs {
    fn allows(&self, name: &str) -> bool {
        !self.pending.is_empty() && (name == SEARCH || CARD_TOOLS.contains(&name))
    }

    fn reserve(&mut self, request: &mut ToolRequest, full_batch: bool) -> Option<Correction> {
        let target = Target::of(request);
        let args = &mut request.call.function.arguments;
        let id = match args.remove("repair_id") {
            Some(id) => id.as_str()?.to_owned(),
            // An ordinary single correction or a complete ordered batch needs no
            // extra argument. Partial batches must identify the original failure.
            None if self.presentations == 1 || full_batch => self
                .pending
                .values()
                .filter(|slot| slot.target == target)
                .min_by_key(|slot| slot.index)?
                .id
                .clone(),
            None => return None,
        };
        if self.pending.get(&id)?.target != target {
            return None;
        }
        let mut slot = self.pending.remove(&id)?;
        slot.remaining -= 1;
        Some(slot)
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
                if let Some(tool) = request
                    .tools
                    .iter_mut()
                    .find(|tool| tool.name.as_str() == SHOW_CARD)
                {
                    std::sync::Arc::make_mut(tool).parameters["properties"]["repair_id"] =
                        json!({"type":"string", "enum":repairs.pending.keys().collect::<Vec<_>>()});
                }
            } else {
                // Rig flattens tool history without a definition. Keep a Core Tool
                // even if no deferred schema was loaded, but prohibit every call.
                request.tools.retain(|tool| tool.name.as_str() == SEARCH);
                request.tool_choice = Some(ToolChoice::None);
            }
        }
    }
}

// A correction cannot switch operations or mutate a different published card.
#[derive(Clone, PartialEq)]
enum Target {
    Create,
    Update(Option<uuid::Uuid>),
    Withdraw(Option<uuid::Uuid>),
}

impl Target {
    fn of(request: &ToolRequest) -> Self {
        let args = &request.call.function.arguments;
        let has = |key: &str| args.get(key).is_some_and(|value| !value.is_null());
        let id = args
            .get("card_id")
            .and_then(|value| value.as_str()?.parse().ok());
        if has("withdraw_reason") {
            Self::Withdraw(id)
        } else if has("card_id") || has("base_revision") {
            Self::Update(id)
        } else {
            Self::Create
        }
    }
}

// Rig permits calls by name even when omitted from the model's tool list.
fn guard(
    mut calls: Query<(Entity, &CallOf, &InReply, &mut ToolRequest, &mut Decision), Added<Admitted>>,
    mut repairs: Query<&mut Repairs>,
    mut commands: Commands,
) {
    if repairs.is_empty() {
        return;
    }
    let mut calls = calls.iter_mut().collect::<Vec<_>>();
    calls.sort_unstable_by_key(|(_, _, at, ..)| at.at());
    let mut batches = BTreeMap::new();
    for (_, turn, _, request, _) in &calls {
        if request.call.function.name.as_str() == SHOW_CARD {
            let batch = batches.entry(turn.0).or_insert((0, true));
            batch.0 += 1;
            batch.1 &= !request.call.function.arguments.contains_key("repair_id")
                && repairs
                    .get(turn.0)
                    .is_ok_and(|state| state.pending.len() == state.presentations);
        }
    }
    for (entity, &CallOf(turn), _, mut request, mut decision) in calls {
        let Ok(mut repairs) = repairs.get_mut(turn) else {
            continue;
        };
        let name = request.call.function.name.as_str();
        if repairs.allows(name) {
            match name {
                SEARCH => {
                    // Eligibility narrowed the built-ins to presentation tools. Do
                    // not consult MCP directories or connections during repair.
                    let args = &mut request.call.function.arguments;
                    if args
                        .get("source")
                        .is_none_or(|s| s.is_null() || s == "builtin")
                    {
                        args.insert("source".into(), json!("builtin"));
                        continue;
                    }
                }
                SHOW_CARD => {
                    let full_batch = batches.get(&turn) == Some(&(repairs.presentations, true));
                    if let Some(slot) = repairs.reserve(&mut request, full_batch) {
                        commands.entity(entity).insert(slot);
                        continue;
                    }
                }
                _ => continue,
            }
        }
        let why = if repairs.allows(SHOW_CARD) {
            "Use the repair_id of an outstanding failed presentation once. Do not repeat work."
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
        &'static InReply,
        &'static ToolRequest,
        Option<&'static Correction>,
        &'static mut Outcome,
    ),
    (ReadyToSettle, Without<SupersededBy>, Without<Reviewed>),
>;

// Include argument failures that Rig detects before opening the typed tool.
fn review(mut calls: CardResults, access: ReplyAccess, mut commands: Commands) {
    for (entity, &CallOf(turn), &ForAgent(agent), at, request, correction, mut outcome) in
        &mut calls
    {
        // Withdrawal is a lifecycle operation with no new presentation. A failed
        // withdrawal must still be able to reread the exact committed revision.
        if request.call.function.name.as_str() != SHOW_CARD
            || !access.allows(agent)
            || matches!(Target::of(request), Target::Withdraw(_))
        {
            continue;
        }
        let result = outcome.tool_result();
        if !result.is_error_kind(ToolErrorKind::InvalidArgs) {
            continue;
        }
        commands.entity(entity).insert(Reviewed);
        let initial = correction.is_none();
        let slot = correction.cloned().unwrap_or_else(|| Correction {
            id: at.at().wire(),
            index: at.at().index,
            target: Target::of(request),
            remaining: 2,
        });
        let remaining = slot.remaining;
        let mut feedback = result
            .output()
            .as_json()
            .cloned()
            .unwrap_or_else(|| json!({"error":result.output().render()}));
        if remaining > 0 {
            feedback["repair_id"] = json!(slot.id);
            let count = if remaining == 2 {
                "2 corrections"
            } else {
                "1 correction"
            };
            feedback["next"] = json!(format!(
                "{count} left. Pass this repair_id. {PRESENTATION_ONLY}"
            ));
            commands
                .entity(turn)
                .entry::<Repairs>()
                .or_default()
                .and_modify(move |mut repairs| {
                    repairs.presentations += usize::from(initial);
                    repairs.pending.insert(slot.id.clone(), slot);
                });
        } else {
            feedback["next"] = json!(FALLBACK);
        }
        *outcome = Outcome::from(result.with_output(feedback.into()));
    }
}
