use std::sync::{Arc, Mutex};
use std::time::Duration;

use metheus_local_tools::{
    Scrubber, Shell, ShellArgs, ShellError, ShellExit, ShellOutputLimit, ShellSpill, ShellStream,
};
use tokio::sync::oneshot;

#[tokio::test]
async fn reports_nonzero_exit_with_both_output_streams() {
    let args = ShellArgs::new(if cfg!(windows) {
        "Write-Progress -Activity 'Test' -Status 'Running'; [Console]::WriteLine('stdout'); [Console]::Error.WriteLine('stderr'); exit 7"
    } else {
        "printf 'stdout\\n'; printf 'stderr\\n' >&2; exit 7"
    });

    let result = Shell::default().run(args).await.unwrap();

    assert_eq!(result.status, ShellExit::Exited(7));
    let mut lines: Vec<_> = result.output.lines().collect();
    lines.sort_unstable();
    assert_eq!(lines, ["stderr", "stdout"]);
    assert_eq!(result.truncation, None);
}

#[tokio::test]
async fn ceiling_applies_to_omitted_and_longer_timeouts() {
    let shell = Shell::default().with_timeout_ceiling(Duration::from_millis(50));
    for timeout_secs in [None, Some(120)] {
        let mut args = ShellArgs::new(if cfg!(windows) {
            "Start-Sleep 30"
        } else {
            "sleep 30"
        });
        args.timeout_secs = timeout_secs;
        let result = tokio::time::timeout(Duration::from_secs(5), shell.run(args))
            .await
            .expect("the shell must enforce its own ceiling")
            .unwrap();
        assert_eq!(result.status, ShellExit::TimedOut);
    }
}

#[tokio::test]
async fn rejects_a_zero_timeout_and_classifies_launch_errors() {
    let mut args = ShellArgs::new("exit 0");
    args.timeout_secs = Some(0);
    assert!(matches!(
        Shell::default().run(args).await,
        Err(ShellError::InvalidTimeout)
    ));

    let directory = tempfile::tempdir().unwrap();
    let mut args = ShellArgs::new("exit 0");
    args.cwd = Some(directory.path().join("missing"));
    assert!(matches!(
        Shell::default().run(args).await,
        Err(ShellError::Spawn(_))
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn reports_the_signal_that_terminated_the_shell() {
    let run = Shell::default()
        .run(ShellArgs::new("kill -TERM $$"))
        .await
        .unwrap();
    assert_eq!(run.status, ShellExit::Signaled(libc::SIGTERM));
}

#[tokio::test]
async fn skips_launch_when_already_cancelled() {
    let directory = tempfile::tempdir().unwrap();
    let mut args = ShellArgs::new("exit 0");
    args.cwd = Some(directory.path().join("missing"));
    let run = Shell::default()
        .run_until(args, std::future::ready(()))
        .await
        .unwrap();
    assert_eq!(run.status, ShellExit::Cancelled);
}

#[tokio::test]
async fn excludes_inherited_credentials_and_adds_approved_environment() {
    const CHILD: &str = "METHEUS_SHELL_ENV_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "excludes_inherited_credentials_and_adds_approved_environment",
            ])
            .env(CHILD, "1")
            .env("OPENAI_API_KEY", "inherited-provider-key")
            .env("METHEUS_TEST_HOST_TOKEN", "inherited-host-token")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        return;
    }

    assert!(std::env::var_os("OPENAI_API_KEY").is_some());
    assert!(std::env::var_os("METHEUS_TEST_HOST_TOKEN").is_some());
    let shell = Shell::default().without_env(["METHEUS_TEST_HOST_TOKEN"]);
    let command = if cfg!(windows) {
        "if (Test-Path Env:OPENAI_API_KEY) { exit 1 }; if (Test-Path Env:METHEUS_TEST_HOST_TOKEN) { exit 2 }; [Console]::WriteLine([string]$env:METHEUS_TEST_ATTACHMENT)"
    } else {
        "test -z \"${OPENAI_API_KEY+x}\" || exit 1; test -z \"${METHEUS_TEST_HOST_TOKEN+x}\" || exit 2; printf '%s\\n' \"$METHEUS_TEST_ATTACHMENT\""
    };
    let ordinary = shell.run(ShellArgs::new(command)).await.unwrap();
    assert_eq!(ordinary.status, ShellExit::Exited(0));
    assert_eq!(ordinary.output, "\n");

    let with_attachment = shell
        .with_env("OPENAI_API_KEY", "excluded even when supplied")
        .with_env("METHEUS_TEST_HOST_TOKEN", "also excluded")
        .with_env("METHEUS_TEST_ATTACHMENT", "approved path")
        .run(ShellArgs::new(command))
        .await
        .unwrap();
    assert_eq!(with_attachment.status, ShellExit::Exited(0));
    assert_eq!(with_attachment.output, "approved path\n");
}

