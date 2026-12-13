//! Enforce Bot approval immediately before a Daemon-host tool starts.

pub(super) mod read_workspace;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use metheus_local_tools::{EditArgs, WriteArgs};

use rig_core::effect::{Answered, EffectKind, HandlerDescriptor, family};
use rig_core::serve::{Dispatch, ErasedHandler, Reply, Serve, adapters::ToolAdapter};
use rig_core::tool::{ToolContext, ToolErrorKind, ToolExecutionError, ToolResult, Touches};
use rig_ecs::effects::Handler;
use rig_harness::prelude::*;
use serde_json::Value;
use tokio::runtime::Handle;
use uuid::Uuid;

use self::read_workspace::{FileGrant, Grant, ReadApproval};
use super::AbortOnDrop;

use super::conversation::{BotAgent, UserMessageOrigin, owning_bot};
use super::credential_scopes::CredentialScopes;
use super::desktop_tools::Target;
use super::effect_owners::EffectOwners;
use super::execution_permissions::ExecutionScopes;
use super::host_tools::{
    CredentialShell, FileCall, HostCredentialFiles, HostSeen, WorkspaceRoot, resolve,
};
use super::recovery::Journal;
use super::tool_errors::{dispatch_error, dispatch_reply};
use metheus_daemon_core::approvals::{self, Proposal, ReviewArguments, Source};
use metheus_daemon_core::host_tools::{
    EDIT, NAMES, READ, SHELL, WRITE, WorkspaceEdit, WorkspaceShell, WorkspaceWrite,
    credential_attempt,
};
use metheus_daemon_core::store::Store;
use metheus_daemon_core::store::recovery::ReceiptOwner;
use metheus_daemon_core::store::recovery::dispatch::{
    DispatchError, EffectPermit, Reservation, Settlement,
};

#[derive(Resource)]
pub(super) struct Host(pub(super) Uuid);

pub(crate) fn install(app: &mut App, instance: Uuid) {
    app.insert_resource(Host(instance)).add_systems(
        AgentPass,
        guard
            .after(super::tool_discovery::Eligibility)
            .in_set(PrepareSystems::Edit),
    );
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
        Option<&'static UserMessageOrigin>,
    ),
    (
        ToolCalls,
        Added<Admitted>,
        Without<Target>,
        Without<Outcome>,
    ),
>;

fn guard(
    calls: Calls,
    agents: Query<(Option<&BotAgent>, Option<&SpawnedBy>)>,
    (scopes, credential_scopes, owners): (ExecutionScopes, CredentialScopes, EffectOwners),
    (host, workspace, files): (
        Res<Host>,
        Option<Res<WorkspaceRoot>>,
        Option<Res<HostCredentialFiles>>,
    ),
    seen: Query<&HostSeen>,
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
                files: files.as_ref().map(|files| files.0.clone()),
            };
            commands
                .entity(entity)
                .insert(CallHandler(Handler(ErasedHandler::new(ToolAdapter::new(
                    tool,
                )))));
            continue;
        }
        let grant = FileGrant::default();
        let inner = if function.name.as_str() == SHELL {
            handler.0.0.clone()
        } else {
            let Ok(seen) = seen.get(agent) else {
                commands.entity(entity).insert(Outcome::refused(
                    "Daemon-host files require an Agent observation scope.",
                ));
                continue;
            };
            FileCall::handler(
                runtime.0.clone(),
                place.clone(),
                &seen.0,
                grant.clone(),
                function.name.as_str(),
            )
        };
        let handler = HostCall {
            inner,
            store: journal.store.clone(),
            runtime: runtime.0.clone(),
            host: host.0,
            bot,
            source: scopes.approval_source(entity, agent, bot, source),
            place: place.clone(),
            grant,
            owner,
        };
        commands
            .entity(entity)
            .insert(CallHandler(Handler(ErasedHandler::new(handler))));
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
    grant: FileGrant,
    owner: Option<ReceiptOwner>,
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
            .unwrap_or_else(|cause| dispatch_reply(DispatchError::storage(cause.into())))
    }
}

impl HostCall {
    async fn execute(self, kind: EffectKind, dispatch: Dispatch) -> Reply {
        // Mutations authorize inside Tool::call, after Rig has decoded the arguments.
        if let EffectKind::ToolCall { name, args } = &kind
            && name == READ
        {
            if let Err(error) = self.authorize_read(args).await {
                return Reply::Outcome(Ok(Answered::ToolResult {
                    result: ToolResult::failed(error),
                }));
            }
            return self.inner.serve(kind, dispatch).await;
        }
        let inner = self.inner.clone();
        inner.serve(kind, dispatch.with_scope(Arc::new(self))).await
    }

    async fn authorize_read(&self, args: &str) -> Result<(), ToolExecutionError> {
        let arguments: Value = serde_json::from_str(args)
            .map_err(|_| ToolExecutionError::invalid_args("Invalid Daemon-host tool arguments."))?;
        let path = arguments["path"]
            .as_str()
            .ok_or_else(|| {
                ToolExecutionError::invalid_args(
                    "The operation needs a path in the Agent Workspace.",
                )
            })?
            .to_owned();
        let canonical = resolve(&self.place, Path::new(&path))?;
        let proposal = Proposal {
            bot: self.bot,
            source: self.source,
            target: approvals::Target::daemon_host(self.host),
            display: None,
            tool: READ.to_owned(),
            operation: format!("{canonical:?}"),
            arguments: ReviewArguments::WorkspaceRead(arguments),
        };
        self.approve(proposal, path.into(), canonical, None).await?;
        Ok(())
    }

