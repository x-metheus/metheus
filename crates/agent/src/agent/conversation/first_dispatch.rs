//! Bind the final prepared history to the model effect that actually starts.

use bevy_ecs::system::SystemParam;
use rig_core::effect::EffectId;
use rig_ecs::stage::GateSystems;
use rig_harness::prelude::*;
use uuid::Uuid;

use super::{
    BotAgent, ExecutionScopes, ReplyTurn, TurnDelivery, TurnFailure, TurnSaveFailed, Writer,
};

pub(super) fn install(app: &mut App) {
    app.add_systems(
        AgentPass,
        freeze.after(GateSystems::Fallback).before(Stage::Start),
    )
    .add_observer(acknowledge);
}

pub(crate) type LiveTurn = (Without<Settled>, Without<TurnOutcome>);
type ReadyModel = (ReadyToStart, With<TurnCall>);
type StartedModel = (
    With<TurnCall>,
    With<ModelRequest>,
    With<Started>,
    Without<Outcome>,
    Without<Settled>,
    Without<SupersededBy>,
);

#[derive(SystemParam)]
pub(crate) struct ActiveRootModels<'w, 's> {
    calls: Query<'w, 's, (&'static CallOf, &'static ForAgent, &'static Effect), StartedModel>,
    turns: Query<'w, 's, (&'static TurnOf, &'static ReplyTurn), LiveTurn>,
    roots: Query<'w, 's, (&'static BotAgent, &'static ActiveTurn)>,
    scopes: ExecutionScopes<'w, 's>,
}

#[derive(PartialEq, Eq)]
pub(crate) struct ActiveRootModel {
    pub(crate) bot: Uuid,
    pub(crate) agent: Entity,
    pub(crate) turn: Entity,
    pub(crate) turn_id: Uuid,
    pub(crate) effect_id: EffectId,
}

impl ActiveRootModels<'_, '_> {
    /// Shared by activity, dispatch, and replacement. Replacement additionally
    /// needs its own pure-thinking guards on this live turn and call.
    pub(crate) fn get(&self, call: Entity) -> Option<ActiveRootModel> {
        let (&CallOf(turn), &ForAgent(agent), effect) = self.calls.get(call).ok()?;
        let (&TurnOf(owner), reply) = self.turns.get(turn).ok()?;
        let (&BotAgent(bot), active) = self.roots.get(agent).ok()?;
        let model = ActiveRootModel {
            bot,
            agent,
            turn,
            turn_id: reply.id,
            effect_id: effect.id(),
        };
        (owner == model.agent
            && active.turn() == model.turn
            && reply.model_effect() == Some(model.effect_id)
            && self.scopes.for_call(call, model.agent).is_none())
        .then_some(model)
    }
}

#[derive(Component)]
struct DispatchInputs {
    turn_id: Uuid,
    effect_id: EffectId,
    message_ids: Vec<i64>,
}

fn freeze(
    calls: Query<(Entity, &CallOf, &Effect, &ModelRequest), ReadyModel>,
    turns: Query<(&ReplyTurn, &TurnDelivery)>,
    mut commands: Commands,
) {
    for (call, &CallOf(turn), effect, request) in &calls {
        let Ok((reply, delivery)) = turns.get(turn) else {
            continue;
        };
        // Memory can prepare again while a call is held. Rig takes history
        // during Start, before emitting Started, so project it afresh here.
        let step = request
            .history
            .as_ref()
            .and_then(|history| delivery.freeze(effect.id(), history));
        let message_ids = step
            .iter()
            .flat_map(|step| step.authored.messages.iter())
            .map(|message| message.source.message_id)
            .collect();
        commands.entity(call).insert(DispatchInputs {
            turn_id: reply.id,
            effect_id: effect.id(),
            message_ids,
        });
    }
}

fn acknowledge(
    started: On<Add<Started>>,
    mut inputs: Query<&mut DispatchInputs>,
    models: ActiveRootModels,
    writer: Res<Writer>,
    mut commands: Commands,
) {
    let Ok(mut inputs) = inputs.get_mut(started.entity) else {
        return;
    };
    let Some(model) = models.get(started.entity) else {
        return;
    };
    if model.turn_id != inputs.turn_id
        || model.effect_id != inputs.effect_id
        || inputs.message_ids.is_empty()
    {
        return;
    }
    if writer
        .0
        .acknowledge_dispatch(
            model.bot,
            model.turn_id,
            std::mem::take(&mut inputs.message_ids),
        )
        .is_err()
    {
        commands.entity(model.turn).insert((
            TurnSaveFailed(TurnFailure::DispatchUnsaved),
            TurnOutcome::Failed("The Agent Daemon could not store first model dispatch".into()),
        ));
    }
}
