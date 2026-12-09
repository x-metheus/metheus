//! Enforce Bot approval immediately before a Daemon-host tool starts.

mod read_workspace;

use std::path::PathBuf;

use rig_core::effect::{Answered, EffectKind, HandlerDescriptor, family};
use rig_core::serve::{Dispatch, ErasedHandler, Reply, Serve, adapters::ToolAdapter};
use rig_core::tool::{
    ExitStatus, PublishedContext, ToolErrorKind, ToolExecutionError, ToolResult, Touches,
};
use rig_ecs::effects::Handler;
use rig_harness::prelude::*;
use serde_json::Value;
use tokio::runtime::Handle;
use uuid::Uuid;

use self::read_workspace::{Grant, ReadGrant, ReadWorkspace};
use super::AbortOnDrop;

use super::conversation::{BotAgent, UserMessageSource, owning_bot};
use super::credential_scopes::CredentialScopes;
use super::effect_owners::EffectOwners;
use super::execution_permissions::ExecutionScopes;
use super::recovery::Journal;
use crate::approvals::{self, Proposal, ReviewArguments, Source};
use crate::desktop_tools::Target;
use crate::host_tools::{
    CredentialFiles, CredentialShell, NAMES, READ, WorkspaceRoot, credential_attempt,
};
use crate::store::Store;
use crate::store::recovery::dispatch::{DispatchError, EffectPermit, Reservation, Settlement};
use crate::store::recovery::{EffectScope, ReceiptOwner};

#[derive(Resource)]
pub(super) struct Host(pub(super) Uuid);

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
    ),
    (ToolCalls, Added<Admitted>, Without<Target>),
>;

fn guard(
    calls: Calls,
    agents: Query<(Option<&BotAgent>, Option<&SpawnedBy>)>,
    (scopes, credential_scopes, owners): (ExecutionScopes, CredentialScopes, EffectOwners),
    (host, workspace, files): (
        Res<Host>,
        Option<Res<WorkspaceRoot>>,
        Option<Res<CredentialFiles>>,
    ),
    (processes, output, per_call): (Res<Processes>, Res<ShellOutput>, PerCallTools),
    (journal, runtime): (Res<Journal>, Res<TokioRuntime>),
    mut commands: Commands,
) {
    let Some(workspace) = workspace else {
        return;
    };
    for (entity, request, &ForAgent(agent), place, handler, source) in &calls {
        if !NAMES.contains(&request.call.function.name.as_str()) {
            continue;
        }
        let bot = owning_bot(agent, &agents);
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
        let function = &request.call.function;
        let execution = scopes.for_call(entity, agent);
        let owner = owners.for_call(entity, agent, execution);
        if credential_attempt(function.name.as_str(), &function.arguments) {
            let tool = CredentialShell {
                store: journal.store.clone(),
                runtime: runtime.0.clone(),
                host: host.0,
                bot,
                place: place.clone(),
                scope: credential_scopes.for_call(entity, agent),
                unattended: execution.is_some(),
                owner,
                arguments: Value::Object(function.arguments.clone()),
                files: files.as_deref().cloned(),
                processes: processes.as_ref().clone(),
                output: output.as_ref().clone(),
            };
            commands
                .entity(entity)
                .insert(CallHandler(Handler(ErasedHandler::new(ToolAdapter::new(
                    tool,
                )))));
            continue;
        }
        let read_grant = (function.name.as_str() == READ).then(ReadGrant::default);
        let mut handler = read_grant
            .as_ref()
            .and_then(|grant| {
                let place = ReadWorkspace::place(
                    place,
                    grant.clone(),
                    journal.store.clone(),
                    runtime.0.clone(),
                );
                per_call.build(READ, place)
            })
            .unwrap_or_else(|| handler.clone());
        handler.0.0 = ErasedHandler::new(HostCall {
            inner: handler.0.0,
            store: journal.store.clone(),
            runtime: runtime.0.clone(),
            host: host.0,
            bot,
            source: scopes.approval_source(entity, agent, bot, source),
            place: place.clone(),
            read_grant,
            owner,
        });
        commands.entity(entity).insert(handler);
    }
}

#[derive(Clone)]
struct HostCall {
    inner: ErasedHandler,
    store: Store,
    runtime: Handle,
    host: Uuid,
    bot: Uuid,
    source: Option<Source>,
    place: CallPlace,
    read_grant: Option<ReadGrant>,
    owner: Option<ReceiptOwner>,
}

pub(crate) fn resolve(place: &CallPlace, path: &str) -> Result<PathBuf, ToolExecutionError> {
    if !place.base.is_dir() || place.workspace.canonical(&place.base) != place.base {
        return Err(ToolExecutionError::refused(
            "The configured Agent Workspace is unavailable or has moved.",
        ));
    }
    let resolved = place.workspace.place(Some(&place.base), true, path)?;
    Ok(place.workspace.canonical(&resolved))
}

impl Serve for HostCall {
    type Family = family::Tool;

    fn descriptor(&self) -> HandlerDescriptor {
        let mut descriptor = self.inner.descriptor();
        descriptor.layers.insert(0, "bot_approval".into());
        descriptor
    }

    fn key(&self) -> rig_core::effect::HandlerKey {
        self.inner.key().clone()
    }

    fn footprint(&self, kind: &EffectKind) -> Option<Touches> {
        self.inner.footprint(kind)
    }

    fn check(&self, kind: &EffectKind) -> Vec<rig_core::completion::UnsupportedOption> {
        self.inner.check(kind)
    }

