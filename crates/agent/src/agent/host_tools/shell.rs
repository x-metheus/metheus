use crate::agent::execution::{self, parameters};
use crate::agent::host_approval::HostCall;
use metheus_local_tools::{ShellArgs, ShellError, ShellExit, ShellRun, ShellSpill};
use metheus_protocol::operation::{self, Operation};
use rig_core::completion::ToolAnnotations;
use rig_core::tool::{
    ExitStatus, KeptEnd, OutputCut, Tool, ToolContext, ToolExecutionError, ToolOutput, args_schema,
};
use rig_harness::prelude::{CallPlace, PerCallTool};
use serde_json::Value;

use super::credentials::{Args, DESCRIPTION};
use crate::agent::activity_status::WithPurpose;
use crate::agent::host_approval::{authorize_shell, failed_settlement};
use crate::agent::tool_errors::dispatch_error;
use metheus_daemon_core::host_tools::{SHELL, WorkspaceShell, shell};
use metheus_daemon_core::store::recovery::dispatch::Settlement;

pub(super) fn workspace_shell(
    args: operation::ShellArgs,
) -> Result<WorkspaceShell, ToolExecutionError> {
    WorkspaceShell::new(ShellArgs {
        command: args.command,
        cwd: args.cwd.map(Into::into),
        timeout_secs: args.timeout_secs,
    })
    .map_err(|error| ToolExecutionError::invalid_args(error.to_string()))
}

#[derive(Clone, Default)]
pub(super) struct Shell(Option<CallPlace>);

impl PerCallTool for Shell {
    const LIVE: bool = true;

    fn at(&self, place: CallPlace) -> Self {
        Self(Some(place))
    }
}

impl Tool for Shell {
    const NAME: &'static str = SHELL;
    type Args = WithPurpose<execution::Args<Args>>;
    type Output = ToolOutput;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        let interpreter = if cfg!(windows) {
            "Windows PowerShell"
        } else {
            "`sh -c`"
        };
        format!(
            "Run a command on the selected target. The host uses {interpreter} in the Agent Workspace. Each call uses a fresh shell \
             with empty stdin and waits until the command exits unless `timeout_secs` is set. \
             Returns interleaved stdout and stderr and the exit status. Long output keeps the \
             beginning and end. Do not assume a git repository. {DESCRIPTION}"
        )
    }

    fn parameters(&self) -> Value {
        parameters(args_schema::<WithPurpose<Args>>())
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default().with_title("Shell")
    }

    async fn call(
        &self,
        context: &mut ToolContext,
        args: Self::Args,
    ) -> Result<ToolOutput, ToolExecutionError> {
        let args = args.operation;
        let Args {
            command,
            cwd,
            timeout_secs,
            credentials,
        } = args.operation;
        let operation = Operation::Shell(operation::ShellArgs {
            command,
            cwd,
            timeout_secs,
        });
        execution::run(
            context,
            self.0.as_ref(),
            &args.target,
            operation,
            credentials,
        )
        .await
    }
}

pub(in crate::agent) async fn run_shell(
    host: &HostCall<'_>,
    context: &mut ToolContext,
    args: operation::ShellArgs,
) -> Result<String, ToolExecutionError> {
    let place = host.place;
    let command = workspace_shell(args)?;
    if place.overlaid {
        return Err(ToolExecutionError::refused(
            "This shell call requires Daemon-host approval.",
        ));
    }
    let (reservation, cwd) = authorize_shell(host, &command).await?;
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
    let timeout_secs = command.args().timeout_secs;
    let result = shell
        .run(command.into_args(cwd))
        .await
        .map_err(shell_error)
        .and_then(|run| publish(context, run, timeout_secs));
    reservation
        .settle(settlement(context, &result))
        .await
        .map_err(|error| dispatch_error(&error))?;
    result
}

pub(super) fn settlement(
    context: &ToolContext,
    result: &Result<String, ToolExecutionError>,
) -> Settlement {
    match result {
        Ok(_)
            if matches!(
                context.result::<ExitStatus>(),
                Ok(Some(ExitStatus::Exited(_)))
            ) =>
        {
            Settlement::Completed
        }
        Err(error) => failed_settlement(error),
        Ok(_) => Settlement::Unknown,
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
