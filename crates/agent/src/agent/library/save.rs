//! Explicit saves to the root Bot's Library, independent of reply publication.

use std::path::PathBuf;

use metheus_daemon_core::approvals::{self, Proposal, ReviewArguments, Source};
use metheus_daemon_core::host_tools::READ;
use metheus_daemon_core::store::Store;
use metheus_daemon_core::workspace_path;
use metheus_private_fs::{ensure_dir_identity, open_absolute_dir};
use rig_core::tool::{ToolExecutionError, ToolOutput, ToolResult};
use rig_harness::prelude::{
    App, AppToolsExt, Commands, On, Outcome, Query, Res, TokioRuntime, ToolAccess, ToolCalled,
    ToolOptions, Wake,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use super::super::approvals::authorize_attempt;
use super::super::execution_permissions::ExecutionScopes;
use super::super::host_approval::Host;
use super::super::host_tools::{WorkspaceRoot, workspace_file_error};
use super::super::recovery::Journal;
use super::super::spawn_tool_answer;
use super::super::tool_discovery::{Loading, Native};
use super::LibraryTurns;

pub(in crate::agent) const NAME: &str = "library_save";

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Snapshot,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Save {
    mode: Mode,
    path: String,
}

pub(super) fn register(app: &mut App) {
    Native::root_only(
        Loading::Deferred,
        NAME,
        "Save a Workspace file as a Library snapshot",
    )
    .aliases(&[
        "archive",
        "keep a copy",
        "save to library",
        "保存到资料库",
        "归档文件",
        "保存快照",
    ])
    .register(app);
    app.add_open_tool(
        NAME,
        "Only when explicitly asked to archive a Workspace file in this Bot's Library. Use mode snapshot and a relative path. Each approved save copies the file once under its filename, without attaching it to the reply or tracking future changes.",
        ToolOptions::default(),
        called,
    );
}

fn called(
    called: On<ToolCalled<Save>>,
    turns: LibraryTurns,
    access: Query<&ToolAccess>,
    scopes: ExecutionScopes,
    (host, workspace, journal): (Res<Host>, Option<Res<WorkspaceRoot>>, Res<Journal>),
    (runtime, wake): (Res<TokioRuntime>, Res<Wake>),
    mut commands: Commands,
) {
    let mut call = commands.entity(called.call);
    let Some(turn) = turns.root(called.call, called.agent) else {
        call.insert(Outcome::refused(
            "Library access requires a Bot conversation.",
        ));
        return;
    };
    let source = scopes.approval_source(called.call, called.agent, turn.bot, turn.source);
    match called.args.mode {
        Mode::Snapshot => {
            let Some(workspace) = workspace.filter(|_| {
                access
                    .get(called.agent)
                    .is_ok_and(|tools| tools.allows(READ))
            }) else {
                call.insert(Outcome::refused(
                    "Snapshots require Daemon-host Workspace reads.",
                ));
                return;
            };
            let path = &called.args.path;
            if let Err(error) = workspace_path::validate(path) {
                call.insert(Outcome::refused(error));
                return;
            }
            call.insert(spawn_tool_answer(
                &runtime,
                &wake,
                snapshot(
                    journal.store.clone(),
                    host.0,
                    turn.bot,
                    source,
                    workspace.0.clone(),
                    path.clone(),
                ),
                |result| match result {
                    Some(Ok(output)) => ToolResult::success(output),
                    Some(Err(message)) => ToolResult::failed(ToolExecutionError::refused(message)),
                    None => {
                        ToolResult::failed(ToolExecutionError::other("Library save interrupted."))
                    }
                },
            ));
        }
    }
}

async fn snapshot(
    store: Store,
    host: Uuid,
    bot: Uuid,
    source: Option<Source>,
    workspace: PathBuf,
    path: String,
) -> Result<ToolOutput, String> {
    // Pin only the directory before review. The file is opened through this
    // handle after approval, even if the configured name is replaced.
    const MOVED: &str = "The configured Agent Workspace is unavailable or has moved.";
    let (root, check) = tokio::task::spawn_blocking(move || {
        let root = open_absolute_dir(&workspace)?;
        let held = root.try_clone()?;
        let check = approvals::Check::bot_exists(bot)
            .with_filesystem(move || ensure_dir_identity(&held, &workspace).is_ok());
        Ok::<_, std::io::Error>((root, check))
    })
    .await
    .map_err(|_| MOVED)?
    .map_err(|_| MOVED)?;
    let proposal = Proposal {
        display: None,
        bot,
        source,
        target: approvals::Target::daemon_host(host),
        tool: NAME.into(),
        operation: format!(
            "Read Agent Workspace file {path:?} once and save a private snapshot in this Bot's Library."
        ),
        arguments: ReviewArguments::WorkspaceSnapshot { path: path.clone() },
    };
    let authorization = authorize_attempt(&store, proposal, check.clone())
        .await
        .map_err(|_| "The Daemon could not authorize the Library snapshot.")?
        .ok_or("Library snapshot denied or its approval expired.")?;
    let file = store
        .knowledge_index(bot)
        .stage_workspace_file(root, path.clone())
        .await
        .map_err(|error| workspace_file_error(&path, &error))?;
    if !store
        .approval_is_current(Some(authorization.revision()), check)
        .await
        .unwrap_or(false)
    {
        return Err("Library snapshot approval expired.".into());
    }
    let request = match source {
        Some(Source::User(request)) => Some(request),
        _ => None,
    };
    let (id, title) = file.save_snapshot(request).await.map_err(|error| {
        tracing::warn!(%error, "Could not commit Workspace snapshot");
        "The Library could not save this snapshot."
    })?;
    Ok(ToolOutput::json(
        json!({"document_id":id,"title":title,"mode":"snapshot"}),
    ))
}
