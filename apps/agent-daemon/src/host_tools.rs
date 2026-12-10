//! Rig file and shell tools for an operator-selected workspace on the daemon host.

mod credential_files;
mod shell;

#[cfg(windows)]
mod windows;

use std::path::PathBuf;

use metheus_credential_redaction::PROVIDER_CREDENTIAL_ENV;
use metheus_daemon_instance::{MANAGED_SESSION_PATH_ENV, MANAGED_SHUTDOWN_TOKEN_ENV};
use rig_core::tool::Tool;
use rig_harness::prelude::{App, AppPerCallExt, PerCallShell, Processes, Resource, ToolOptions};
use rig_harness::rig_tools::{Edit, Read, Shell, Write};

pub(crate) use self::credential_files::CredentialFiles;
pub(crate) use self::shell::{CredentialShell, UNATTENDED, credential_attempt};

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
    processes.set(
        processes
            .launcher()
            .without_env(PROVIDER_CREDENTIAL_ENV)
            .without_env([
                crate::DESKTOP_INGRESS_ENV,
                MANAGED_SHUTDOWN_TOKEN_ENV,
                MANAGED_SESSION_PATH_ENV,
            ]),
    );
    #[cfg(windows)]
    let shell = windows::WindowsShell(shell);
    app.add_tool_per_call(shell, ToolOptions::default());
    shell::describe_credentials(app.world_mut());
    app.world_mut()
        .resource_mut::<ConversationTools>()
        .shared
        .extend(NAMES);
}
