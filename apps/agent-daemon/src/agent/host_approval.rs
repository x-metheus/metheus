//! Enforce Bot approval immediately before a Daemon-host tool starts.

use std::path::PathBuf;
use std::sync::Arc;

use rig_core::effect::{EffectId, EffectKind};
use rig_core::serve::{BeforeServe, Intercept};
use rig_core::tool::ToolExecutionError;
use rig_harness::prelude::*;
use serde_json::Value;
use tokio::runtime::Handle;
use tokio::task::AbortHandle;
use uuid::Uuid;

use super::conversation::{BotAgent, UserMessageSource};
use super::recovery::Journal;
use super::tool_progress::owning_bot;
use crate::approvals::{self, Policy, Proposal};
use crate::desktop_tools::Target;
use crate::host_tools::{NAMES, WorkspaceRoot};
use crate::store::Store;

#[derive(Resource)]
struct Host(Uuid);

#[derive(Component)]
pub(super) struct RetryBot(pub(super) Uuid);

pub(crate) fn install(app: &mut App, instance: Uuid) {
    app.insert_resource(Host(instance))
        .add_systems(AgentPass, guard.in_set(PrepareSystems::Edit));
}

type Calls<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static ToolRequest,
        &'static ForAgent,
        Option<&'static CallPlace>,
        Option<&'static CallHandler>,
        Option<&'static UserMessageSource>,
        Option<&'static RetryBot>,
    ),
    (ToolCalls, Added<Admitted>, Without<Target>),
>;

fn guard(
    calls: Calls,
    agents: Query<(Option<&BotAgent>, Option<&SpawnedBy>)>,
    host: Res<Host>,
    workspace: Option<Res<WorkspaceRoot>>,
    journal: Res<Journal>,
    runtime: Res<TokioRuntime>,
    mut commands: Commands,
) {
    let Some(workspace) = workspace else {
        return;
    };
    for (entity, request, &ForAgent(agent), place, handler, source, retry) in &calls {
        if !NAMES.contains(&request.call.function.name.as_str()) {
            continue;
        }
        let bot = owning_bot(agent, &agents).or_else(|| retry.map(|retry| retry.0));
        let (Some(bot), Some(place), Some(handler)) = (bot, place, handler) else {
            commands.entity(entity).insert(Outcome::refused(
                "Daemon-host tools require a Bot Conversation.",
            ));
            continue;
        };
        if !place.confine || place.base != workspace.0 {
            commands.entity(entity).insert(Outcome::refused(
                "This call is outside the configured Agent Workspace.",
            ));
            continue;
        }
        let mut handler = handler.clone();
        handler.0.0 = handler.0.0.layered(HostCall {
            store: journal.store.clone(),
            runtime: runtime.0.clone(),
            host: host.0,
            bot,
            source: source.copied(),
            place: place.clone(),
        });
        commands.entity(entity).insert(handler);
    }
}

struct HostCall {
    store: Store,
    runtime: Handle,
    host: Uuid,
    bot: Uuid,
    source: Option<UserMessageSource>,
    place: CallPlace,
}

struct AbortOnDrop(AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn resolve(place: &CallPlace, path: &str) -> Result<PathBuf, ToolExecutionError> {
    if !place.base.is_dir() || place.workspace.canonical(&place.base) != place.base {
        return Err(ToolExecutionError::refused(
            "The configured Agent Workspace is unavailable or has moved.",
        ));
    }
    let resolved = place.workspace.place(Some(&place.base), true, path)?;
    Ok(place.workspace.canonical(&resolved))
}

impl Intercept for HostCall {
    fn name(&self) -> String {
        "bot_approval".into()
    }

    async fn before(&self, _: EffectId, kind: &EffectKind) -> BeforeServe {
        let EffectKind::ToolCall { name, args } = kind else {
            return BeforeServe::deny("Expected a Daemon-host tool call.");
        };
        let Ok(mut arguments) = serde_json::from_str::<Value>(args) else {
            return BeforeServe::deny("Invalid Daemon-host tool arguments.");
        };
        let shell = name == "shell";
        let path = if shell {
            arguments["cwd"].as_str().unwrap_or(".")
        } else if let Some(path) = arguments["path"].as_str() {
            path
        } else {
            return BeforeServe::deny("The operation needs a path in the Agent Workspace.");
        };
        let path = path.to_owned();
        let canonical = match resolve(&self.place, &path) {
            Ok(path) => path,
            Err(error) => return BeforeServe::deny(error.to_string()),
        };
        let operation = if shell {
            let Some(command) = arguments["command"].as_str() else {
                return BeforeServe::deny("The shell operation needs a command.");
            };
            format!("{canonical:?}\n{command}")
        } else {
            // Compare the call's scope and kind without sending file contents to the reviewer.
            if let Some(arguments) = arguments.as_object_mut() {
                arguments.remove("content");
                if let Some(edits) = arguments.remove("edits") {
                    arguments.insert(
                        "replacement_count".to_owned(),
                        Value::from(edits.as_array().map_or(0, Vec::len)),
                    );
                }
            }
            format!("{canonical:?}")
        };
        let proposal = Proposal {
            bot: self.bot,
            source: self.source,
            target: format!("Agent Daemon host ({})", self.host),
            tool: name.to_string(),
            operation,
            arguments,
        };
        let policy = Policy {
            honor_run_all: true,
            verified_read: name == "read",
        };
        let store = self.store.clone();
        let (checked_place, checked_path, checked_target) =
            (self.place.clone(), path.clone(), canonical.clone());
        let check: approvals::Check = Arc::new(move |_| {
            Ok(resolve(&checked_place, &checked_path)
                .is_ok_and(|current| current == checked_target))
        });
        let task = self
            .runtime
            .spawn(async move { approvals::authorize(&store, proposal, policy, check).await });
        let _abort = AbortOnDrop(task.abort_handle());
        match task
            .await
            .map_err(anyhow::Error::from)
            .and_then(std::convert::identity)
        {
            Ok(Some(_)) => {
                // The binding must still name the same scope after the reviewer or user responds.
                match resolve(&self.place, &path) {
                    Ok(current) if current == canonical => BeforeServe::Proceed,
                    _ => {
                        BeforeServe::deny("The Workspace path changed while waiting for approval.")
                    }
                }
            }
            Ok(None) => {
                BeforeServe::deny("The Daemon-host operation was denied or its approval expired.")
            }
            Err(error) => {
                tracing::warn!(%error, "Could not authorize Daemon-host tool call");
                BeforeServe::deny("The Daemon could not authorize this operation.")
            }
        }
    }
}