    async fn serve(&self, kind: EffectKind, dispatch: Dispatch) -> Reply {
        let host = self.clone();
        let task = self
            .runtime
            .spawn(async move { host.execute(kind, dispatch).await });
        let _abort = AbortOnDrop(task.abort_handle());
        task.await
            .unwrap_or_else(|cause| DispatchError::storage(cause.into()).reply())
    }
}

impl HostCall {
    async fn execute(&self, kind: EffectKind, dispatch: Dispatch) -> Reply {
        match self.authorize(kind).await {
            Ok((kind, None)) => self.inner.serve(kind, dispatch).await,
            Ok((kind, Some(reservation))) => {
                let shell = matches!(&kind, EffectKind::ToolCall { name, .. } if name == "shell");
                let published = dispatch.scope::<PublishedContext>();
                let result = self.inner.serve(kind, dispatch).await.into_outcome().await;
                let exit = published
                    .and_then(|context| context.result_context())
                    .and_then(|facts| facts.get::<ExitStatus>().ok().flatten());
                let settlement = match &result {
                    Ok(Answered::ToolResult { result })
                        if result.is_success()
                            && (!shell || matches!(exit, Some(ExitStatus::Exited(_)))) =>
                    {
                        Settlement::Completed
                    }
                    Ok(Answered::ToolResult { result })
                        if result.error().is_some_and(|error| {
                            matches!(
                                error.kind(),
                                ToolErrorKind::InvalidArgs | ToolErrorKind::PermissionDenied
                            )
                        }) =>
                    {
                        Settlement::Rejected
                    }
                    _ => Settlement::Unknown,
                };
                match reservation.settle(settlement).await {
                    Ok(()) => Reply::Outcome(result),
                    Err(error) => error.reply(),
                }
            }
            Err(error) => Reply::Outcome(Ok(Answered::ToolResult {
                result: ToolResult::failed(error),
            })),
        }
    }

    async fn authorize(
        &self,
        kind: EffectKind,
    ) -> Result<(EffectKind, Option<Reservation>), ToolExecutionError> {
        let EffectKind::ToolCall { name, args } = kind else {
            return Err(ToolExecutionError::invalid_args(
                "Expected a Daemon-host tool call.",
            ));
        };
        let mut arguments: Value = serde_json::from_str(&args)
            .map_err(|_| ToolExecutionError::invalid_args("Invalid Daemon-host tool arguments."))?;
        let shell = name == "shell";
        let mutating = self.read_grant.is_none();
        if shell
            && arguments
                .get("credentials")
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
            && let Some(arguments) = arguments.as_object_mut()
        {
            arguments.remove("credentials");
        }
        let path = if shell {
            arguments["cwd"].as_str().unwrap_or(".")
        } else {
            arguments["path"].as_str().ok_or_else(|| {
                ToolExecutionError::invalid_args(
                    "The operation needs a path in the Agent Workspace.",
                )
            })?
        }
        .to_owned();
        let canonical = resolve(&self.place, &path)?;
        let operation = if shell {
            let command = arguments["command"].as_str().ok_or_else(|| {
                ToolExecutionError::invalid_args("The shell operation needs a command.")
            })?;
            format!("{canonical:?}\n{command}")
        } else {
            format!("{canonical:?}")
        };
        let mut effect = None;
        if mutating {
            effect = Some(
                self.store
                    .prepare_effect(
                        self.bot,
                        self.owner,
                        EffectScope::Daemon,
                        name.to_string(),
                        arguments.clone(),
                    )
                    .await
                    .map_err(|error| error.tool_error())?,
            );
        }
        let args = if shell { arguments.to_string() } else { args };
        let proposal = Proposal {
            bot: self.bot,
            source: self.source,
            target: approvals::Target::daemon_host(self.host),
            tool: name.to_string(),
            operation,
            arguments: ReviewArguments::DaemonHost(arguments),
        };
        let (checked_place, checked_path, checked_target) =
            (self.place.clone(), path.clone(), canonical.clone());
        let check = approvals::Check::database(|_| Ok(true)).with_filesystem(move || {
            resolve(&checked_place, &checked_path).is_ok_and(|current| current == checked_target)
        });
        let approval = if effect
            .as_ref()
            .is_some_and(EffectPermit::requires_confirmation)
        {
            approvals::authorize_repeat(&self.store, proposal, check.clone()).await
        } else {
            approvals::authorize_attempt(&self.store, proposal, check.clone()).await
        };
        let authorization = approval
            .map_err(|_| {
                ToolExecutionError::other("The Daemon could not authorize this operation.")
            })?
            .ok_or_else(|| {
                ToolExecutionError::refused(
                    "The Daemon-host operation was denied or its approval expired.",
                )
            })?;
        let reservation = if let Some(effect) = effect {
            Some(
                effect
                    .reserve_approved(&self.store, Some(authorization.revision()), check.clone())
                    .await
                    .map_err(|error| error.tool_error())?,
            )
        } else {
            None
        };
        // The path may have changed while another operation held the SQLite mutex.
        if !resolve(&self.place, &path).is_ok_and(|current| current == canonical) {
            if let Some(reservation) = reservation {
                reservation
                    .settle(Settlement::Rejected)
                    .await
                    .map_err(|error| error.tool_error())?;
            }
            return Err(ToolExecutionError::refused(
                "The Workspace path changed while waiting for approval.",
            ));
        }
        if let (Some(grant), approvals::Authorization::Automatic(revision)) =
            (&self.read_grant, authorization)
        {
            let _ = grant.set(Grant {
                target: canonical,
                revision,
                check,
            });
        }
        Ok((EffectKind::ToolCall { name, args }, reservation))
    }
}
