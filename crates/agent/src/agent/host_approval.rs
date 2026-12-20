//! Enforce Bot approval immediately before a Bot Computer tool starts.

pub(super) mod read_workspace;

use metheus_local_tools::{EditArgs, Seen, WriteArgs};
use metheus_protocol::operation::{Operation, ReadArgs};
use rig_core::tool::{ToolContext, ToolErrorKind, ToolExecutionError, ToolOutput};
use rig_harness::prelude::{
    CallPlace, Decider, Decision, Entity, ForAgent, Outcome, Query, ReadyToStart, Resource,
    ToolRequest, With,
};
use std::path::{Path, PathBuf};
use uuid::Uuid;

use self::read_workspace::{FileGrant, Grant, ReadApproval};
use super::conversation::BotAgent;
use super::execution::{Call, selector};
use super::execution_permissions::ExecutionScopes;
use super::host_tools::{resolve, run_shell};
use super::tool_errors::dispatch_error;
use metheus_daemon_core::approvals::{self, Proposal, ReviewArguments};
use metheus_daemon_core::credential_attachments::Attachment;
use metheus_daemon_core::execution_target::BOT_COMPUTER;
use metheus_daemon_core::host_tools::{
    EDIT, READ, SHELL, WRITE, WorkspaceEdit, WorkspaceShell, WorkspaceWrite,
};
use metheus_daemon_core::store::recovery::dispatch::{
    DispatchError, EffectPermit, Reservation, Settlement,
};

/// Check the caller before approval. Subagents can share their root's Turn and provenance.
pub(super) fn guard_root_shell(
    mut calls: Query<(Entity, &ForAgent, &ToolRequest, &mut Decision), ReadyToStart>,
    roots: Query<(), With<BotAgent>>,
    scopes: ExecutionScopes,
) {
    for (call, &ForAgent(agent), request, mut decision) in &mut calls {
        let function = &request.call.function;
        if !decision.is_decided()
            && function.name == SHELL
            && selector(function).is_some_and(|target| target.eq_ignore_ascii_case(BOT_COMPUTER))
            && roots.contains(agent)
            && scopes.for_call(call, agent).is_none()
            && let Some(value) = function.arguments.get("timeout_secs")
            && let Ok(seconds) = rig_core::tool::decode_args::<u64>(value)
            && seconds > WorkspaceShell::DEFAULT_TIMEOUT_SECS
        {
            decision.decide(
                Decider::plugin("host_shell"),
                Outcome::refused("Host shell timeout_secs cannot exceed 600 seconds here. Delegate long-running commands to a Subagent."),
            );
        }
    }
}

#[derive(Resource)]
pub(super) struct Host(pub(super) Uuid);

pub(super) struct HostCall<'a> {
    pub(super) call: &'a Call,
    pub(super) place: &'a CallPlace,
    pub(super) seen: Seen,
    pub(super) grant: FileGrant,
}

impl<'a> HostCall<'a> {
    pub(super) fn new(call: &'a Call, place: &'a CallPlace) -> Result<Self, ToolExecutionError> {
        let seen = call.seen.as_ref().ok_or_else(|| {
            ToolExecutionError::refused("Bot Computer files require an Agent observation scope.")
        })?;
        Ok(Self {
            call,
            place,
            seen: if place.overlaid {
                seen.fork()
            } else {
                seen.clone()
            },
            grant: FileGrant::default(),
        })
    }

    pub(super) async fn run(
        &self,
        context: &mut ToolContext,
        operation: Operation,
        credentials: Vec<Attachment>,
    ) -> Result<ToolOutput, ToolExecutionError> {
        match operation {
            Operation::Read(args) => {
                self.authorize_read(&args).await?;
                self.read(context, args).await
            }
            Operation::Edit(args) => self.edit(args).await.map(ToolOutput::text),
            Operation::Write(args) => self.write(args).await.map(ToolOutput::text),
            Operation::Shell(args) if credentials.is_empty() => {
                run_shell(self, context, args).await.map(ToolOutput::text)
            }
            Operation::Shell(args) => self
                .credential_shell(context, args, credentials)
                .await
                .map(ToolOutput::text),
        }
    }

