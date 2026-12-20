//! Descriptor-relative access to files in the Agent Workspace.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::{Dir, File, OpenOptions};
use metheus_private_fs::{create_private_dir_at, is_regular_file, open_absolute_dir, open_dir};
use uuid::Uuid;

const BOTS: &str = "bots";
const DOWNLOADS: &str = "Downloads";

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

/// Create and return the stable per-Bot Workspace and download directories.
///
/// Both directories are children of the one Agent Workspace. The directory
/// handles are opened without following aliases before any missing child is
/// created.
///
/// # Errors
///
/// Returns an error when the Workspace is unavailable, aliased, or cannot be
/// updated.
pub fn prepare_bot_directories(root: &Path, bot: Uuid) -> io::Result<(PathBuf, PathBuf)> {
    let root_dir = open_absolute_dir(root)?;
    let bots = create_private_dir_at(&root_dir, OsStr::new(BOTS))?;
    let downloads = create_private_dir_at(&root_dir, OsStr::new(DOWNLOADS))?;
    let name = bot.to_string();
    create_private_dir_at(&bots, OsStr::new(&name))?;
    create_private_dir_at(&downloads, OsStr::new(&name))?;
    Ok((root.join(BOTS).join(&name), root.join(DOWNLOADS).join(name)))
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
    fn each_bot_has_stable_workspace_and_download_directories() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let bot = Uuid::from_u128(7);
        let expected_workspace = root.join("bots").join(bot.to_string());
        let expected_downloads = root.join("Downloads").join(bot.to_string());

        assert_eq!(
            prepare_bot_directories(&root, bot)?,
            (expected_workspace.clone(), expected_downloads.clone())
        );
        assert!(expected_workspace.is_dir());
        assert!(expected_downloads.is_dir());
        assert_eq!(prepare_bot_directories(&root, bot)?.0, expected_workspace);

        Ok(())
    }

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