    async fn approve_file(
        &self,
        tool: &'static str,
        path: &Path,
        arguments: ReviewArguments,
        prepare: impl Future<Output = Result<EffectPermit, DispatchError>>,
    ) -> Result<Reservation, ToolExecutionError> {
        let canonical = resolve(&self.place, path)?;
        let effect = prepare.await.map_err(|error| dispatch_error(&error))?;
        let proposal = Proposal {
            bot: self.bot,
            source: self.source,
            target: approvals::Target::daemon_host(self.host),
            display: None,
            tool: tool.to_owned(),
            operation: format!("{canonical:?}"),
            arguments,
        };
        self.approve(proposal, path.to_owned(), canonical, Some(effect))
            .await?
            .ok_or_else(|| ToolExecutionError::refused(format!("The {tool} was not reserved.")))
    }

    async fn approve(
        &self,
        proposal: Proposal,
        path: PathBuf,
        canonical: PathBuf,
        effect: Option<EffectPermit>,
    ) -> Result<Option<Reservation>, ToolExecutionError> {
        let shell = matches!(proposal.arguments, ReviewArguments::WorkspaceShell(_));
        let mutating = effect.is_some();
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
            super::approvals::authorize_attempt(&self.store, proposal, check.clone()).await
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
                    .map_err(|error| dispatch_error(&error))?,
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
                    .map_err(|error| dispatch_error(&error))?;
            }
            return Err(ToolExecutionError::refused(
                "The Workspace path changed while waiting for approval.",
            ));
        }
        if !shell {
            let retry = match authorization {
                approvals::Authorization::Automatic(revision) if !mutating => Some(ReadApproval {
                    revision,
                    check,
                    store: self.store.clone(),
                }),
                _ => None,
            };
            let _ = self.grant.set(Grant {
                target: canonical,
                retry,
            });
        }
        Ok(reservation)
    }
}

pub(super) fn failed_settlement(error: &ToolExecutionError) -> Settlement {
    match error.kind() {
        ToolErrorKind::InvalidArgs | ToolErrorKind::PermissionDenied => Settlement::Rejected,
        _ => Settlement::Unknown,
    }
}

pub(super) async fn authorize_shell(
    context: &ToolContext,
    shell: &WorkspaceShell,
) -> Result<(Reservation, PathBuf), ToolExecutionError> {
    let host = context.scope::<HostCall>().ok_or_else(|| {
        ToolExecutionError::refused("Daemon-host shells require a Bot Conversation.")
    })?;
    let path = shell.directory().to_owned();
    let canonical = resolve(&host.place, &path)?;
    let effect = host
        .store
        .prepare_workspace_shell(host.bot, host.owner, shell, &[])
        .await
        .map_err(|error| dispatch_error(&error))?;
    let proposal = Proposal {
        bot: host.bot,
        source: host.source,
        target: approvals::Target::daemon_host(host.host),
        display: None,
        tool: SHELL.to_owned(),
        operation: format!("{canonical:?}\n{}", shell.args().command),
        arguments: ReviewArguments::WorkspaceShell(shell.clone()),
    };
    let reservation = host
        .approve(proposal, path, canonical.clone(), Some(effect))
        .await?
        .ok_or_else(|| ToolExecutionError::refused("The shell command was not reserved."))?;
    Ok((reservation, canonical))
}

pub(super) async fn run_write<F>(
    context: &ToolContext,
    write: WriteArgs,
    execute: impl FnOnce(WriteArgs) -> F,
) -> Result<String, ToolExecutionError>
where
    F: Future<Output = Result<String, ToolExecutionError>>,
{
    let host = context.scope::<HostCall>().ok_or_else(|| {
        ToolExecutionError::refused("Daemon-host writes require a Bot Conversation.")
    })?;
    let write = WorkspaceWrite::new(write)
        .map_err(|error| ToolExecutionError::invalid_args(error.to_string()))?;
    let reservation = host
        .approve_file(
            WRITE,
            &write.args().path,
            ReviewArguments::WorkspaceWrite(write.clone()),
            host.store
                .prepare_workspace_write(host.bot, host.owner, &write),
        )
        .await?;
    settle_file(reservation, execute(write.into_args()).await).await
}

pub(super) async fn run_edit<F>(
    context: &ToolContext,
    edit: EditArgs,
    execute: impl FnOnce(EditArgs) -> F,
) -> Result<String, ToolExecutionError>
where
    F: Future<Output = Result<String, ToolExecutionError>>,
{
    let host = context.scope::<HostCall>().ok_or_else(|| {
        ToolExecutionError::refused("Daemon-host edits require a Bot Conversation.")
    })?;
    let edit = WorkspaceEdit::new(edit)
        .map_err(|error| ToolExecutionError::invalid_args(error.to_string()))?;
    let reservation = host
        .approve_file(
            EDIT,
            &edit.args().path,
            ReviewArguments::WorkspaceEdit(edit.clone()),
            host.store
                .prepare_workspace_edit(host.bot, host.owner, &edit),
        )
        .await?;
    settle_file(reservation, execute(edit.into_args()).await).await
}

async fn settle_file(
    reservation: Reservation,
    result: Result<String, ToolExecutionError>,
) -> Result<String, ToolExecutionError> {
    let settlement = match &result {
        Ok(_) => Settlement::Completed,
        Err(error) => failed_settlement(error),
    };
    reservation
        .settle(settlement)
        .await
        .map_err(|error| dispatch_error(&error))?;
    result
}
