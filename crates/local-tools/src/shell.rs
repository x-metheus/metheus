mod output;
mod process;

use std::ffi::OsString;
use std::fmt;
use std::future::{Future, pending, ready};
use std::io;
use std::path::PathBuf;
use std::pin::pin;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;

use metheus_credential_redaction::PROVIDER_CREDENTIAL_ENV;
use tokio::time;

use output::{Capture, OutputSettings};

// A job can inherit the pipes after the shell exits. Bound the wait for EOF.
const DRAIN_GRACE: Duration = Duration::from_millis(500);

/// Runs commands in the local machine's native shell with caller-owned working-directory policy.
///
/// By default an omitted timeout waits for the shell to exit, the returned
/// excerpt keeps up to 2,000 lines or 50 KiB, and live output and spill are off.
#[derive(Clone, Default)]
pub struct Shell {
    timeout_ceiling: Option<Duration>,
    excluded_env: Vec<OsString>,
    extra_env: Vec<(OsString, OsString)>,
    output: OutputSettings,
}

impl fmt::Debug for Shell {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Shell").finish_non_exhaustive()
    }
}

/// A shell command and its per-call launch settings.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShellArgs {
    /// Script passed to the native shell.
    pub command: String,
    /// Working directory already resolved and authorized by the caller.
    pub cwd: Option<PathBuf>,
    /// Requested timeout in seconds. Omission uses the shell's timeout ceiling if configured.
    pub timeout_secs: Option<u64>,
}

impl ShellArgs {
    /// Runs the command with the caller's working directory and timeout defaults.
    #[must_use]
    pub fn new(command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            cwd: None,
            timeout_secs: None,
        }
    }
}

/// How a native shell command ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShellExit {
    /// The shell returned an exit code, including nonzero codes.
    Exited(i32),
    /// The operating system reported a terminating signal.
    Signaled(i32),
    /// The command exceeded its effective timeout.
    TimedOut,
    /// The caller requested cancellation.
    Cancelled,
    /// The operating system supplied neither an exit code nor a signal.
    MissingExitStatus,
}

impl From<ExitStatus> for ShellExit {
    fn from(status: ExitStatus) -> Self {
        if let Some(code) = status.code() {
            return Self::Exited(code);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;

            if let Some(signal) = status.signal() {
                return Self::Signaled(signal);
            }
        }
        Self::MissingExitStatus
    }
}

/// Captured shell output and its structured outcome.
#[derive(Debug, Eq, PartialEq)]
pub struct ShellRun {
    /// Captured text from stdout and stderr in observed line order, without a status footer.
    pub output: String,
    /// How the shell ended.
    pub status: ShellExit,
    /// What was omitted from the captured output, if anything.
    pub truncation: Option<ShellTruncation>,
}

/// Source of a line emitted by the native shell.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShellStream {
    /// The child process's standard output.
    Stdout,
    /// The child process's standard error.
    Stderr,
}

/// Bounds on the returned excerpt, applied to filtered lines.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShellOutputLimit {
    /// Maximum number of complete lines returned.
    pub lines: usize,
    /// Maximum number of UTF-8 bytes returned, including line endings.
    pub bytes: usize,
}

impl Default for ShellOutputLimit {
    fn default() -> Self {
        Self {
            lines: 2_000,
            bytes: 50 * 1024,
        }
    }
}

/// Describes captured output absent from the returned excerpt.
#[derive(Debug, Eq, PartialEq)]
pub struct ShellTruncation {
    /// Number of observed lines excluded, including oversized lines.
    pub omitted_lines: usize,
    /// Number of raw lines suppressed in full because they exceeded the capture bound.
    pub oversized_lines: usize,
    /// Whether a pipe remained open past the shutdown grace, making the count a lower bound.
    pub incomplete: bool,
    /// Whether the filtered lines were saved to disk.
    pub spill: ShellSpill,
}

