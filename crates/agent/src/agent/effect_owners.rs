//! Attribute completed effects to the Turn or Run that admitted the work.

use bevy_ecs::system::SystemParam;
use rig_basics::subagents::SpawnedAgent;
use rig_harness::prelude::*;
use uuid::Uuid;

use super::conversation::ReplyTurn;
use metheus_daemon_core::execution_scope::ExecutionScope;
use metheus_daemon_core::store::recovery::ReceiptOwner;

#[derive(Clone, Copy, Component)]
pub(super) struct InheritedTurn(pub(super) Uuid);

#[derive(SystemParam)]
pub(crate) struct EffectOwners<'w, 's> {
    calls: Query<'w, 's, &'static CallOf>,
    turns: Query<'w, 's, &'static ReplyTurn, Without<Settled>>,
    inherited: Query<'w, 's, &'static InheritedTurn>,
}

impl EffectOwners<'_, '_> {
    fn interactive_turn(&self, call: Entity, agent: Entity) -> Option<Uuid> {
        self.calls
            .get(call)
            .ok()
            .and_then(|call| self.turns.get(call.0).ok())
            .map(|turn| turn.id)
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
        self.interactive_turn(call, agent).map(ReceiptOwner::Turn)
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
        // Keep the durable Turn ID while its user work waits for the Subagent's report.
        commands.entity(child).insert(InheritedTurn(turn));
    }
}