    async fn authorize_read(&self, args: &ReadArgs) -> Result<(), ToolExecutionError> {
        let canonical = resolve(self.place, Path::new(&args.path))?;
        let proposal = Proposal {
            bot: self.call.bot,
            source: self.call.source,
            target: approvals::Target::bot_computer(self.call.host),
            display: None,
            tool: READ.to_owned(),
            operation: format!("{canonical:?}"),
            arguments: ReviewArguments::WorkspaceRead(args.clone()),
        };
        self.approve(proposal, args.path.clone().into(), canonical, None)
            .await?;
        Ok(())
    }

    async fn approve_file(
        &self,
        tool: &'static str,
        path: &Path,
        arguments: ReviewArguments,
        prepare: impl Future<Output = Result<EffectPermit, DispatchError>>,
    ) -> Result<Reservation, ToolExecutionError> {
        let canonical = resolve(self.place, path)?;
        let effect = prepare.await.map_err(|error| dispatch_error(&error))?;
        let proposal = Proposal {
            bot: self.call.bot,
            source: self.call.source,
            target: approvals::Target::bot_computer(self.call.host),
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
            approvals::authorize_repeat(&self.call.store, proposal, check.clone()).await
        } else {
            super::approvals::authorize_attempt(&self.call.store, proposal, check.clone()).await
        };
        let authorization = approval
            .map_err(|_| {
                ToolExecutionError::other("The Daemon could not authorize this operation.")
            })?
            .ok_or_else(|| {
                ToolExecutionError::refused(
                    "The Bot Computer operation was denied or its approval expired.",
                )
            })?;
        let reservation = if let Some(effect) = effect {
            Some(
                effect
                    .reserve_approved(
                        &self.call.store,
                        Some(authorization.revision()),
                        check.clone(),
                    )
                    .await
                    .map_err(|error| dispatch_error(&error))?,
            )
        } else {
            None
        };
        // The path may have changed while another operation held the SQLite mutex.
        if !resolve(self.place, &path).is_ok_and(|current| current == canonical) {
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
                    store: self.call.store.clone(),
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
    host: &HostCall<'_>,
    shell: &WorkspaceShell,
) -> Result<(Reservation, PathBuf), ToolExecutionError> {
    let path = shell.directory().to_owned();
    let canonical = resolve(host.place, &path)?;
    let effect = host
        .call
        .store
        .prepare_workspace_shell(host.call.bot, host.call.owner, shell, &[])
        .await
        .map_err(|error| dispatch_error(&error))?;
    let (operation, display) = shell.approval_operation(&canonical);
    let proposal = Proposal {
        bot: host.call.bot,
        source: host.call.source,
        target: approvals::Target::bot_computer(host.call.host),
        display: Some(display),
        tool: SHELL.to_owned(),
        operation,
        arguments: ReviewArguments::WorkspaceShell(shell.clone()),
    };
    let reservation = host
        .approve(proposal, path, canonical.clone(), Some(effect))
        .await?
        .ok_or_else(|| ToolExecutionError::refused("The shell command was not reserved."))?;
    Ok((reservation, canonical))
}

pub(super) async fn run_write<F>(
    host: &HostCall<'_>,
    write: WriteArgs,
    execute: impl FnOnce(WriteArgs) -> F,
) -> Result<String, ToolExecutionError>
where
    F: Future<Output = Result<String, ToolExecutionError>>,
{
    let write = WorkspaceWrite::new(write)
        .map_err(|error| ToolExecutionError::invalid_args(error.to_string()))?;
    let reservation = host
        .approve_file(
            WRITE,
            &write.args().path,
            ReviewArguments::WorkspaceWrite(write.clone()),
            host.call
                .store
                .prepare_workspace_write(host.call.bot, host.call.owner, &write),
        )
        .await?;
    settle_file(reservation, execute(write.into_args()).await).await
}

pub(super) async fn run_edit<F>(
    host: &HostCall<'_>,
    edit: EditArgs,
    execute: impl FnOnce(EditArgs) -> F,
) -> Result<String, ToolExecutionError>
where
    F: Future<Output = Result<String, ToolExecutionError>>,
{
    let edit = WorkspaceEdit::new(edit)
        .map_err(|error| ToolExecutionError::invalid_args(error.to_string()))?;
    let reservation = host
        .approve_file(
            EDIT,
            &edit.args().path,
            ReviewArguments::WorkspaceEdit(edit.clone()),
            host.call
                .store
                .prepare_workspace_edit(host.call.bot, host.call.owner, &edit),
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