#[tokio::test]
async fn scrubs_complete_lines_before_live_output_spill_and_truncation() {
    let directory = tempfile::tempdir().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let live = Arc::clone(&seen);
    let scrubber = Scrubber::new([String::from("credential-value").into()]);
    let shell = Shell::default()
        .with_line_filter(move |line| scrubber.redact(line))
        .with_live_output(move |stream, line| live.lock().unwrap().push((stream, line.to_owned())))
        .with_spill_directory(directory.path())
        .with_output_limit(Some(ShellOutputLimit {
            lines: 2,
            bytes: 32,
        }));
    let command = if cfg!(windows) {
        "[Console]::Error.Write('credential-'); [Console]::Error.WriteLine('value'); [Console]::Error.WriteLine('middle'); [Console]::Error.Write('credential-value')"
    } else {
        "{ printf 'credential-'; printf 'value\\nmiddle\\ncredential-value'; } >&2"
    };

    let run = shell.run(ShellArgs::new(command)).await.unwrap();

    assert_eq!(run.output, "[redacted]\n[redacted]\n");
    let truncated = run.truncation.unwrap();
    assert_eq!(truncated.omitted_lines, 1);
    let ShellSpill::Saved(path) = truncated.spill else {
        panic!("expected a spill file")
    };
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        "[redacted]\nmiddle\n[redacted]\n"
    );
    assert_eq!(
        *seen.lock().unwrap(),
        [
            (ShellStream::Stderr, "[redacted]\n".to_owned()),
            (ShellStream::Stderr, "middle\n".to_owned()),
            (ShellStream::Stderr, "[redacted]\n".to_owned()),
        ]
    );

    let private = shell
        .without_external_output()
        .run(ShellArgs::new(command))
        .await
        .unwrap();
    assert_eq!(private.output, run.output);
    assert_eq!(private.truncation.unwrap().spill, ShellSpill::Disabled);
    assert_eq!(seen.lock().unwrap().len(), 3);
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
}

#[tokio::test]
async fn oversized_lines_are_suppressed_without_emitting_credential_fragments() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let live = Arc::clone(&seen);
    let shell = Shell::default()
        .with_line_filter(|line| line.replace("credential-value", "[redacted]"))
        .with_live_output(move |_, line| live.lock().unwrap().push(line.to_owned()))
        .with_output_limit(None);
    let args = ShellArgs::new(if cfg!(windows) {
        "[Console]::Write('x' * 1048572); [Console]::WriteLine('credential-value'); [Console]::WriteLine('safe')"
    } else {
        "head -c 1048572 /dev/zero | tr '\\000' x; printf 'credential-value\\nsafe\\n'"
    });

    let run = shell.run(args).await.unwrap();

    assert_eq!(run.status, ShellExit::Exited(0));
    assert_eq!(run.output, "safe\n");
    assert_eq!(*seen.lock().unwrap(), ["safe\n"]);
    let cut = run.truncation.unwrap();
    assert_eq!(cut.omitted_lines, 1);
    assert_eq!(cut.oversized_lines, 1);
}

#[tokio::test]
async fn cancellation_stops_descendants() {
    let (shell, args, descendant) = background_child();
    let (cancel, cancelled) = oneshot::channel();
    let run = tokio::spawn(async move {
        shell
            .run_until(args, async {
                let _ = cancelled.await;
            })
            .await
    });
    let pid = descendant_pid(descendant).await;
    cancel.send(()).unwrap();

    let result = tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    assert_eq!(result.status, ShellExit::Cancelled);
    assert_eq!(result.output.trim(), pid.to_string());
    assert_descendant_stopped(pid).await;
}

#[tokio::test]
async fn aborting_the_run_future_stops_descendants() {
    let (shell, args, descendant) = background_child();
    let run = tokio::spawn(async move { shell.run(args).await });
    let pid = descendant_pid(descendant).await;

    run.abort();
    assert!(run.await.unwrap_err().is_cancelled());
    assert_descendant_stopped(pid).await;
}

fn background_child() -> (Shell, ShellArgs, oneshot::Receiver<u32>) {
    let (send, receive) = oneshot::channel();
    let send = Mutex::new(Some(send));
    let shell = Shell::default().with_live_output(move |stream, line| {
        if stream == ShellStream::Stdout
            && let Ok(pid) = line.trim().parse()
            && let Some(send) = send.lock().unwrap().take()
        {
            let _ = send.send(pid);
        }
    });
    let args = ShellArgs::new(if cfg!(windows) {
        "$child = Start-Process -FilePath (Join-Path $PSHOME 'powershell.exe') -ArgumentList '-NoProfile -NonInteractive -Command Start-Sleep -Seconds 30' -WindowStyle Hidden -PassThru; [Console]::WriteLine($child.Id); Wait-Process -Id $child.Id"
    } else {
        "sleep 30 & child=$!; printf '%s\\n' \"$child\"; wait \"$child\""
    });
    (shell, args, receive)
}

async fn descendant_pid(descendant: oneshot::Receiver<u32>) -> u32 {
    tokio::time::timeout(Duration::from_secs(5), descendant)
        .await
        .expect("the shell should report its descendant while running")
        .expect("the live callback should receive a descendant PID")
}

async fn assert_descendant_stopped(pid: u32) {
    let probe = if cfg!(windows) {
        format!("if (Get-Process -Id {pid} -ErrorAction SilentlyContinue) {{ exit 1 }}; exit 0")
    } else {
        // A process killed together with its parent can briefly remain a zombie.
        format!("case \"$(ps -o stat= -p {pid})\" in ''|*Z*) exit 0;; *) exit 1;; esac")
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let run = Shell::default().run(ShellArgs::new(&probe)).await.unwrap();
            if run.status == ShellExit::Exited(0) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the descendant should stop with its shell");
}
