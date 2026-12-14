//! The X server can leave both names behind on abnormal termination. A missing or
//! unreadable PID is not evidence of death. Leave ambiguous entries alone.
use nix::{
    errno::Errno,
    libc::{O_NOFOLLOW, O_NONBLOCK},
    sys::signal::kill,
    unistd::{Pid, geteuid},
};
use std::{
    fs,
    io::{self, Read},
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    path::Path,
};

pub(super) fn clean_stale() {
    let Ok(entries) = fs::read_dir("/tmp") else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(number) = name
            .to_str()
            .and_then(|s| s.strip_prefix(".X"))
            .and_then(|s| s.strip_suffix("-lock"))
        else {
            continue;
        };
        if !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()) {
            let _ = clean(&entry.path(), number);
        }
    }
}

fn clean(path: &Path, number: &str) -> io::Result<()> {
    let lock = fs::File::options()
        .read(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(path)?;
    let metadata = lock.metadata()?;
    let owner = geteuid().as_raw();
    if !metadata.is_file() || metadata.uid() != owner || metadata.len() > 32 {
        return Ok(());
    }
    let mut contents = String::new();
    lock.take(33).read_to_string(&mut contents)?;
    let Ok(pid) = contents.trim().parse::<i32>() else {
        return Ok(());
    };
    if pid <= 0 || kill(Pid::from_raw(pid), None) != Err(Errno::ESRCH) {
        return Ok(());
    }
    // Another X server may already have replaced the stale lock.
    if fs::symlink_metadata(path)?.ino() != metadata.ino() {
        return Ok(());
    }
    let dir = Path::new("/tmp/.X11-unix");
    let socket = dir.join(format!("X{number}"));
    if dir.symlink_metadata().is_ok_and(|m| m.is_dir())
        && let Ok(m) = socket.symlink_metadata()
        && m.file_type().is_socket()
        && m.uid() == owner
    {
        fs::remove_file(socket)?;
    }
    fs::remove_file(path)
}
