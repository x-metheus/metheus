//! Registration supplies both Rig access and searchable metadata. Only the request
//! projection is deferred. A known direct call still goes through normal dispatch.

use rig_harness::prelude::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Shared,
    RootOnly,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::agent) enum Loading {
    Core,
    Deferred,
}

#[derive(Clone, Copy)]
pub(in crate::agent) struct Native {
    pub(super) name: &'static str,
    pub(super) summary: &'static str,
    pub(super) aliases: &'static [&'static str],
    scope: Scope,
    loading: Loading,
}

impl Native {
    pub(in crate::agent) fn shared(
        loading: Loading,
        name: &'static str,
        summary: &'static str,
    ) -> Self {
        Self {
            name,
            summary,
            aliases: &[],
            scope: Scope::Shared,
            loading,
        }
    }

    pub(in crate::agent) fn root_only(
        loading: Loading,
        name: &'static str,
        summary: &'static str,
    ) -> Self {
        Self {
            scope: Scope::RootOnly,
            ..Self::shared(loading, name, summary)
        }
    }

    /// Keywords and multi-word aliases share the same lexical matching rules.
    pub(in crate::agent) fn aliases(mut self, aliases: &'static [&'static str]) -> Self {
        self.aliases = aliases;
        self
    }

    pub(in crate::agent) fn register(self, app: &mut App) {
        app.world_mut()
            .resource_mut::<ConversationTools>()
            .0
            .push(self);
    }

    pub(super) fn deferred(self) -> bool {
        self.loading == Loading::Deferred
    }
}

#[derive(Default, Resource)]
pub(in crate::agent) struct ConversationTools(Vec<Native>);

impl ConversationTools {
    /// Check the complete Rig registry before Agent access or configuration filters
    /// can hide a missing policy. There are no grandfathered registrations.
    pub(in crate::agent) fn validate(world: &mut World) -> anyhow::Result<()> {
        let mut definitions: Vec<_> = world
            .query::<&ToolDef>()
            .iter(world)
            .map(|tool| tool.0.name.as_str())
            .collect();
        let mut classified: Vec<_> = world.resource::<Self>().all().collect();
        definitions.sort_unstable();
        classified.sort_unstable();
        anyhow::ensure!(
            definitions == classified,
            "each Rig tool needs exactly one loading policy, registered {definitions:?}, classified {classified:?}"
        );
        Ok(())
    }

    pub(in crate::agent) fn all(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.0.iter().map(|entry| entry.name)
    }

    pub(in crate::agent) fn shared(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.0
            .iter()
            .filter(|entry| entry.scope == Scope::Shared)
            .map(|entry| entry.name)
    }

    pub(super) fn find(&self, name: &str) -> Option<Native> {
        self.0.iter().find(|entry| entry.name == name).copied()
    }
}
