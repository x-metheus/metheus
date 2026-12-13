//! Keep SQLite reads and explicit connection discovery off the Agent loop,
//! then select against the current turn's eligible native tools on completion.

use bevy_tasks::{AsyncComputeTaskPool, TaskPool};
use metheus_daemon_core::execution_scope::ExecutionScope;
pub(super) use metheus_daemon_core::mcp::search::Directory;
use metheus_daemon_core::mcp::{
    CALL, ToolSummary,
    search::{Application, DefinitionScope, DiscoveryError, Index},
};
use rig_harness::prelude::*;
use serde_json::{Value, json};

use super::{Candidate, Discovery, SEARCH, Search, Source};
use crate::agent::{
    AbortOnDrop,
    bot_computer::{Access, Computer, PAUSED, UNAVAILABLE, is_computer_tool},
    conversation::{BotAgent, UserMessageOrigin, owning_bot},
    execution_permissions::ExecutionScopes,
    mcp::Connections,
};

pub(super) struct Entry<'a> {
    app: &'a Application,
    target: String,
    tool: Option<&'a ToolSummary>,
    alias: Option<&'a str>,
}

impl<'a> Entry<'a> {
    pub(super) fn for_app(app: &'a Application) -> impl Iterator<Item = Self> {
        let application = Self {
            app,
            target: app.connection.to_string(),
            tool: None,
            alias: app.alias.as_deref(),
        };
        std::iter::once(application).chain(app.tools.iter().map(move |tool| {
            Self {
                app,
                target: app.tool_target(&tool.name),
                tool: Some(tool),
                // A mention of an app must not surface its entire private catalog.
                alias: None,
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
            aliases: self.alias.as_slice(),
            mcp: Some(self),
        }
    }

    pub(super) fn is_tool(&self) -> bool {
        self.tool.is_some()
    }

    pub(super) fn in_app(&self, target: &str) -> bool {
        uuid::Uuid::try_parse(target).is_ok_and(|id| id == self.app.id || id == self.app.connection)
    }

    pub(super) fn definition(&self, directory: &Directory) -> Option<(Value, DefinitionScope)> {
        let tool = self.tool?;
        let (schema, scope) = directory.selected_schema(self.app.connection, &tool.name)?;
        Some((
            json!({
                "status":"loaded", "source":"mcp", "target":self.target,
                "app":self.app.id, "connection":self.app.connection, "tool":tool.name,
                "inputSchema":schema,
                "hint":"Use mcp_call with app, connection, tool and arguments matching inputSchema. Pass the account exactly as the user named it."
            }),
            scope,
        ))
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
            result["account"] = json!(&account[..account.floor_char_boundary(120)]);
        }
    }
}

// Resolve the owner only for discovery and index diagnostics. Candidate
// selection still compares the entire tool ID, including its name hash.
fn selector_owner(target: &str) -> Option<uuid::Uuid> {
    let owner = match target.split_once(':') {
        Some((connection, tool)) => {
            uuid::Uuid::try_parse(tool).ok()?;
            connection
        }
        None => target,
    };
    uuid::Uuid::try_parse(owner).ok()
}

pub(super) fn index_status(target: &str, entries: &[Entry<'_>]) -> Option<Value> {
    let owner = selector_owner(target)?;
    let mut apps = entries.iter().filter(|e| {
        e.tool.is_none()
            && (owner == e.app.connection || (!target.contains(':') && owner == e.app.id))
    });
    let app = apps.next()?.app;
    if apps.next().is_some() {
        return Some(json!({"status":"ambiguous", "hint":"Ask the user which account to use."}));
    }
    if matches!(app.index, Index::Current) {
        return None;
    }
    Some(json!({"status":app.index, "hint":"Check the connection or browse by application name."}))
}

pub(super) struct Lookup {
    agent: Entity,
    scope: Option<ExecutionScope>,
    query: Search,
    directory: Result<Option<Directory>, DiscoveryError>,
    computer: Option<Access>,
}

pub(super) fn search(
    called: On<ToolCalled<Search>>,
    (registry, computer): (Option<Res<Connections>>, Option<Res<Computer>>),
    (scopes, sources): (ExecutionScopes, Query<&UserMessageOrigin>),
    owners: Query<(Option<&BotAgent>, Option<&SpawnedBy>)>,
    (runtime, wake): (Res<TokioRuntime>, Res<Wake>),
    mut commands: Commands,
    mut discovery: Discovery,
) {
    let agent = called.agent;
    let registry = registry
        .filter(|_| called.args.source != Some(Source::Builtin))
        .map(|r| r.0.clone());
    let computer =
        computer.and_then(|service| Some((service.0.clone(), owning_bot(agent, &owners)?)));
    if registry.is_none() && computer.is_none() {
        discovery.resolve(called.call, agent, SEARCH, |state, access, history| {
            state.update_computer(None);
            let result = state.search(&called.args, access, history, None);
            ToolResult::success(result.to_string().into()).into()
        });
        return;
    }
    let scope = scopes.for_call(called.call, agent);
    let query = called.args.clone();
    let mode = scope.map(|s| s.mode).unwrap_or_default();
    let target = query.targeted().then(|| {
        let source = owning_bot(agent, &owners).and_then(|bot| {
            scopes.approval_source(called.call, agent, bot, sources.get(called.call).ok())
        });
        (query.target.clone(), query.account.clone(), source)
    });
    if target.is_some() && !discovery.can_discover(called.call, agent) {
        discovery.resolve(called.call, agent, SEARCH, |_, _, _| {
            Outcome::refused("MCP discovery unavailable.")
        });
        return;
    }
    let directory = async move {
        let Some(registry) = registry else {
            return Ok(None);
        };
        if let Some((target, account, source)) = target {
            let id = target
                .as_deref()
                .and_then(selector_owner)
                .ok_or(DiscoveryError::Unavailable)?;
            registry
                .discover_directory(id, account.as_deref(), source, mode)
                .await
                .map(Some)
        } else {
            registry
                .search_directory(mode)
                .await
                .map(Some)
                .map_err(DiscoveryError::from)
        }
    };
    let probe = async move {
        let (computer, bot) = computer?;
        let control = computer.automation_revision(bot)?;
        let (revision, application, browser) = computer.probe_tools(bot).await.ok()?;
        (computer.automation_revision(bot) == Some(control)).then_some(Access {
            bot,
            scope,
            revision,
            control,
            application,
            browser,
        })
    };
    let job = runtime
        .0
        .spawn(async move { tokio::join!(directory, probe) });
    commands.entity(called.call).insert(spawn_lookup(
        AsyncComputeTaskPool::get(),
        &wake,
        job,
        move |result| {
            let (directory, computer) = result.unwrap_or((Err(DiscoveryError::Storage), None));
            Lookup {
                agent,
                scope,
                query,
                directory,
                computer,
            }
        },
    ));
}

// Rig cancels Running on despawn, but its future may be dropped on a later
// compute-pool tick. Abort the Tokio discovery at the call's lifetime boundary
// as well, before a late peer response can populate the shared directory.
#[derive(Component)]
struct PendingLookup {
    _abort: AbortOnDrop,
}

fn spawn_lookup<T: Send + 'static>(
    pool: &TaskPool,
    wake: &Wake,
    job: tokio::task::JoinHandle<T>,
    finish: impl FnOnce(Option<T>) -> Lookup + Send + 'static,
) -> impl Bundle {
    let pending = PendingLookup {
        _abort: AbortOnDrop(job.abort_handle()),
    };
    // Running can also be cancelled while its entity remains alive.
    let abort = AbortOnDrop(job.abort_handle());
    let running = Running::spawn(pool, wake, async move {
        let _abort = abort;
        finish(job.await.ok())
    });
    (pending, running)
}

pub(super) fn searched(
    ready: On<Add<Done<Lookup>>>,
    lookups: Query<(&Done<Lookup>, &ToolRequest), Without<Outcome>>,
    mut commands: Commands,
    scopes: ExecutionScopes,
    computer: Option<Res<Computer>>,
    owners: Query<(Option<&BotAgent>, Option<&SpawnedBy>)>,
    mut discovery: Discovery,
) {
    let Ok((Done(lookup), request)) = lookups.get(ready.entity) else {
        return;
    };
    commands
        .entity(ready.entity)
        .remove::<(Done<Lookup>, PendingLookup)>();
    discovery.resolve(
        ready.entity,
        lookup.agent,
        SEARCH,
        |state, access, history| {
            if lookup.scope != scopes.for_call(ready.entity, lookup.agent) {
                return Outcome::refused("Tool discovery scope changed.");
            }
            let eligible =
                access.allows(CALL) && state.eligible.iter().any(|d| d.native.name == CALL);
            if lookup.query.targeted() && !eligible {
                return Outcome::refused("MCP discovery unavailable.");
            }
            let current = computer.as_ref().and_then(|service| {
                let bot = owning_bot(lookup.agent, &owners)?;
                service.0.automation_revision(bot).map(|control| (bot, control))
            });
            let available = lookup.computer.filter(|a| current == Some((a.bot, a.control)));
            let blocked = lookup.scope.is_some() && available.is_none()
                && !matches!(lookup.query.select(
                    state.builtins(access).filter(|c| is_computer_tool(c.name)), history,
                ), super::Selection::NoMatch);
            state.update_computer(available);
            let mut result = match &lookup.directory {
                Ok(directory) => state.search(&lookup.query, access, history, directory.as_ref().filter(|_| eligible).map(|d| (d, &request.call.id))),
                Err(DiscoveryError::Ambiguous) => json!({"status":"ambiguous", "hint":"Ask the user which account or workspace to use."}),
                Err(DiscoveryError::Unavailable) => json!({"status":"unavailable", "hint":"Check the target ID and reconnect the requested account."}),
                Err(DiscoveryError::Changed) => json!({"status":"changed", "hint":"MCP connections changed. Search again."}),
                Err(DiscoveryError::Storage) => return Outcome::refused("MCP directory unavailable. Retry or specify source builtin."),
            };
            // Keep the discovery contract and any matching non-computer results.
            if blocked && result["status"] == "no_match" {
                let (reason, hint) = if current.is_none() {
                    ("paused", PAUSED)
                } else {
                    ("unavailable", UNAVAILABLE)
                };
                result["reason"] = reason.into();
                result["hint"] = hint.into();
            }
            ToolResult::success(result.to_string().into()).into()
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn despawning_the_call_cancels_discovery_before_the_compute_pool_runs() {
        // Hold the worker that would normally drop the cancelled Rig future.
        let pool = bevy_tasks::TaskPoolBuilder::new().num_threads(0).build();
        let mut world = World::new();
        let (reply, response) = tokio::sync::oneshot::channel::<()>();
        let (publish, published) = tokio::sync::oneshot::channel();
        let job = tokio::spawn(async move {
            if response.await.is_ok() {
                let _ = publish.send(());
            }
        });
        let call = world
            .spawn(spawn_lookup(
                &pool,
                &Wake::default(),
                job,
                |_| unreachable!(),
            ))
            .id();
        tokio::task::yield_now().await;
        world.despawn(call);
        let _ = reply.send(());
        assert!(
            published.await.is_err(),
            "disposed lookup published a late listing"
        );
    }
}
