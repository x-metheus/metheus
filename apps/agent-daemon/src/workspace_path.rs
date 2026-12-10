//! Descriptor-relative access to files in the Agent Workspace.

use std::io;

use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::{Dir, File, OpenOptions};
use metheus_private_fs::open_dir;

pub(crate) fn validate(path: &str) -> Result<(), &'static str> {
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

pub(crate) fn open_parent(mut directory: Dir, path: &str) -> io::Result<(Dir, &str)> {
    let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
    for part in parent.split('/').filter(|part| !part.is_empty()) {
        directory = open_dir(&directory, part.as_ref())?;
    }
    Ok((directory, name))
}

/// Open a regular file at a validated path without following directory or file symlinks.
pub(crate) fn open_regular(directory: Dir, path: &str) -> io::Result<(File, &str)> {
    let (directory, name) = open_parent(directory, path)?;
    if !directory.symlink_metadata(name)?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        // A file replaced by a FIFO between metadata and open must never block the worker.
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = directory.open_with(name, &options)?;
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok((file, name))
}
