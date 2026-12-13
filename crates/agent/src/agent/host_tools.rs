//! Rig registration and per-Agent observations for the Daemon's local tools.

mod credentials;
mod files;
mod shell;

use std::path::{Path, PathBuf};

use metheus_local_tools::Seen;
use rig_core::tool::ToolExecutionError;
use rig_harness::prelude::{
    Agent, App, AppPerCallExt, CallPlace, Component, Resource, TokioRuntime, ToolOptions,
};

use super::tool_discovery::{Loading, Native};
use metheus_daemon_core::host_tools::{CredentialFiles, EDIT, READ, SHELL, WRITE};

pub(super) use credentials::CredentialShell;
pub(super) use files::FileCall;
pub(super) use shell::run_shell;

#[derive(Debug, Resource)]
pub(super) struct WorkspaceRoot(pub(super) PathBuf);

impl WorkspaceRoot {
    pub(super) fn available(&self) -> bool {
        self.0.is_dir() && self.0.canonicalize().is_ok_and(|root| root == self.0)
    }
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
    let files = FileCall::registration(app.world().resource::<TokioRuntime>().0.clone());
    app.add_tool_per_call(files::Read(files.clone()), ToolOptions::default())
        .add_tool_per_call(files::Edit(files.clone()), ToolOptions::default())
        .add_tool_per_call(files::Write(files), ToolOptions::default())
        .add_tool_per_call(shell::HostShell::default(), ToolOptions::default());
    Native::shared(Loading::Deferred, READ, "Read a workspace file")
        .aliases(&["file contents", "读取文件", "查看文件"])
        .register(app);
    Native::shared(Loading::Deferred, EDIT, "Edit a workspace file")
        .aliases(&["replace text", "修改文件", "编辑文件"])
        .register(app);
    Native::shared(Loading::Deferred, WRITE, "Write a workspace file")
        .aliases(&["create file", "写入文件", "创建文件"])
        .register(app);
    Native::shared(Loading::Deferred, SHELL, "Run a workspace shell command")
        .aliases(&["run command", "执行命令", "终端"])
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
