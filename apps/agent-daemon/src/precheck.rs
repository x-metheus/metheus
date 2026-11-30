//! Bounded, model-free observations for Scheduled Task Prechecks.

mod script;

use std::fmt::Write;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
use cap_std::ambient_authority;
use cap_std::fs::{Dir, OpenOptions};
use ring::digest::{SHA256, digest};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Semaphore;
use tokio::task::AbortHandle;
use uuid::Uuid;

use crate::agent::execution_permissions::ExecutionScope;
use crate::approvals::{self, Event, Status};
use crate::host_tools::READ;
use crate::store::{Store, scheduled_tasks::prechecks};

pub(crate) type Observation = Result<String, &'static str>;

const MAX_BYTES: u64 = 1024 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(10);
// Filesystem calls already running cannot be aborted. Keep stalled reads bounded across Runs.
static READS: Semaphore = Semaphore::const_new(4);

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(crate) enum Definition {
    FileSha256 {
        /// A regular file in the daemon's Agent Workspace, with slash-separated relative components.
        path: String,
        /// Optional initial SHA-256 (64 lowercase hex characters). With no baseline, the first read is a finding.
        expected_sha256: Option<String>,
    },
    Script(Box<Script>),
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Script {
    /// One to four regular workspace files of up to 64 KiB each.
    inputs: Vec<script::Input>,
    /// A JSON-encoded expression that returns the observation to compare between Runs.
    expression: String,
    /// An optional initial observation encoded as JSON. Without it the first observation is a finding.
    expected_json: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub(crate) enum Finding {
    FileSha256 {
        path: String,
        previous_sha256: Option<String>,
        current_sha256: String,
    },
    Script {
        paths: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        previous: Option<Value>,
        current: Value,
    },
}

impl Definition {
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::FileSha256 {
                path,
                expected_sha256,
            } => {
                validate_path(path)?;
                if expected_sha256.as_ref().is_some_and(|digest| {
                    digest.len() != 64
                        || !digest
                            .bytes()
                            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
                }) {
                    return Err("expectedSha256 must contain 64 lowercase hexadecimal characters.");
                }
            }
            Self::Script(script) => {
                let inputs = &script.inputs;
                if inputs.is_empty() || inputs.len() > script::MAX_INPUTS {
                    return Err("A Precheck script needs one to four inputs.");
                }
                for input in inputs {
                    validate_path(&input.path)?;
                }
                script::Expression::compile(&script.expression, inputs)?;
                self.initial_value()?;
            }
        }
        Ok(())
    }

    pub(crate) fn initial_value(&self) -> Result<Option<String>, &'static str> {
        match self {
            Self::FileSha256 {
                expected_sha256, ..
            } => Ok(expected_sha256.clone()),
            Self::Script(script) => script
                .expected_json
                .as_deref()
                .map(script::baseline)
                .transpose(),
        }
    }

    pub(crate) fn finding(
        &self,
        previous: Option<String>,
        current: String,
    ) -> serde_json::Result<Finding> {
        Ok(match self {
            Self::FileSha256 { path, .. } => Finding::FileSha256 {
                path: path.clone(),
                previous_sha256: previous,
                current_sha256: current,
            },
            Self::Script(script) => Finding::Script {
                paths: script
                    .inputs
                    .iter()
                    .map(|input| input.path.clone())
                    .collect(),
                previous: previous.as_deref().map(serde_json::from_str).transpose()?,
                current: serde_json::from_str(&current)?,
            },
        })
    }

    fn operation(&self) -> String {
        match self {
            Self::FileSha256 { path, .. } => format!("Read {path} to compare its SHA-256."),
            Self::Script(script) => {
                let paths: Vec<_> = script
                    .inputs
                    .iter()
                    .map(|input| input.path.as_str())
                    .collect();
                format!("Read {paths:?} and pass the script's changed observation to the Bot.")
            }
        }
    }

    fn observe_files(&self, workspace: &Path, cancelled: &AtomicBool) -> Observation {
        let read = |path: &str, limit| {
            if cancelled.load(Ordering::Relaxed) {
                return Err("The Precheck stopped before completing its reads.");
            }
            read_file(workspace, path, limit)
        };
        match self {
            Self::FileSha256 { path, .. } => {
                let content = read(path, MAX_BYTES)?;
                let mut hex = String::with_capacity(64);
                for byte in digest(&SHA256, &content).as_ref() {
                    write!(hex, "{byte:02x}").expect("writing to a String cannot fail");
                }
                Ok(hex)
            }
            Self::Script(script) => {
                let expression = script::Expression::compile(&script.expression, &script.inputs)?;
                let values: Vec<_> = script
                    .inputs
                    .iter()
                    .map(|input| input.decode(read(&input.path, script::MAX_INPUT_BYTES)?))
                    .collect::<Result<_, _>>()?;
                expression.observe(&values)
            }
        }
    }

    /// Observe under current permissions for an admitted Run, including a confirmed retry.
    pub(crate) async fn observe(
        self,
        store: &Store,
        bot: Uuid,
        scope: ExecutionScope,
        workspace: Option<PathBuf>,
    ) -> Observation {
        self.validate()?;
        scope.mode.check_precheck(READ)?;
        let workspace =
            workspace.ok_or("No Agent Workspace is configured for Daemon-host reads.")?;
        let (revision, settings, bot_name, _, _) = store
            .approval_context(bot, None)
            .await
            .map_err(|_| "Could not load the Bot's current permissions for the Precheck.")?;
        let active: approvals::Check =
            Arc::new(move |db| Ok(prechecks::is_checking(db, scope.run, Some(bot))?));
        if !settings.permits_precheck_read() {
            // User-authored rules need judgment. Keep the check model-free using manual approval.
            let event = Event {
                id: Uuid::new_v4(),
                bot,
                bot_name,
                target: "Agent Daemon workspace".to_owned(),
                tool: "Scheduled Task Precheck".to_owned(),
                operation: self.operation(),
                status: Status::Pending,
                reason:
                    "A model-free Precheck needs approval under the current Bot Approval Rules."
                        .to_owned(),
            };
            if !approvals::ask(store, event, Some(revision), active.clone())
                .await
                .map_err(|_| "Could not verify permission for the Precheck read.")?
            {
                return Err("The Precheck read was denied or its approval expired.");
            }
        }
        tokio::time::timeout(READ_TIMEOUT, async move {
            let permit = read_permit().await;
            if !store
                .approval_is_current(Some(revision), active)
                .await
                .map_err(|_| "Could not verify permission for the Precheck read.")?
            {
                return Err("The Precheck read was denied or its approval expired.");
            }
            observe_files(workspace, self, permit).await
        })
        .await
        .map_err(|_| "The Agent Workspace file read timed out.")?
    }
}

