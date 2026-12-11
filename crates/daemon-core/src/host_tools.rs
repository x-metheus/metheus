//! Daemon-host local tool policy and private credential file leases.

mod credential_files;
pub mod shell;

use serde_json::{Map, Value};

pub use self::credential_files::CredentialFiles;
pub use self::shell::shell;
pub use crate::activity_problems::SHELL_CREDENTIALS_UNATTENDED as UNATTENDED;

pub const READ: &str = "read";
pub const EDIT: &str = "edit";
pub const WRITE: &str = "write";
pub const SHELL: &str = "shell";
pub const NAMES: [&str; 4] = [READ, EDIT, WRITE, SHELL];

pub fn credential_attempt(name: &str, args: &Map<String, Value>) -> bool {
    name == SHELL
        && args
            .get("credentials")
            .is_some_and(|value| !value.as_array().is_some_and(Vec::is_empty))
}
