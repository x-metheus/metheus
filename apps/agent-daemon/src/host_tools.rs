//! Daemon-host local tool policy and private credential file leases.

mod credential_files;
mod shell;

use serde_json::{Map, Value};

pub(crate) use self::credential_files::CredentialFiles;
pub(crate) use self::shell::shell;
pub(crate) use crate::activity_problems::SHELL_CREDENTIALS_UNATTENDED as UNATTENDED;

pub(crate) const READ: &str = "read";
pub(crate) const EDIT: &str = "edit";
pub(crate) const WRITE: &str = "write";
pub(crate) const SHELL: &str = "shell";
pub(crate) const NAMES: [&str; 4] = [READ, EDIT, WRITE, SHELL];

pub(crate) fn credential_attempt(name: &str, args: &Map<String, Value>) -> bool {
    name == SHELL
        && args
            .get("credentials")
            .is_some_and(|value| !value.as_array().is_some_and(Vec::is_empty))
}
