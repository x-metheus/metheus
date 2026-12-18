//! Debounce only replacement. The Inbox still accepts Steer immediately.
use std::time::Duration;

use bevy_ecs::relationship::RelationshipTarget;
use bevy_ecs::system::{SystemParam, SystemState};
use rig_core::effect::Answered;
use rig_ecs::stage::AgentWork;
use rig_harness::prelude::*;
use rig_harness::successor::resend;
use tokio::time::Instant;

use super::first_dispatch::{ActiveRootModel, ActiveRootModels};
use super::scheduler::TurnKind;
use super::{ContextRefusal, ReplyTurn, ShutdownState, StagedReply, UserMessageOrigin};

const QUIET: Duration = Duration::from_secs(1);
const MAX_BURST: Duration = Duration::from_secs(3);
const RESEND_LIMIT: u8 = 2;

#[derive(Component, Default)]
struct Resends(u8);

/// Required by the private Bot Card repair budget for its Turn's lifetime.
#[derive(Component, Default)]
pub(in crate::agent) struct Repairing;

pub(super) fn install(app: &mut App) {
    app.add_observer(accepted).add_systems(
        AgentPass,
        (
            reset.after(Stage::Commit).before(Stage::Admit),
            drive.after(Stage::Start),
        ),
    );
}

type SettledModel = (With<TurnCall>, Added<Settled>, Without<SupersededBy>);

// Only a committed assistant response starts a fresh budget. A retry or
// resend changes the model effect without committing an assistant step.
fn reset(
    calls: Query<(&CallOf, &Effect, &Outcome), SettledModel>,
    mut turns: Query<(&ReplyTurn, &mut Resends, Option<&TurnOutcome>)>,
) {
    for (&CallOf(turn), effect, outcome) in &calls {
        if let Ok(Answered::Completion(response)) = &outcome.0
            && !response.choice.is_empty()
            && let Ok((reply, mut count, None | Some(TurnOutcome::Answered(_)))) =
                turns.get_mut(turn)
            && reply.model_effect() == Some(effect.id())
        {
            count.0 = 0;
        }
    }
}

#[derive(Component)]
struct AcceptedAt(Instant);

fn accepted(
    start: On<Add<Started>>,
    inputs: Query<EntityRef, With<Incoming>>,
    mut commands: Commands,
) {
    if let Ok(input) = inputs.get(start.entity)
        && input.contains::<UserMessageOrigin>()
        && TurnKind::of(input) == TurnKind::InteractiveChat
    {
        commands
            .entity(start.entity)
            .try_insert(AcceptedAt(Instant::now()));
    }
}

#[derive(Component, PartialEq, Eq)]
struct Burst {
    model: ActiveRootModel,
    triggers: Vec<i64>,
    due: Instant,
}

type PendingChat = (
    With<Started>,
    Without<Outcome>,
    Without<Settled>,
    Without<DeliveredIn>,
    Without<SupersededBy>,
);

#[derive(SystemParam)]
struct Candidates<'w, 's> {
    models: ActiveRootModels<'w, 's>,
    work: Query<'w, 's, &'static AgentWork>,
    chats: Query<
        'w,
        's,
        (
            &'static UserMessageOrigin,
            &'static AcceptedAt,
            &'static Incoming,
            &'static Decision,
        ),
        PendingChat,
    >,
    turns: Query<'w, 's, EntityRef<'static>, (Without<ContextRefusal>, Without<Repairing>)>,
    holds: Query<'w, 's, (), With<Holds>>,
    staged: Query<'w, 's, &'static StagedReply>,
    shutdown: Option<Res<'w, ShutdownState>>,
}

impl Candidates<'_, '_> {
    fn burst(&self, call: Entity) -> Option<Burst> {
        if self
            .shutdown
            .as_ref()
            .is_some_and(|state| state.0.requested())
        {
            return None;
        }
        if self.chats.is_empty() {
            return None;
        }
        let model = self.models.get(call)?;
        let turn = self.turns.get(model.turn).ok()?;
        let step = turn.get::<Turn>()?;
        if self.holds.contains(call)
            || step.reply.is_some()
            || TurnKind::of(turn) != TurnKind::InteractiveChat
            || self
                .staged
                .get(model.agent)
                .is_ok_and(|reply| !reply.is_empty())
            || turn
                .get::<Resends>()
                .is_some_and(|count| count.0 >= RESEND_LIMIT)
        {
            return None;
        }
        let mut triggers = Vec::new();
        let mut first = None;
        let mut last = None;
        for id in self.work.get(model.agent).ok()?.iter() {
            if let Ok((origin, accepted, input, decision)) = self.chats.get(id)
                && input.mode == DeliveryMode::Steer
                && !decision.is_decided()
                && origin.0.bot == model.bot
            {
                triggers.push(origin.0.message_id);
                first = Some(accepted.0.min(first.unwrap_or(accepted.0)));
                last = Some(accepted.0.max(last.unwrap_or(accepted.0)));
            }
        }
        Some(Burst {
            model,
            triggers,
            due: (first? + MAX_BURST).min(last? + QUIET),
        })
    }
}

// WholeCompletions supplies verified usage only with an Outcome, excluded
// above. Keep the receipt schema consumed by usage.py without manufacturing
// token counts or logging user-configured model aliases.
fn record_cancellation(world: &World, call: Entity, model: &ActiveRootModel) {
    let provider = world
        .get::<ModelRequest>(call)
        .and_then(|request| request.connection.as_ref())
        .or_else(|| world.get::<Connection>(model.agent))
        .and_then(|connection| connection.spec.provider.format())
        .map(|format| format.as_str());
    let attempt = format!("{}-{}", model.turn_id, model.effect_id.as_u64());
    let receipt = serde_json::json!({"request_id": attempt, "provider": provider, "usage": null});
    tracing::info!(event = "model_attempt_cancelled", attempt_id = %attempt, billing = "unknown", receipt = %receipt);
}

type Watched = Or<((With<Started>, With<TurnCall>), With<Burst>)>;

// Run after Inbox acceptance and model Start, including a Start delayed by Memory.
// The exclusive system applies resend directly after checking live state. No
// deferred command can race the check or carry a deadline to a successor.
fn drive(
    world: &mut World,
    state: &mut SystemState<Candidates>,
    calls: &mut QueryState<Entity, Watched>,
) {
    let calls: Vec<_> = calls.iter(world).collect();
    for call in calls {
        let burst = state
            .get(world)
            .expect("read-only replacement queries")
            .burst(call);
        let previous = world.get::<Burst>(call);
        let Some(burst) = burst else {
            if previous.is_some() {
                world.entity_mut(call).remove::<(Burst, WakeAt, Due)>();
            }
            continue;
        };
        let now = Instant::now();
        // WakeAt only wakes the headless loop. Rebuild the window from live
        // undelivered inputs, even on an early wake or an overdue first Start.
        if now >= burst.due {
            resend(call).apply(world);
            record_cancellation(world, call, &burst.model);
            world.entity_mut(call).remove::<(Burst, WakeAt, Due)>();
            let mut turn = world.entity_mut(burst.model.turn);
            turn.entry::<Resends>().or_default().into_mut().0 += 1;
        } else if previous != Some(&burst) || world.get::<Due>(call).is_some() {
            world
                .entity_mut(call)
                .insert((WakeAt::after(burst.due - now), burst));
        }
    }
}
