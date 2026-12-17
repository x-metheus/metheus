//! Descriptor-relative access to files in the Agent Workspace.

use std::io;

use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::{Dir, File, OpenOptions};
use metheus_private_fs::{is_regular_file, open_dir};

pub fn validate(path: &str) -> Result<(), &'static str> {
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

/// Open a regular file at a canonical relative path without following symlinks or reparse points.
pub fn open_regular(directory: Dir, path: &str) -> io::Result<(File, &str)> {
    validate(path).map_err(|reason| io::Error::new(io::ErrorKind::InvalidInput, reason))?;
    let (directory, name) = open_parent(directory, path)?;
    if !is_regular_file(&directory.symlink_metadata(name)?) {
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
    if !is_regular_file(&file.metadata()?) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok((file, name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use metheus_private_fs::open_absolute_dir;

    #[test]
    fn regular_workspace_reads_require_canonical_relative_names() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = open_absolute_dir(&temp.path().canonicalize()?)?;
        dir.write("notes.txt", "Approved")?;
        dir.create_dir("reports")?;
        dir.write("reports/notes.txt", "Approved")?;
        for path in [
            "/notes.txt",
            "reports//notes.txt",
            "../notes.txt",
            "./notes.txt",
        ] {
            assert!(open_regular(dir.try_clone()?, path).is_err(), "{path}");
        }
        assert_eq!(open_regular(dir, "reports/notes.txt")?.1, "notes.txt");
        Ok(())
    }
}
