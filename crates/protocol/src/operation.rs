//! File and command operations shared by all Execution Targets.
//!
//! Target selection and credential attachments travel separately from ordinary arguments.

use serde::{Deserialize, Serialize};

/// An operation and the arguments specific to it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "name",
    content = "arguments",
    rename_all = "lowercase",
    deny_unknown_fields
)]
pub enum Operation {
    /// Read text or an image from a file.
    Read(ReadArgs),
    /// Apply ordered text replacements to a file.
    Edit(EditArgs),
    /// Write the full contents of a file.
    Write(WriteArgs),
    /// Run a command in the target's native shell.
    Shell(ShellArgs),
}

/// Arguments for reading text or an image from a file.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReadArgs {
    /// File path on the Execution Target.
    pub path: String,
    /// First text line to read, counting from one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    /// Maximum number of text lines to read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
}

/// Arguments for applying text replacements to a file.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EditArgs {
    /// File path on the Execution Target.
    pub path: String,
    /// Replacements applied in order to the result of the preceding replacement.
    pub edits: Vec<Replacement>,
}

/// One text replacement in an edit call.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Replacement {
    /// Existing text to match.
    pub old_text: String,
    /// Text inserted in its place.
    pub new_text: String,
    /// Whether to replace every match. Defaults to a single match.
    #[serde(default)]
    pub replace_all: bool,
}

/// Arguments for writing the full contents of a file.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WriteArgs {
    /// File path on the Execution Target.
    pub path: String,
    /// New file contents.
    pub content: String,
}

/// Arguments for running a command in the target's native shell.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ShellArgs {
    /// Command line for the target's shell.
    pub command: String,
    /// Requested working directory. The desktop requires a directory before approval.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Requested timeout in seconds, subject to the target's execution limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}
