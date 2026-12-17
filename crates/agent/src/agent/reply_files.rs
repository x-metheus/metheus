//! Stage approved Workspace files until their assistant reply commits.

use super::tool_discovery::{Loading, Native};
use std::path::PathBuf;

use bevy_ecs::system::SystemParam;
use bevy_tasks::AsyncComputeTaskPool;
use metheus_private_fs::open_absolute_dir;
use rig_harness::prelude::*;
use schemars::JsonSchema;
use serde::Deserialize;
use uuid::Uuid;

use super::AbortOnDrop;
use super::approvals::authorize_attempt;
use super::conversation::{BotAgent, UserMessageOrigin, owning_bot};
use super::execution_permissions::ExecutionScopes;
use super::host_approval::Host;
use super::host_tools::WorkspaceRoot;
use super::recovery::Journal;
use super::staged_reply::{ReplyAccess, StagedReply};
use metheus_daemon_core::approvals::{self, ApprovalDisplay, Proposal, ReviewArguments, Source};
use metheus_daemon_core::attachments::MAX_REPLY_FILES;
use metheus_daemon_core::execution_scope::ExecutionScope;
use metheus_daemon_core::host_tools::READ;
use metheus_daemon_core::store::Store;
use metheus_daemon_core::store::knowledge::assets::{StagedFile, UploadError};
use metheus_daemon_core::workspace_path;

// Preserve the tool name used by saved plans and ongoing Conversations.
pub(crate) const NAME: &str = "attach_images";

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Arguments {
    paths: Vec<String>,
}

pub(crate) fn install(app: &mut App) {
    Native::shared(
        Loading::Deferred,
        NAME,
        "Attach Workspace documents, text files or images to the reply",
    )
    .aliases(&[
        "send a picture",
        "attach an image",
        "attach files",
        "attach CSV",
        "附上图片",
        "发送图片",
        "附上文件",
    ])
    .register(app);
    app.add_open_tool(
        NAME,
        "Attach up to 20 files per reply from relative Agent Workspace paths in display order. Each batch requires explicit approval. Use text, CSV, PDF, DOCX, PPTX, XLSX, XLS or ODS (25 MiB each), or PNG, JPEG, GIF or WebP (10 MiB each). Approved files become immutable Library snapshots when the reply is published.",
        // Serialize calls in the same reply so argument order determines the attachment order and limit.
        ToolOptions::default(),
        attach,
    )
    .add_observer(stage_files)
    .add_systems(
        AgentPass,
        restrict_file_tool.in_set(super::tool_discovery::Eligibility),
    );
}

#[derive(SystemParam)]
struct FileAccess<'w, 's> {
    replies: ReplyAccess<'w, 's>,
    tools: Query<'w, 's, &'static ToolAccess>,
}

impl FileAccess<'_, '_> {
    fn allows(&self, agent: Entity) -> bool {
        self.tools
            .get(agent)
            .is_ok_and(|access| access.allows(READ))
            && self.replies.allows(agent)
    }
}

fn restrict_file_tool(
    mut requests: Query<(&ForAgent, &mut ModelRequest), Added<ModelRequest>>,
    access: FileAccess,
) {
    for (&ForAgent(agent), mut request) in &mut requests {
        if !access.allows(agent) {
            request
                .request_mut()
                .tools
                .retain(|tool| tool.name.as_str() != NAME);
        }
    }
}

type FileCalls<'w, 's> = (
    Query<'w, 's, (&'static CallOf, Option<&'static UserMessageOrigin>)>,
    Query<'w, 's, &'static Turn>,
    Query<'w, 's, &'static StagedReply>,
);

type FileReads<'w> = (
    Res<'w, Host>,
    Res<'w, WorkspaceRoot>,
    Res<'w, Journal>,
    Res<'w, TokioRuntime>,
    Res<'w, Wake>,
);