async fn read_permit() -> tokio::sync::SemaphorePermit<'static> {
    READS
        .acquire()
        .await
        .expect("the Precheck read semaphore stays open")
}

async fn observe_files(
    workspace: PathBuf,
    definition: Definition,
    permit: tokio::sync::SemaphorePermit<'static>,
) -> Observation {
    let cancelled = Arc::new(AtomicBool::new(false));
    let worker_cancelled = cancelled.clone();
    let read = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        definition.observe_files(&workspace, &worker_cancelled)
    });
    let _read_guard = ReadGuard {
        queued: read.abort_handle(),
        cancelled,
    };
    read.await
        .map_err(|_| "The Agent Workspace file read could not complete.")?
}

struct ReadGuard {
    queued: AbortHandle,
    cancelled: Arc<AtomicBool>,
}

impl Drop for ReadGuard {
    fn drop(&mut self) {
        // In-flight filesystem calls can finish, but a stopped worker can skip subsequent inputs.
        self.cancelled.store(true, Ordering::Relaxed);
        self.queued.abort();
    }
}

fn validate_path(path: &str) -> Result<(), &'static str> {
    if path.len() > 1024
        || path.contains(['\\', ':'])
        || path.chars().any(char::is_control)
        || path
            .split('/')
            .any(|part| part.is_empty() || matches!(part, "." | ".."))
    {
        return Err(
            "Use a relative file path inside the Agent Workspace, with no parent or current directory components.",
        );
    }
    Ok(())
}

