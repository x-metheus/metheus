//! Attribute completed effects to the Turn or Run that admitted the work.

use bevy_ecs::system::SystemParam;
use rig_basics::subagents::SpawnedAgent;
use rig_harness::prelude::*;

use super::conversation::ReplyTurn;
use super::execution_permissions::ExecutionScope;
use crate::store::recovery::ReceiptOwner;

#[derive(Clone, Copy, Component)]
struct InheritedTurn(Entity);

#[derive(SystemParam)]
pub(crate) struct EffectOwners<'w, 's> {
    calls: Query<'w, 's, &'static CallOf>,
    turns: Query<'w, 's, &'static ReplyTurn, Without<Settled>>,
    inherited: Query<'w, 's, &'static InheritedTurn>,
}

impl EffectOwners<'_, '_> {
    fn interactive_turn(&self, call: Entity, agent: Entity) -> Option<Entity> {
        self.calls.get(call).ok().map(|call| call.0)
            .filter(|&turn| self.turns.contains(turn))
            .or_else(|| self.inherited.get(agent).ok().map(|owner| owner.0))
    }

    pub(crate) fn for_call(
        &self,
        call: Entity,
        agent: Entity,
        execution: Option<ExecutionScope>,
    ) -> Option<ReceiptOwner> {
        if let Some(scope) = execution {
            return Some(ReceiptOwner::ScheduledRun(scope.run));
        }
        let turn = self.interactive_turn(call, agent)?;
        Some(ReceiptOwner::Turn(self.turns.get(turn).ok()?.id))
    }
}

pub(super) fn install(app: &mut App) {
    app.add_observer(on_spawned);
}

fn on_spawned(
    added: On<Add<SpawnedAgent>>,
    spawns: Query<(&SpawnedAgent, &ChildOf, &ForAgent)>,
    owners: EffectOwners,
    mut commands: Commands,
) {
    if let Ok((&SpawnedAgent(child), parent, &ForAgent(agent))) = spawns.get(added.entity)
        && let Some(turn) = owners.interactive_turn(parent.parent(), agent)
    {
        // A detached Subagent must not attach its effects to the next unrelated Turn.
        commands.entity(child).insert(InheritedTurn(turn));
    }
}
