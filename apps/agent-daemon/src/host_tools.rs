//! Rig file and shell tools for an operator-selected workspace on the daemon host.

#[cfg(windows)]
mod windows;

use std::path::PathBuf;

use metheus_daemon_instance::PROVIDER_CREDENTIAL_ENV;
use rig_core::tool::Tool;
use rig_harness::prelude::{App, AppPerCallExt, PerCallShell, Processes, Resource, ToolOptions};
use rig_harness::rig_tools::{Edit, Read, Shell, Write};

use crate::agent::conversation::ConversationTools;

pub(crate) const READ: &str = Read::NAME;
pub(crate) const NAMES: [&str; 4] = [READ, Edit::NAME, Write::NAME, Shell::NAME];

#[derive(Debug, Resource)]
pub(crate) struct WorkspaceRoot(pub(crate) PathBuf);

pub(crate) fn register(app: &mut App, workspace: Option<WorkspaceRoot>) {
    if let Some(workspace) = workspace {
        app.insert_resource(workspace);
        crate::agent::reply_images::install(app);
    }
    app.add_tool_per_call(Read::default(), ToolOptions::default())
        .add_tool_per_call(Edit::default(), ToolOptions::default())
        .add_tool_per_call(Write::default(), ToolOptions::default());
    let shell = PerCallShell::new(Shell::default(), app.world_mut());
    let processes = app.world().resource::<Processes>();
    processes.set(processes.launcher().without_env(PROVIDER_CREDENTIAL_ENV));
    #[cfg(windows)]
    let shell = windows::WindowsShell(shell);
    app.add_tool_per_call(shell, ToolOptions::default());
    app.world_mut()
        .resource_mut::<ConversationTools>()
        .shared
        .extend(NAMES);
}