fn attach(
    called: On<ToolCalled<Arguments>>,
    (calls, turns, staged): FileCalls,
    access: FileAccess,
    agents: Query<(Option<&BotAgent>, Option<&SpawnedBy>)>,
    scopes: ExecutionScopes,
    (host, workspace, journal, runtime, wake): FileReads,
    mut commands: Commands,
) {
    let call = called.call;
    let agent = called.agent;
    let mut call_commands = commands.entity(call);
    let refuse = |message| Outcome::refused(message);
    let Ok((&CallOf(turn_entity), source)) = calls.get(call) else {
        call_commands.insert(refuse("Attachments require an assistant reply."));
        return;
    };
    let (Ok(turn), Some(bot)) = (turns.get(turn_entity), owning_bot(agent, &agents)) else {
        call_commands.insert(refuse("Attachments require an assistant reply."));
        return;
    };
    if !access.allows(agent) {
        call_commands.insert(refuse(
            "Attachments require Daemon-host reads and a reply published to the Conversation.",
        ));
        return;
    }
    let paths = &called.args.paths;
    let count = staged
        .get(agent)
        .ok()
        .and_then(|staged| staged.for_turn(turn.index))
        .map_or(0, |parts| parts.attachments.len());
    if paths.is_empty() || paths.len() > MAX_REPLY_FILES - count {
        call_commands.insert(refuse(
            "Give at least one file path and attach at most 20 files per reply.",
        ));
        return;
    }
    if let Some(error) = paths
        .iter()
        .find_map(|path| workspace_path::validate(path).err())
    {
        call_commands.insert(refuse(error));
        return;
    }
    let job = runtime.0.spawn(load_files(
        journal.store.clone(),
        host.0,
        bot,
        scopes.approval_source(call, agent, bot, source),
        workspace.0.clone(),
        paths.clone(),
    ));
    let abort = AbortOnDrop(job.abort_handle());
    call_commands.insert(Running::spawn(
        AsyncComputeTaskPool::get(),
        &wake,
        async move {
            let _abort = abort;
            job.await
                .unwrap_or_else(|_| Err("The Workspace file read did not complete.".to_owned()))
        },
    ));
}

type FileBatch = Done<Result<Vec<StagedFile>, String>>;

fn stage_files(
    ready: On<Add<FileBatch>>,
    mut calls: Query<(&ForAgent, &CallOf, &mut FileBatch), Without<Outcome>>,
    turns: Query<&Turn, Without<TurnOutcome>>,
    scopes: ExecutionScopes,
    mut commands: Commands,
) {
    // A late result for a stopped call must release its private stages too.
    commands.entity(ready.entity).try_remove::<FileBatch>();
    let Ok((&ForAgent(agent), &CallOf(turn), mut batch)) = calls.get_mut(ready.entity) else {
        return;
    };
    let Ok(turn) = turns.get(turn) else { return };
    let outcome = match std::mem::replace(&mut batch.0, Ok(Vec::new())) {
        Ok(files) => {
            let count = files.len();
            let index = turn.index;
            commands.queue(move |world: &mut World| {
                if world
                    .get::<super::scheduled_tasks::ScheduledRun>(agent)
                    .is_some_and(|run| run.stopped)
                {
                    return;
                }
                let Ok(mut agent) = world.get_entity_mut(agent) else {
                    return;
                };
                agent
                    .entry::<StagedReply>()
                    .or_insert_with(|| StagedReply::new(index))
                    .into_mut()
                    .for_turn_mut(index)
                    .attachments
                    .extend(files);
            });
            let condition = if scopes
                .for_call(ready.entity, agent)
                .is_some_and(ExecutionScope::reports_new_findings)
            {
                " Attachments publish only with new findings or required input requests."
            } else {
                ""
            };
            ToolResult::success(format!("Attached {count} files to this reply.{condition}").into())
                .into()
        }
        Err(error) => Outcome::refused(error),
    };
    commands.entity(ready.entity).try_insert_if_new(outcome);
}

async fn load_files(
    store: Store,
    host: Uuid,
    bot: Uuid,
    source: Option<Source>,
    workspace: PathBuf,
    paths: Vec<String>,
) -> Result<Vec<StagedFile>, String> {
    let proposal = Proposal {
        display: Some(ApprovalDisplay::WorkspaceAttach {
            paths: paths.clone(),
        }),
        bot,
        source,
        target: approvals::Target::daemon_host(host),
        tool: NAME.to_owned(),
        operation: format!("Attach Agent Workspace files to this Conversation: {paths:?}"),
        arguments: ReviewArguments::WorkspaceAttach,
    };
    let check = approvals::Check::bot_exists(bot);
    match authorize_attempt(&store, proposal, check).await {
        Ok(Some(_)) => {}
        Ok(None) => return Err("Attachment denied or approval expired.".to_owned()),
        Err(error) => {
            tracing::warn!(%error, "Could not authorize Workspace attachments");
            return Err("The Daemon could not authorize Workspace attachments.".to_owned());
        }
    }
    let root = tokio::task::spawn_blocking(move || open_absolute_dir(&workspace))
        .await
        .map_err(|_| "The Workspace file read did not complete.")?
        .map_err(|_| "The configured Agent Workspace is unavailable or has moved.")?;
    let index = store.knowledge_index(bot);
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        let root = root
            .try_clone()
            .map_err(|_| "The Agent Workspace is unavailable.")?;
        let file = index
            .stage_workspace_file(root, path.clone())
            .await
            .map_err(|error| {
                let reason = match error.downcast_ref::<UploadError>() {
                    Some(UploadError::TooLarge) => "exceeds the Library file size limit",
                    Some(UploadError::Quota) => "exceeds the Bot Library quota",
                    Some(_) => "is invalid or unsupported by the Library",
                    None => {
                        "must be a readable regular file without symlinks in the Agent Workspace"
                    }
                };
                format!("{path:?} {reason}.")
            })?;
        files.push(file);
    }
    Ok(files)
}
