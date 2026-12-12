//! Daemon-host local tool policy and private credential file leases.

mod credential_files;
pub mod shell;

use std::sync::Arc;

use anyhow::{Result, ensure};
use metheus_local_tools::EditArgs;
use serde_json::{Map, Value};

pub use self::credential_files::CredentialFiles;
pub use self::shell::shell;
pub use crate::activity_problems::SHELL_CREDENTIALS_UNATTENDED as UNATTENDED;

pub const READ: &str = "read";
pub const EDIT: &str = "edit";
pub const WRITE: &str = "write";
pub const SHELL: &str = "shell";
pub const NAMES: [&str; 4] = [READ, EDIT, WRITE, SHELL];

/// An edit checked independently of the target's current contents. Approval
/// and recovery share this immutable batch until execution takes ownership.
#[derive(Clone)]
pub struct WorkspaceEdit(Arc<EditArgs>);

impl WorkspaceEdit {
    pub fn new(args: EditArgs) -> Result<Self> {
        ensure!(
            args.path
                .to_str()
                .is_some_and(|path| !path.is_empty() && !path.contains('\0')),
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

pub fn credential_attempt(name: &str, args: &Map<String, Value>) -> bool {
    name == SHELL
        && args
            .get("credentials")
            .is_some_and(|value| !value.as_array().is_some_and(Vec::is_empty))
}