fn read_file(workspace: &Path, path: &str, limit: u64) -> Result<Vec<u8>, &'static str> {
    let mut directory = open_workspace(workspace)?;
    let file_error =
        "The Precheck needs a readable regular file without symlinks in the Agent Workspace.";
    let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
    for part in parent.split('/').filter(|part| !part.is_empty()) {
        directory = directory.open_dir_nofollow(part).map_err(|_| file_error)?;
    }
    if !directory
        .symlink_metadata(name)
        .map_err(|_| file_error)?
        .is_file()
    {
        return Err(file_error);
    }
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        // A file replaced by a FIFO between metadata and open must never block the worker.
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = directory
        .open_with(name, &options)
        .map_err(|_| file_error)?;
    if !file.metadata().map_err(|_| file_error)?.is_file() {
        return Err(file_error);
    }
    let mut reader = file.take(limit + 1);
    let mut content = Vec::new();
    reader.read_to_end(&mut content).map_err(|_| file_error)?;
    if reader.limit() == 0 {
        return Err(if limit == MAX_BYTES {
            "The Precheck file exceeds the 1 MiB limit."
        } else {
            "A Precheck script input exceeds the 64 KiB limit."
        });
    }
    Ok(content)
}

fn open_workspace(workspace: &Path) -> Result<Dir, &'static str> {
    let moved = "The configured Agent Workspace is unavailable or has moved.";
    let root = workspace
        .ancestors()
        .last()
        .filter(|root| workspace.is_absolute() && root.has_root())
        .ok_or(moved)?;
    let mut directory = Dir::open_ambient_dir(root, ambient_authority()).map_err(|_| moved)?;
    for part in workspace
        .strip_prefix(root)
        .map_err(|_| moved)?
        .components()
    {
        // The operator resolved the workspace at startup. Reopen it without following a replacement symlink.
        directory = directory
            .open_dir_nofollow(part.as_os_str())
            .map_err(|_| moved)?;
    }
    Ok(directory)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;

    use serde_json::json;

    use super::{Definition, MAX_BYTES, Observation, observe_files, read_permit, script};

    async fn check(workspace: PathBuf, path: &str) -> Observation {
        let definition = Definition::FileSha256 {
            path: path.to_owned(),
            expected_sha256: None,
        };
        definition.validate()?;
        observe_files(workspace, definition, read_permit().await).await
    }

    #[tokio::test]
    async fn file_precheck_hashes_only_bounded_workspace_reads() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        let file = workspace.join("data/version.txt");
        fs::create_dir(workspace.join("data")).unwrap();
        fs::write(&file, b"A").unwrap();
        assert_eq!(
            check(workspace.clone(), "data/version.txt").await.unwrap(),
            "559aead08264d5795d3909718cdd05abd49572e84fe55590eef31a88a08fdffd"
        );
        assert!(check(workspace.clone(), "../other.txt").await.is_err());
        fs::OpenOptions::new()
            .write(true)
            .open(file)
            .unwrap()
            .set_len(MAX_BYTES + 1)
            .unwrap();
        assert_eq!(
            check(workspace, "data/version.txt").await,
            Err("The Precheck file exceeds the 1 MiB limit.")
        );
    }

    #[test]
    fn script_workspace_reads_are_bounded_and_validate_the_input_format() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        let file = workspace.join("status.json");
        let definition = json!({
            "kind": "script",
            "inputs": [{"path": "status.json", "format": "json"}],
            "expression": r#"{"op":"input","source":0,"pointer":"/state"}"#,
        });
        let check: Definition = serde_json::from_value(definition.clone()).unwrap();
        check.validate().unwrap();
        assert_eq!(
            check.observe_files(&workspace, &AtomicBool::new(true)),
            Err("The Precheck stopped before completing its reads.")
        );
        let cancelled = AtomicBool::new(false);
        fs::write(&file, b"invalid JSON").unwrap();
        assert_eq!(
            check.observe_files(&workspace, &cancelled),
            Err("A Precheck input is not valid JSON.")
        );
        fs::OpenOptions::new()
            .write(true)
            .open(file)
            .unwrap()
            .set_len(script::MAX_INPUT_BYTES + 1)
            .unwrap();
        assert_eq!(
            check.observe_files(&workspace, &cancelled),
            Err("A Precheck script input exceeds the 64 KiB limit.")
        );

        for path in [
            "../other.json",
            "/outside.json",
            "https://example.com/status.json",
        ] {
            let mut invalid = definition.clone();
            invalid["inputs"][0]["path"] = json!(path);
            let invalid: Definition = serde_json::from_value(invalid).unwrap();
            assert!(invalid.validate().is_err(), "{path}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn file_precheck_refuses_symlinks_to_files_outside_the_workspace() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("version.txt"), b"A").unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("version.txt"),
            root.path().join("direct"),
        )
        .unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("directory")).unwrap();
        let workspace = root.path().canonicalize().unwrap();
        assert!(check(workspace.clone(), "direct").await.is_err());
        assert!(check(workspace, "directory/version.txt").await.is_err());
    }
}
