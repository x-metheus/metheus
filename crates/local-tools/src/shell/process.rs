use std::io;

use tokio::process::{Child, Command};

#[cfg(any(test, windows))]
mod powershell;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub(super) use unix::{command, spawn, wait_for_exit};
#[cfg(windows)]
pub(super) use windows::{command, spawn, wait_for_exit};

fn child_id(child: &Child) -> io::Result<u32> {
    child
        .id()
        .ok_or_else(|| io::Error::other("missing child process ID"))
}

fn spawn_child(mut command: Command) -> io::Result<Child> {
    command.kill_on_drop(true).spawn()
}
