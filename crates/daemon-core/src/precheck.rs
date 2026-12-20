//! Bounded, model-free observations for Scheduled Task Prechecks.

mod script;

use std::fmt::Write;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use metheus_private_fs::open_absolute_dir;
use metheus_protocol::{Problem, ProblemBody};
use ring::digest::{SHA256, digest};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Semaphore;
use tokio::task::AbortHandle;
use uuid::Uuid;

use crate::activity_problems::{self, Diagnostic};
use crate::approvals::{self, Event, Status};
use crate::execution_scope::ExecutionScope;
use crate::execution_target::PlaceKind;
use crate::store::{Store, scheduled_tasks::prechecks};
use crate::workspace_path;
use metheus_protocol::operation::OperationKind;

/// A model-free observation or a coded problem with display-safe detail.
pub type Observation = Result<String, ProblemBody>;

type Failure = Diagnostic;

const DENIED: Failure = Failure::new(
    Problem::PrecheckReadDenied,
    "The Precheck read was denied or its approval expired.",
);
const COULD_NOT_VERIFY: Failure = Failure::new(
    Problem::PrecheckReadFailed,
    "Could not verify permission for the Precheck read.",
);

const MAX_BYTES: u64 = 1024 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(10);
// Filesystem calls already running cannot be aborted. Keep stalled reads bounded across Runs.
static READS: Semaphore = Semaphore::const_new(4);

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, JsonSchema)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Definition {
    FileSha256 {
        /// Slash-separated path relative to the Agent Workspace. One regular file of up to 1 MiB.
        path: String,
        /// Initial SHA-256 (64 lowercase hex characters).
        expected_sha256: Option<String>,
    },
    Script(Box<Script>),
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, JsonSchema)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Script {
    /// One to four workspace files of up to 64 KiB each.
    inputs: Vec<script::Input>,
    /// JSON string (4 KiB max) yielding an observation (8 KiB max).
    /// `{"op":"input","source":0,"pointer":"/version"}` uses a zero-based input and optional
    /// JSON Pointer (JSON inputs only, null if no match). Omit pointer for the whole value.
    /// Other ops and keys are `literal(value)`, `trim(value)`, `contains(value,needle)`,
    /// `eq(left,right)`, `if(condition,then,otherwise)`, `object(fields)`. Use expressions
    /// for operands and as values in the `fields` map. `literal` takes raw JSON. `needle` is a string.
    expression: String,
    /// Initial observation as JSON text.
    expected_json: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum Finding {
    Failure {
        problem: ProblemBody,
    },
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
                workspace_path::validate(path)?;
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
                    workspace_path::validate(&input.path)?;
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

    fn observe_files(&self, workspace: &Path, cancelled: &AtomicBool) -> Result<String, Failure> {
        let read = |path: &str, limit| {
            if cancelled.load(Ordering::Relaxed) {
                return Err(Failure::new(
                    Problem::PrecheckReadFailed,
                    "The Precheck stopped before completing its reads.",
                ));
            }
            read_file(workspace, path, limit)
        };
        match self {
            Self::FileSha256 { path, .. } => {
                let content = read(path, MAX_BYTES)?;
                Ok(sha256_hex(&content))
            }
            Self::Script(script) => {
                let expression = script::Expression::compile(&script.expression, &script.inputs)
                    .map_err(|message| Failure::new(Problem::PrecheckDefinitionInvalid, message))?;
                let values: Vec<_> = script
                    .inputs
                    .iter()
                    .map(|input| {
                        let content = read(&input.path, script::MAX_INPUT_BYTES)?;
                        input.decode(content).map_err(|message| {
                            Failure::new(Problem::PrecheckInputUnreadable, message)
                        })
                    })
                    .collect::<Result<_, _>>()?;
                expression
                    .observe(&values)
                    .map_err(|message| Failure::new(Problem::PrecheckObservationFailed, message))
            }
        }
    }

    /// Observe under current permissions for an admitted Run, including a confirmed retry.
    pub async fn observe(
        self,
        store: &Store,
        bot: Uuid,
        scope: ExecutionScope,
        workspace: Option<PathBuf>,
    ) -> Observation {
        self.validate()
            .map_err(|message| Failure::new(Problem::PrecheckDefinitionInvalid, message))?;
        if !scope
            .mode
            .allows_operation(PlaceKind::BotComputer, OperationKind::Read)
        {
            return Err(Failure::new(
                Problem::PrecheckReadDenied,
                crate::execution_scope::READ_ONLY_REFUSAL,
            )
            .into());
        }
        let workspace = workspace.ok_or(Failure::new(
            Problem::PrecheckWorkspaceUnavailable,
            "No Agent Workspace is configured for Bot Computer reads.",
        ))?;
        let (revision, settings, bot_name, _, _) =
            store.approval_context(bot, None).await.map_err(|_| {
                Failure::new(
                    Problem::PrecheckReadFailed,
                    "Could not load the Bot's current permissions for the Precheck.",
                )
            })?;
        let active = approvals::Check::database(move |db| {
            Ok(prechecks::is_checking(db, scope.run, Some(bot))?)
        });
        if !settings.permits_precheck_read() {
            // User-authored rules need judgment. Keep the check model-free using manual approval.
            let event = Event {
                id: Uuid::new_v4(),
                bot,
                bot_name,
                target: "Agent Daemon workspace".into(),
                tool: "Scheduled Task Precheck".to_owned(),
                operation: self.operation(),
                status: Status::Pending,
                reason: activity_problems::problem(
                    Problem::ApprovalPrecheckRules,
                    "A model-free Precheck needs approval under the current Bot Approval Rules.",
                )
                .into(),
                resolution: None,
                display: None,
                credential_detail: None,
                outcome_unknown: None,
            };
            if !approvals::ask(store, event, Some(revision), active.clone())
                .await
                .map_err(|_| COULD_NOT_VERIFY)?
            {
                return Err(DENIED.into());
            }
        }
        tokio::time::timeout(READ_TIMEOUT, async move {
            let permit = read_permit().await;
            if !store
                .approval_is_current(Some(revision), active)
                .await
                .map_err(|_| COULD_NOT_VERIFY)?
            {
                return Err(DENIED);
            }
            observe_files(workspace, self, permit).await
        })
        .await
        .map_err(|_| {
            Failure::new(
                Problem::PrecheckTimedOut,
                "The Agent Workspace file read timed out.",
            )
        })?
        .map_err(ProblemBody::from)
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
) -> Result<String, Failure> {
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
    read.await.map_err(|_| {
        Failure::new(
            Problem::PrecheckReadFailed,
            "The Agent Workspace file read could not complete.",
        )
    })?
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

fn read_file(workspace: &Path, path: &str, limit: u64) -> Result<Vec<u8>, Failure> {
    let directory = open_absolute_dir(workspace).map_err(|_| {
        Failure::new(
            Problem::PrecheckWorkspaceUnavailable,
            "The configured Agent Workspace is unavailable or has moved.",
        )
    })?;
    const FILE_ERROR: Failure = Failure::new(
        Problem::PrecheckInputUnreadable,
        "The Precheck needs a readable regular file without symlinks in the Agent Workspace.",
    );
    let (file, _) = workspace_path::open_regular(directory, path).map_err(|_| FILE_ERROR)?;
    let mut reader = file.take(limit + 1);
    let mut content = Vec::new();
    reader.read_to_end(&mut content).map_err(|_| FILE_ERROR)?;
    if reader.limit() == 0 {
        return Err(Failure::new(
            Problem::PrecheckInputTooLarge {
                limit_kib: u32::try_from(limit / 1024).expect("precheck limit fits in u32"),
            },
            if limit == MAX_BYTES {
                "The Precheck file exceeds the 1 MiB limit."
            } else {
                "A Precheck script input exceeds the 64 KiB limit."
            },
        ));
    }
    Ok(content)
}

/// Lowercase hex SHA-256 digest.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    digest(&SHA256, bytes)
        .as_ref()
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            write!(hex, "{byte:02x}").expect("writing to a String cannot fail");
            hex
        })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;

    use serde_json::json;

    use metheus_protocol::Problem;

    use super::{Definition, Failure, MAX_BYTES, observe_files, read_permit, script};

    async fn check(workspace: PathBuf, path: &str) -> Result<String, Failure> {
        let definition = Definition::FileSha256 {
            path: path.to_owned(),
            expected_sha256: None,
        };
        definition
            .validate()
            .map_err(|message| Failure::new(Problem::PrecheckDefinitionInvalid, message))?;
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
            check(workspace, "data/version.txt")
                .await
                .map_err(|error| error.message),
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
            check
                .observe_files(&workspace, &AtomicBool::new(true))
                .map_err(|error| error.message),
            Err("The Precheck stopped before completing its reads.")
        );
        let cancelled = AtomicBool::new(false);
        fs::write(&file, b"invalid JSON").unwrap();
        assert_eq!(
            check
                .observe_files(&workspace, &cancelled)
                .map_err(|error| error.message),
            Err("A Precheck input is not valid JSON.")
        );
        fs::OpenOptions::new()
            .write(true)
            .open(file)
            .unwrap()
            .set_len(script::MAX_INPUT_BYTES + 1)
            .unwrap();
        assert_eq!(
            check
                .observe_files(&workspace, &cancelled)
                .map_err(|error| error.message),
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
