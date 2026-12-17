//! Daemon-host local tool policy and private credential file leases.

mod credential_files;
pub mod shell;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, ensure};
use metheus_local_tools::{EditArgs, ShellArgs, WriteArgs};
use metheus_protocol::operation::OperationKind;
use serde_json::{Map, Value};

pub use self::credential_files::CredentialFiles;
pub use self::shell::shell;
pub use crate::activity_problems::SHELL_CREDENTIALS_UNATTENDED as UNATTENDED;

pub const READ: &str = OperationKind::Read.name();
pub const EDIT: &str = OperationKind::Edit.name();
pub const WRITE: &str = OperationKind::Write.name();
pub const SHELL: &str = OperationKind::Shell.name();
pub const NAMES: [&str; 4] = [READ, EDIT, WRITE, SHELL];

pub(crate) fn default_shell_directory(cwd: &str) -> bool {
    matches!(cwd, "" | "." | "./")
}

fn valid_file_path(path: &Path) -> bool {
    path.to_str()
        .is_some_and(|path| !path.is_empty() && !path.contains('\0'))
}

/// A shell command relative to the Agent Workspace. Resolve its directory
/// again at dispatch, after approval, before running the process.
#[derive(Clone)]
pub struct WorkspaceShell(Arc<ShellArgs>);

impl WorkspaceShell {
    /// Interactive root commands cannot extend this default.
    pub const DEFAULT_TIMEOUT_SECS: u64 = 10 * 60;
    const MAX_TIMEOUT_SECS: u64 = 2 * 60 * 60;

    pub fn new(mut args: ShellArgs) -> Result<Self> {
        ensure!(
            args.timeout_secs != Some(0),
            "timeout_secs must be at least 1"
        );
        ensure!(!args.command.contains('\0'), "Invalid shell command.");
        if let Some(cwd) = &args.cwd {
            let cwd = cwd
                .to_str()
                .filter(|cwd| !cwd.contains('\0'))
                .ok_or_else(|| anyhow::anyhow!("Invalid shell working directory."))?;
            if default_shell_directory(cwd) {
                args.cwd = None;
            }
        }
        Ok(Self(Arc::new(args)))
    }

    pub fn args(&self) -> &ShellArgs {
        &self.0
    }

    /// Keep the requested timeout in `args()` for recovery fingerprints. The root
    /// gate has already refused requests above the interactive limit.
    pub fn effective_timeout_secs(&self) -> u64 {
        self.0
            .timeout_secs
            .unwrap_or(Self::DEFAULT_TIMEOUT_SECS)
            .min(Self::MAX_TIMEOUT_SECS)
    }

    pub fn launcher(&self) -> metheus_local_tools::Shell {
        shell().with_timeout_ceiling(Duration::from_secs(self.effective_timeout_secs()))
    }

    pub fn approval_operation(
        &self,
        canonical: &Path,
    ) -> (String, crate::approvals::ApprovalDisplay) {
        let timeout_secs =
            u32::try_from(self.effective_timeout_secs()).expect("shell ceiling fits u32");
        (
            format!("{canonical:?}\n{}", self.0.command),
            crate::approvals::ApprovalDisplay::HostShell { timeout_secs },
        )
    }

    pub fn directory(&self) -> &Path {
        self.0.cwd.as_deref().unwrap_or_else(|| Path::new("."))
    }

    pub fn into_args(self, directory: PathBuf) -> ShellArgs {
        ShellArgs {
            cwd: Some(directory),
            ..Arc::unwrap_or_clone(self.0)
        }
    }
}

/// A validated full-file replacement shared by review, recovery and execution.
#[derive(Clone)]
pub struct WorkspaceWrite(Arc<WriteArgs>);

impl WorkspaceWrite {
    pub fn new(args: WriteArgs) -> Result<Self> {
        ensure!(
            valid_file_path(&args.path),
            "The write needs a valid path in the Agent Workspace."
        );
        Ok(Self(Arc::new(args)))
    }

    pub fn args(&self) -> &WriteArgs {
        &self.0
    }

    pub fn into_args(self) -> WriteArgs {
        Arc::unwrap_or_clone(self.0)
    }
}

/// An edit checked independently of the target's current contents. Approval
/// and recovery share this immutable batch until execution takes ownership.
#[derive(Clone)]
pub struct WorkspaceEdit(Arc<EditArgs>);

impl WorkspaceEdit {
    pub fn new(args: EditArgs) -> Result<Self> {
        ensure!(
            valid_file_path(&args.path),
            "The edit needs a valid path in the Agent Workspace."
        );
        args.validate_replacements()?;
        Ok(Self(Arc::new(args)))
    }

    pub fn args(&self) -> &EditArgs {
        &self.0
    }

    pub fn into_args(self) -> EditArgs {
        Arc::unwrap_or_clone(self.0)
    }
}

/// Malformed attachments still need credential validation. Only an empty list opts out.
pub fn has_attachments(value: &Value) -> bool {
    value.as_array().is_none_or(|entries| !entries.is_empty())
}

pub fn credential_attempt(name: &str, args: &Map<String, Value>) -> bool {
    name == SHELL && args.get("credentials").is_some_and(has_attachments)
}
