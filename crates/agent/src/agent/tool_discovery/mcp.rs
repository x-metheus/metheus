//! Local MCP adapter. Keep potentially slow SQLite reads off the Agent loop,
//! then select against the current turn's eligible native tools on completion.

use bevy_tasks::AsyncComputeTaskPool;
use metheus_daemon_core::execution_scope::ExecutionScope;
use metheus_daemon_core::mcp::{
    CALL, ToolSummary,
    search::{Application, Directory},
};
use rig_harness::prelude::*;
use serde_json::{Value, json};

use super::{Candidate, Discovery, SEARCH, Search, Source};
use crate::agent::{AbortOnDrop, execution_permissions::ExecutionScopes, mcp::Connections};

pub(super) struct Entry<'a> {
    app: &'a Application,
    target: String,
    tool: Option<&'a ToolSummary>,
    aliases: Vec<&'a str>,
}

impl<'a> Entry<'a> {
    fn for_app(app: &'a Application) -> impl Iterator<Item = Self> {
        let application = Self {
            app,
            target: app.connection.to_string(),
            tool: None,
            aliases: app.alias.as_deref().into_iter().collect(),
        };
        std::iter::once(application).chain(app.tools.iter().map(move |tool| {
            Self {
                app,
                target: app.tool_target(&tool.name),
                tool: Some(tool),
                aliases: std::iter::once(app.name.as_str())
                    .chain(app.alias.as_deref())
                    .collect(),
            }
        }))
    }

    pub(super) fn candidate(&self) -> Candidate<'_> {
        Candidate {
            source: Source::Mcp,
            target: &self.target,
            name: self.tool.map_or(&self.app.name, |tool| &tool.name),
            summary: self.tool.map_or("MCP application", |tool| {
                tool.description.as_deref().unwrap_or_default()
            }),
            aliases: &self.aliases,
            mcp: Some(self),
        }
    }

    pub(super) fn in_app(&self, target: &str) -> bool {
        uuid::Uuid::try_parse(target).is_ok_and(|id| id == self.app.id || id == self.app.connection)
    }

    pub(super) fn describe(&self, result: &mut Value) {
        let app = self.app;
        result["app"] = json!(app.id);
        result["connection"] = json!(app.connection);
        result["index"] = json!(app.index);
        if self.tool.is_some() {
            result["application"] = json!(app.name);
        }
        if let Some(account) = &app.account {
            result["account"] = json!(account);
        }
    }
}

pub(super) fn index_status(target: &str, entries: &[Entry<'_>]) -> Option<Value> {
    let mut apps = entries
        .iter()
        .filter(|e| e.tool.is_none() && e.in_app(target));
    let app = apps.next()?.app;
    if apps.next().is_some() {
        return Some(json!({"status":"ambiguous", "hint":"Ask the user which account to use."}));
    }
    Some(json!({"status":app.index, "hint":"Check the connection or browse by application name."}))
}

pub(super) struct Lookup {
    agent: Entity,
    scope: Option<ExecutionScope>,
    query: Search,
    directory: Option<Directory>,
}

pub(super) fn search(
    called: On<ToolCalled<Search>>,
    registry: Option<Res<Connections>>,
    scopes: ExecutionScopes,
    (runtime, wake): (Res<TokioRuntime>, Res<Wake>),
    mut commands: Commands,
    mut discovery: Discovery,
) {
    let agent = called.agent;
    let Some(registry) = registry.filter(|_| called.args.source != Some(Source::Builtin)) else {
        discovery.resolve(called.call, agent, SEARCH, |state, access, history| {
            let result = state.search(&called.args, access, history, &[]);
            ToolResult::success(result.to_string().into()).into()
        });
        return;
    };
    let registry = registry.0.clone();
    let scope = scopes.for_call(called.call, agent);
    let query = called.args.clone();
    let mode = scope.map(|s| s.mode).unwrap_or_default();
    let job = runtime
        .0
        .spawn(async move { registry.search_directory(mode).await });
    let abort = AbortOnDrop(job.abort_handle());
    commands.entity(called.call).insert(Running::spawn(
        AsyncComputeTaskPool::get(),
        &wake,
        async move {
            let _abort = abort;
            Lookup {
                agent,
                scope,
                query,
                directory: job.await.ok().and_then(Result::ok),
            }
        },
    ));
}

pub(super) fn searched(
    ready: On<Add<Done<Lookup>>>,
    lookups: Query<&Done<Lookup>, Without<Outcome>>,
    mut commands: Commands,
    scopes: ExecutionScopes,
    mut discovery: Discovery,
) {
    let Ok(Done(lookup)) = lookups.get(ready.entity) else {
        return;
    };
    commands.entity(ready.entity).remove::<Done<Lookup>>();
    discovery.resolve(
        ready.entity,
        lookup.agent,
        SEARCH,
        |state, access, history| {
            let Some(directory) = &lookup.directory else {
                return Outcome::refused(
                    "The local MCP directory is unavailable. Retry or specify source builtin.",
                );
            };
            if lookup.scope != scopes.for_call(ready.entity, lookup.agent) {
                return Outcome::refused("Tool discovery scope changed.");
            }
            let Some(apps) = directory.current() else {
                return Outcome::refused("MCP connections changed. Search again.");
            };
            let entries =
                if access.allows(CALL) && state.eligible.iter().any(|d| d.native.name == CALL) {
                    apps.iter().flat_map(Entry::for_app).collect::<Vec<_>>()
                } else {
                    Vec::new()
                };
            let result = state.search(&lookup.query, access, history, &entries);
            ToolResult::success(result.to_string().into()).into()
        },
    );
}
