use std::io;
use std::mem::MaybeUninit;
use std::num::NonZeroI32;
use std::os::unix::process::CommandExt as _;

use tokio::process::{Child, Command};
use tokio::signal::unix::{SignalKind, signal};

use super::{child_id, spawn_child};

pub(in crate::shell) fn command(script: &str) -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", script]);
    command
}

pub(in crate::shell) fn spawn(mut command: Command) -> io::Result<(Child, ProcessTree)> {
    // SAFETY: setsid is async-signal-safe and the closure touches no shared state.
    unsafe {
        command.as_std_mut().pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = spawn_child(command)?;
    let group = i32::try_from(child_id(&child)?)
        .ok()
        .and_then(NonZeroI32::new)
        .ok_or_else(|| io::Error::other("invalid shell process group ID"))?;
    Ok((child, ProcessTree(Some(group))))
}

pub(in crate::shell) async fn wait_for_exit(child: &mut Child) -> io::Result<()> {
    let pid = child_id(child)?;
    // Subscribe before the first status check so an early exit cannot be missed.
    let mut exit_signal = signal(SignalKind::child())?;
    while !has_exited(pid)? {
        exit_signal
            .recv()
            .await
            .ok_or_else(|| io::Error::other("shell exit signal listener closed"))?;
    }
    Ok(())
}

fn has_exited(pid: u32) -> io::Result<bool> {
    // Keep the leader unreaped while we might still signal its group. This keeps
    // the process ID from being reused after the leader exits.
    loop {
        let mut info = MaybeUninit::<libc::siginfo_t>::zeroed();
        // SAFETY: info points to a writable siginfo_t and pid identifies our child.
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                pid,
                info.as_mut_ptr(),
                libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
            )
        };
        if result == -1 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        // SAFETY: the buffer was zero-initialized and waitid succeeded.
        return Ok(unsafe { info.assume_init() }.si_signo != 0);
    }
}

pub(in crate::shell) struct ProcessTree(Option<NonZeroI32>);

impl ProcessTree {
    pub(in crate::shell) fn stop(&mut self) -> io::Result<()> {
        let Some(group) = self.0 else {
            return Ok(());
        };
        // SAFETY: the negative group ID targets the session leader's process group.
        if unsafe { libc::kill(-group.get(), libc::SIGKILL) } == -1 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error);
            }
        }
        self.0 = None;
        Ok(())
    }

    pub(in crate::shell) fn finish(mut self) {
        // Jobs that redirect both output streams can outlive an ordinary successful call.
        self.0 = None;
    }
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
