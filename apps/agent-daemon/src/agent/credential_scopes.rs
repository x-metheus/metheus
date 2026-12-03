//! Derive a credential capability from live Rig work and explicit inline delegation.

use std::sync::OnceLock;

use bevy_ecs::system::SystemParam;
use rig_basics::subagents::{SpawnSubagent, SpawnedAgent};
use rig_harness::prelude::*;
use serde_json::Value;

use super::scheduled_tasks::ScheduledRun;
use crate::ephemeral_credentials::CredentialScope;

pub(super) const INLINE: &str = "inline";

/// The single owner of a Turn or Run's memory-only credentials.
#[derive(Component, Default)]
pub(super) struct CredentialScopeOwner(OnceLock<Option<CredentialScope>>);

impl CredentialScopeOwner {
    pub(super) fn close(&self) {
        if let Some(scope) = self.0.get_or_init(|| None) {
            scope.close();
        }
    }
}

impl Drop for CredentialScopeOwner {
    fn drop(&mut self) {
        self.close();
    }
}

// First placed on an opted-in Subagent, then moved to its initial Turn.
#[derive(Clone, Copy, Component)]
struct InlineScope(Entity);

#[derive(SystemParam)]
pub(crate) struct CredentialScopes<'w, 's> {
    calls: Query<'w, 's, &'static CallOf>,
    turns: Query<'w, 's, (&'static TurnOf, Option<&'static InlineScope>)>,
    runs: Query<'w, 's, (), With<ScheduledRun>>,
    owners: Query<'w, 's, &'static CredentialScopeOwner>,
}

impl CredentialScopes<'_, '_> {
    fn owner_entity(&self, call: Entity, agent: Entity) -> Option<Entity> {
        // Confirmed tool retries have no CallOf, even when dispatched on a live Agent.
        let &CallOf(turn) = self.calls.get(call).ok()?;
        let (&TurnOf(caller), inline) = self.turns.get(turn).ok()?;
        if caller != agent {
            return None;
        }
        Some(if let Some(inline) = inline {
            inline.0
        } else if self.runs.contains(agent) {
            agent
        } else {
            turn
        })
    }

    fn owner(&self, call: Entity, agent: Entity) -> Option<&CredentialScopeOwner> {
        self.owners.get(self.owner_entity(call, agent)?).ok()
    }

    /// Take the live capability for use by a tool. Resolution still checks settlement and TTL.
    pub(crate) fn for_call(&self, call: Entity, agent: Entity) -> Option<CredentialScope> {
        self.owner(call, agent)?.0.get()?.clone()
    }

    pub(super) fn for_capture(&self, call: Entity, agent: Entity) -> Option<CredentialScope> {
        self.owners
            .get(call)
            .ok()
            .or_else(|| self.owner(call, agent))?
            .0
            .get_or_init(|| Some(CredentialScope::new()))
            .clone()
    }
}

pub(super) fn install(app: &mut App) {
    app.add_observer(on_turn)
        .add_observer(on_spawned)
        .add_observer(on_settled);
}

fn on_turn(
    added: On<Add<TurnOf>>,
    turns: Query<&TurnOf>,
    inline: Query<&InlineScope>,
    mut commands: Commands,
) {
    let Ok(&TurnOf(agent)) = turns.get(added.entity) else {
        return;
    };
    if let Ok(&inline) = inline.get(agent) {
        commands.entity(agent).remove::<InlineScope>();
        commands.entity(added.entity).insert(inline);
    } else {
        commands
            .entity(added.entity)
            .insert(CredentialScopeOwner::default());
    }
}

fn on_spawned(
    added: On<Add<SpawnedAgent>>,
    spawns: Query<(&SpawnedAgent, &SpawnSubagent, &ChildOf, &ForAgent)>,
    scopes: CredentialScopes,
    mut commands: Commands,
) {
    let Ok((&SpawnedAgent(child), request, parent, &ForAgent(agent))) = spawns.get(added.entity)
    else {
        return;
    };
    if request.extra.get(INLINE).and_then(Value::as_bool) == Some(true)
        && let Some(owner) = scopes.owner_entity(parent.parent(), agent)
    {
        commands.entity(child).insert(InlineScope(owner));
    }
}

fn on_settled(added: On<Add<Settled>>, owners: Query<&CredentialScopeOwner, With<Turn>>) {
    if let Ok(owner) = owners.get(added.entity) {
        owner.close();
    }
}
