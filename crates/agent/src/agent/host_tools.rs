//! Rig registration and per-Agent observations for the Daemon's local tools.

mod credentials;
mod files;
mod shell;

use std::io;
use std::path::{Path, PathBuf};

use uuid::Uuid;

use metheus_local_tools::Seen;
use rig_core::tool::ToolExecutionError;
use rig_harness::prelude::{
    Agent, App, AppPerCallExt, CallPlace, Component, Resource, ToolOptions,
};

use super::tool_discovery::{Loading, Native};
use metheus_daemon_core::host_tools::{CredentialFiles, EDIT, READ, SHELL, WRITE};

pub(super) use shell::run_shell;

#[derive(Debug, Resource)]
pub(super) struct WorkspaceRoot(pub(super) PathBuf);

impl WorkspaceRoot {
    pub(super) fn available(&self) -> bool {
        self.0.is_dir() && self.0.canonicalize().is_ok_and(|root| root == self.0)
    }

    pub(super) fn prepare_bot_directories(&self, bot: Uuid) -> io::Result<(PathBuf, PathBuf)> {
        metheus_daemon_core::workspace_path::prepare_bot_directories(&self.0, bot)
    }
}

pub(super) fn workspace_file_error(path: &str, error: &anyhow::Error) -> String {
    use metheus_daemon_core::store::knowledge::assets::UploadError;
    let reason = match error.downcast_ref::<UploadError>() {
        Some(UploadError::TooLarge) => "exceeds the Library file size limit",
        Some(UploadError::Quota) => "exceeds the Bot Library quota",
        Some(_) => "is invalid or unsupported by the Library",
        None => "must be a readable regular file without symlinks in the Agent Workspace",
    };
    format!("{path:?} {reason}.")
}

#[derive(Resource)]
pub(super) struct HostCredentialFiles(pub(super) CredentialFiles);

#[derive(Component, Default)]
pub(super) struct HostSeen(pub(super) Seen);

pub(super) fn register(
    app: &mut App,
    workspace: Option<WorkspaceRoot>,
    files: Option<CredentialFiles>,
) {
    if let Some(workspace) = workspace {
        app.insert_resource(workspace);
        super::reply_files::install(app);
    }
    if let Some(files) = files {
        app.insert_resource(HostCredentialFiles(files));
    }
    app.register_required_components::<Agent, HostSeen>();
    app.add_tool_per_call(files::Read::default(), ToolOptions::default())
        .add_tool_per_call(files::Edit::default(), ToolOptions::default())
        .add_tool_per_call(files::Write::default(), ToolOptions::default())
        .add_tool_per_call(shell::Shell::default(), ToolOptions::default());
    Native::shared(
        Loading::Deferred,
        READ,
        "Read a file on host or a paired device",
    )
    .aliases(&[
        "read desktop file",
        "读取电脑文件",
        "读取设备文件",
        "file contents",
        "读取文件",
        "查看文件",
    ])
    .register(app);
    Native::shared(
        Loading::Deferred,
        EDIT,
        "Edit a file on host or a paired device",
    )
    .aliases(&[
        "edit desktop file",
        "修改电脑文件",
        "编辑设备文件",
        "replace text",
        "修改文件",
        "编辑文件",
    ])
    .register(app);
    Native::shared(
        Loading::Deferred,
        WRITE,
        "Write a file on host or a paired device",
    )
    .aliases(&[
        "write desktop file",
        "写入电脑文件",
        "创建文件",
        "create file",
        "写入文件",
        "写入设备文件",
    ])
    .register(app);
    Native::shared(
        Loading::Deferred,
        SHELL,
        "Run a shell command on host or a paired device",
    )
    .aliases(&[
        "run desktop command",
        "电脑上执行命令",
        "设备终端",
        "run command",
        "执行命令",
        "终端",
    ])
    .register(app);
}

pub(super) fn resolve(place: &CallPlace, path: &Path) -> Result<PathBuf, ToolExecutionError> {
    if !place.confine
        || !place.base.is_dir()
        || place.workspace.canonical(&place.base) != place.base
    {
        return Err(ToolExecutionError::refused(
            "The configured Agent Workspace is unavailable or has moved.",
        ));
    }
    let target = place
        .workspace
        .resolve(Some(&place.base), &path.to_string_lossy());
    if !target.starts_with(&place.base) {
        return Err(ToolExecutionError::permission_denied(format!(
            "{} is outside the configured Agent Workspace.",
            path.display()
        )));
    }
    Ok(target)
}