/// Result of spilling filtered output once an excerpt exceeds its configured limit.
#[derive(Debug, Eq, PartialEq)]
pub enum ShellSpill {
    /// No spill was requested or the excerpt fit within its configured limit.
    Disabled,
    /// The path to the file containing the filtered lines, including those cut from the excerpt.
    Saved(PathBuf),
    /// An I/O failure prevented saving the file.
    Failed(io::ErrorKind),
}

/// Failure to start or observe a native shell command.
#[derive(Debug, thiserror::Error)]
pub enum ShellError {
    /// A requested timeout must be greater than zero.
    #[error("timeout_secs must be at least 1")]
    InvalidTimeout,
    /// The operating system could not start the native shell.
    #[error("could not start the native shell: {0}")]
    Spawn(#[source] io::Error),
    /// Waiting for the shell's exit failed.
    #[error("could not wait for the native shell: {0}")]
    Wait(#[source] io::Error),
    /// Reading stdout or stderr failed.
    #[error("could not read native shell output: {0}")]
    Read(#[source] io::Error),
    /// Stopping the process group or job failed.
    #[error("could not stop the shell process tree: {0}")]
    Stop(#[source] io::Error),
}

impl Shell {
    /// Uses `ceiling` for omitted timeouts and clamps larger requests to it.
    #[must_use]
    pub fn with_timeout_ceiling(mut self, ceiling: Duration) -> Self {
        self.timeout_ceiling = Some(ceiling);
        self
    }

    /// Removes caller-specific variables in addition to the default provider credential variables.
    #[must_use]
    pub fn without_env(mut self, names: impl IntoIterator<Item = impl Into<OsString>>) -> Self {
        self.excluded_env.extend(names.into_iter().map(Into::into));
        self
    }

    /// Adds a variable to the child environment. Exclusions take precedence over additions.
    #[must_use]
    pub fn with_env(mut self, name: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.extra_env.push((name.into(), value.into()));
        self
    }

    /// Filters each complete line before it reaches live output, disk, or the excerpt.
    ///
    /// Lines include a final newline. An empty return value suppresses the line.
    #[must_use]
    pub fn with_line_filter(
        mut self,
        filter: impl Fn(&str) -> String + Send + Sync + 'static,
    ) -> Self {
        self.output.filter = Some(Arc::new(filter));
        self
    }

    /// Reports each filtered line as it arrives. The callback runs inline and should return promptly.
    #[must_use]
    pub fn with_live_output(
        mut self,
        live: impl Fn(ShellStream, &str) + Send + Sync + 'static,
    ) -> Self {
        self.output.live = Some(Arc::new(live));
        self
    }

    /// Saves filtered lines to a new private file in `directory` if they exceed the excerpt limit.
    #[must_use]
    pub fn with_spill_directory(mut self, directory: impl Into<PathBuf>) -> Self {
        self.output.spill_directory = Some(directory.into());
        self
    }

    /// Disables live callbacks and spill files while retaining the filter and returned excerpt.
    #[must_use]
    pub fn without_external_output(mut self) -> Self {
        self.output.live = None;
        self.output.spill_directory = None;
        self
    }

    /// Sets the excerpt limit. With `None`, all filtered lines are returned.
    ///
    /// Raw lines exceeding 1 MiB are omitted in full to bound memory without exposing fragments.
    #[must_use]
    pub fn with_output_limit(mut self, limit: Option<ShellOutputLimit>) -> Self {
        self.output.limit = limit;
        self
    }

    /// Runs a command with empty stdin on a Tokio runtime with I/O and time enabled.
    ///
    /// Dropping the future requests immediate termination of the shell's process tree.
    ///
    /// # Errors
    ///
    /// Returns a [`ShellError`] if the timeout is zero or the process cannot be run.
    pub async fn run(&self, args: ShellArgs) -> Result<ShellRun, ShellError> {
        self.run_until(args, pending()).await
    }

    /// Runs a command until it exits, times out, or `cancel` resolves.
    ///
    /// The command runs on a Tokio runtime with I/O and time enabled. Cancellation
    /// stops the shell and its Unix process group or Windows job. The result includes
    /// the output observed while stopping. Dropping the future also stops the tree.
    ///
    /// # Errors
    ///
    /// Returns a [`ShellError`] if the timeout is zero or the process cannot be run.
    pub async fn run_until(
        &self,
        args: ShellArgs,
        cancel: impl Future<Output = ()> + Send,
    ) -> Result<ShellRun, ShellError> {
        let limit = match (
            args.timeout_secs.map(Duration::from_secs),
            self.timeout_ceiling,
        ) {
            (Some(timeout), _) if timeout.is_zero() => return Err(ShellError::InvalidTimeout),
            (Some(timeout), Some(ceiling)) => Some(timeout.min(ceiling)),
            (timeout, ceiling) => timeout.or(ceiling),
        };
        let mut cancel = pin!(cancel);
        tokio::select! {
            biased;
            () = &mut cancel => return Ok(ShellRun {
                output: String::new(),
                status: ShellExit::Cancelled,
                truncation: None,
            }),
            () = ready(()) => {}
        }

        let mut command = process::command(&args.command);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (name, value) in &self.extra_env {
            command.env(name, value);
        }
        for name in PROVIDER_CREDENTIAL_ENV {
            command.env_remove(name);
        }
        for name in &self.excluded_env {
            command.env_remove(name);
        }
        if let Some(cwd) = &args.cwd {
            command.current_dir(cwd);
        }
        let (mut child, mut tree) = process::spawn(command).map_err(ShellError::Spawn)?;
        let stdout = child
            .stdout
            .take()
            .expect("stdout was configured as a pipe");
        let stderr = child
            .stderr
            .take()
            .expect("stderr was configured as a pipe");
        let mut output = Capture::new(&self.output);
        let mut incomplete = false;
        let stopped = {
            let mut capture = pin!(output.read(stdout, stderr));
            let mut captured = false;
            let mut stopped = tokio::select! {
                biased;
                status = process::wait_for_exit(&mut child) => { status.map_err(ShellError::Wait)?; None }
                () = &mut cancel => Some(ShellExit::Cancelled),
                () = wait_for_timeout(limit) => Some(ShellExit::TimedOut),
                error = async {
                    if let Err(error) = capture.as_mut().await {
                        return error;
                    }
                    captured = true;
                    pending().await
                } => return Err(error),
            };
            if stopped.is_none() && !captured {
                tokio::select! {
                    biased;
                    () = &mut cancel => stopped = Some(ShellExit::Cancelled),
                    drained = time::timeout(DRAIN_GRACE, capture.as_mut()) => {
                        if let Ok(result) = drained {
                            result?;
                            captured = true;
                        }
                    }
                }
            }
            if stopped.is_some() || !captured {
                tree.stop().map_err(ShellError::Stop)?;
                if !captured {
                    match time::timeout(DRAIN_GRACE, capture).await {
                        Ok(result) => result?,
                        Err(_) => incomplete = true,
                    }
                }
            }
            stopped
        };
        tree.finish();
        let exit = child.wait().await.map_err(ShellError::Wait)?;
        let status = stopped.unwrap_or_else(|| exit.into());
        let (output, truncation) = output.finish(incomplete).await;
        Ok(ShellRun {
            output,
            status,
            truncation,
        })
    }
}

async fn wait_for_timeout(limit: Option<Duration>) {
    match limit {
        Some(timeout) => time::sleep(timeout).await,
        None => pending().await,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::process::ExitStatusExt as _;

    use super::{ExitStatus, ShellExit};

    #[test]
    fn classifies_status_without_an_exit_code_or_terminating_signal() {
        let stopped = ExitStatus::from_raw((libc::SIGSTOP << 8) | 0x7f);
        assert_eq!(ShellExit::from(stopped), ShellExit::MissingExitStatus);
    }
}
