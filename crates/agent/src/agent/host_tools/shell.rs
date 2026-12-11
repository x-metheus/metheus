use std::path::Path;

use metheus_local_tools::{ShellArgs, ShellError, ShellExit, ShellRun, ShellSpill};
use rig_core::completion::ToolAnnotations;
use rig_core::tool::{
    ExitStatus, KeptEnd, OutputCut, Tool, ToolContext, ToolExecutionError, args_schema,
};
use rig_harness::prelude::{CallPlace, PerCallTool};
use serde_json::Value;

use super::credentials::{Args, DESCRIPTION};
use super::resolve;
use metheus_daemon_core::host_tools::{SHELL, shell};

#[derive(Clone, Default)]
pub(super) struct HostShell(Option<CallPlace>);

impl PerCallTool for HostShell {
    const LIVE: bool = true;

    fn at(&self, place: CallPlace) -> Self {
        Self(Some(place))
    }
}

impl Tool for HostShell {
    const NAME: &'static str = SHELL;
    type Args = Args;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        let interpreter = if cfg!(windows) {
            "Windows PowerShell"
        } else {
            "`sh -c`"
        };
        format!(
            "Run a command with {interpreter} in the Agent Workspace. Each call uses a fresh shell \
             with empty stdin and waits until the command exits unless `timeout_secs` is set. \
             Returns interleaved stdout and stderr and the exit status. Long output keeps the \
             beginning and end. Do not assume a git repository. {DESCRIPTION}"
        )
    }

    fn parameters(&self) -> Value {
        args_schema::<Args>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default().with_title("Shell")
    }

    async fn call(
        &self,
        context: &mut ToolContext,
        args: Args,
    ) -> Result<String, ToolExecutionError> {
        let place = self.0.as_ref().ok_or_else(|| {
            ToolExecutionError::refused("Daemon-host shell requires an Agent Workspace.")
        })?;
        if place.overlaid || !args.credentials.is_empty() {
            return Err(ToolExecutionError::refused(
                "This shell call requires Daemon-host approval.",
            ));
        }
        let cwd = resolve(place, Path::new(args.cwd.as_deref().unwrap_or(".")))?;
        let mut shell = shell();
        if let Some(filter) = place.filter.clone() {
            shell = shell.with_line_filter(move |line| filter.apply(line));
        }
        if let Some(live) = place.live.clone() {
            shell = shell.with_live_output(move |_, line| live.line(line));
        }
        if let Some(spill) = &place.spill {
            shell = shell.with_spill_directory(&spill.0);
        }
        let timeout_secs = args.timeout_secs;
        let run = shell
            .run(ShellArgs {
                command: args.command,
                cwd: Some(cwd),
                timeout_secs,
            })
            .await
            .map_err(shell_error)?;
        publish(context, run, timeout_secs)
    }
}

pub(super) fn shell_error(error: ShellError) -> ToolExecutionError {
    match error {
        ShellError::InvalidTimeout => ToolExecutionError::invalid_args(error.to_string()),
        ShellError::Spawn(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            ToolExecutionError::permission_denied(error.to_string())
        }
        _ => ToolExecutionError::other(error.to_string()),
    }
}

pub(super) fn publish(
    context: &mut ToolContext,
    run: ShellRun,
    timeout_secs: Option<u64>,
) -> Result<String, ToolExecutionError> {
    let (status, footer) = match run.status {
        ShellExit::Exited(code) => (ExitStatus::Exited(code), format!("[exit code {code}]")),
        ShellExit::Signaled(signal) => {
            (ExitStatus::Signaled, format!("[killed by signal {signal}]"))
        }
        ShellExit::TimedOut => (
            ExitStatus::TimedOut,
            format!(
                "[timed out after {}s and stopped]",
                timeout_secs.unwrap_or_default()
            ),
        ),
        ShellExit::Cancelled => (ExitStatus::Killed, "[killed by cancellation]".into()),
        ShellExit::MissingExitStatus => {
            (ExitStatus::Signaled, "[killed by an unknown cause]".into())
        }
    };
    context.insert_result(status)?;
    let mut output = run.output;
    if !output.is_empty() && !output.ends_with('\n') {
        output.push('\n');
    }
    if let Some(cut) = run.truncation {
        let spill = match cut.spill {
            ShellSpill::Saved(path) => Some(path.display().to_string()),
            _ => None,
        };
        let kept_lines = output.lines().count();
        context.insert_result(OutputCut {
            kept: KeptEnd::Ends,
            kept_lines,
            total_lines: kept_lines.saturating_add(cut.omitted_lines),
            spill: spill.clone(),
        })?;
        if cut.omitted_lines > 0 {
            output.push_str(&format!("[{} output lines omitted", cut.omitted_lines));
            if let Some(path) = spill {
                output.push_str(&format!("; output saved to {path}"));
            }
            output.push_str("]\n");
        }
        if cut.incomplete {
            output.push_str("[shell output did not close before the drain deadline]\n");
        }
    }
    // The last line is consumed by tool observability, including nonzero exit codes.
    output.push_str(&footer);
    Ok(output)
}
