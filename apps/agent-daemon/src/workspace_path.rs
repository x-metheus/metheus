//! Workspace paths shared by model-free Prechecks and file Triggers.

use std::io;
use std::path::Path;

use cap_fs_ext::DirExt;
use cap_std::ambient_authority;
use cap_std::fs::Dir;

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

pub(crate) fn open_workspace(workspace: &Path) -> io::Result<Dir> {
    let root = workspace
        .ancestors()
        .last()
        .filter(|root| workspace.is_absolute() && root.has_root())
        .ok_or(io::ErrorKind::InvalidInput)?;
    let mut directory = Dir::open_ambient_dir(root, ambient_authority())?;
    for part in workspace
        .strip_prefix(root)
        .expect("workspace ancestor")
        .components()
    {
        // The operator resolved this location at startup. Refuse replacement symlinks.
        directory = directory.open_dir_nofollow(part.as_os_str())?;
    }
    Ok(directory)
}

pub(crate) fn open_parent(mut directory: Dir, path: &str) -> io::Result<(Dir, &str)> {
    let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
    for part in parent.split('/').filter(|part| !part.is_empty()) {
        directory = directory.open_dir_nofollow(part)?;
    }
    Ok((directory, name))
}
