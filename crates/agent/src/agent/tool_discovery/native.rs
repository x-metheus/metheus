//! Registration supplies both Rig access and searchable metadata. Only the request
//! projection is deferred. A known direct call still goes through normal dispatch.

use rig_harness::prelude::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Shared,
    RootOnly,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Loading {
    Core,
    Deferred,
    Legacy,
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
    pub(in crate::agent) fn shared(name: &'static str, summary: &'static str) -> Self {
        Self {
            name,
            summary,
            aliases: &[],
            scope: Scope::Shared,
            loading: Loading::Deferred,
        }
    }

    pub(in crate::agent) fn root_only(name: &'static str, summary: &'static str) -> Self {
        Self {
            scope: Scope::RootOnly,
            ..Self::shared(name, summary)
        }
    }

    /// Keywords and multi-word aliases share the same lexical matching rules.
    pub(in crate::agent) fn aliases(mut self, aliases: &'static [&'static str]) -> Self {
        self.aliases = aliases;
        self
    }

    pub(in crate::agent) fn core(mut self) -> Self {
        self.loading = Loading::Core;
        self
    }

    /// Keep unmigrated tools available while their request cost is evaluated.
    pub(in crate::agent) fn legacy(mut self) -> Self {
        self.loading = Loading::Legacy;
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
