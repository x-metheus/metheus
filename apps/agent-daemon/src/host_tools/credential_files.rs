//! Private, process-owned files for approved daemon-host shell calls.

use std::fs::OpenOptions;
use std::io::{self, Read as _, Seek as _, Write as _};
use std::path::{Path, PathBuf};

use cap_fs_ext::{DirExt, FollowSymlinks, MetadataExt, OpenOptionsFollowExt};
use cap_std::fs::Dir;
use metheus_daemon_instance::LockedDaemonHome;
use rig_harness::prelude::Resource;
use tempfile::{Builder, TempDir};

use crate::workspace_path::open_workspace;

const EXECUTION_PREFIX: &str = "execution-";
const FIELD_PREFIX: &str = "field-";
// Bound crash cleanup even if an approved command modified its attachment files.
const MAX_SWEEP_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Clone, Resource)]
pub(crate) struct CredentialFiles(PathBuf);

impl CredentialFiles {
    pub(crate) fn prepare(
        home: &LockedDaemonHome,
        workspace: &Path,
        host_tools_enabled: bool,
    ) -> io::Result<Option<Self>> {
        let home_path = home.database();
        let home_path = home_path
            .parent()
            .expect("database is inside Daemon Home")
            .canonicalize()?;
        let cache = home_path.join("cache");
        // cache_dir sets permissions on existing directories, so reject aliases first.
        match open_workspace(&cache) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound && !host_tools_enabled => {
                return Ok(None);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        if host_tools_enabled {
            home.cache_dir()?;
        }
        let cache = open_workspace(&cache)?;
        let path = home_path.join("cache/secrets");
        if path.starts_with(workspace) || workspace.starts_with(&path) {
            return Err(io::Error::other(
                "the shell credential directory overlaps the Agent Workspace",
            ));
        }
        #[cfg(windows)]
        {
            // New directories and files inherit the Windows user-profile ACL.
            let profile = std::env::home_dir()
                .ok_or(io::ErrorKind::NotFound)?
                .canonicalize()?;
            if !path.starts_with(profile) {
                return Err(io::Error::other(
                    "the shell credential directory must be in the user profile",
                ));
            }
        }
        if host_tools_enabled {
            let builder = cap_std::fs::DirBuilder::new();
            #[cfg(unix)]
            let builder = {
                use cap_std::fs::DirBuilderExt;
                let mut builder = builder;
                builder.mode(0o700);
                builder
            };
            match cache.create_dir_with("secrets", &builder) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        let root = match cache.open_dir_nofollow("secrets") {
            Ok(root) => root,
            Err(error) if error.kind() == io::ErrorKind::NotFound && !host_tools_enabled => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        #[cfg(unix)]
        {
            use cap_std::fs::PermissionsExt;
            root.set_permissions(".", cap_std::fs::Permissions::from_mode(0o700))?;
        }
        for entry in root.entries()? {
            let entry = entry?;
            let name = entry.file_name();
            if !name
                .to_str()
                .is_some_and(|name| name.starts_with(EXECUTION_PREFIX))
            {
                continue;
            }
            if entry.file_type()?.is_dir() {
                let dir = root.open_dir_nofollow(&name)?;
                let _ = wipe_fields(&dir);
                drop(dir);
                root.remove_dir_all(&name)?;
            } else {
                root.remove_file(&name)?;
            }
        }
        Ok(host_tools_enabled.then_some(Self(path)))
    }

    pub(super) fn lease(&self) -> io::Result<FileLease> {
        open_workspace(&self.0)?;
        let mut builder = Builder::new();
        builder.prefix(EXECUTION_PREFIX);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        Ok(FileLease(builder.tempdir_in(&self.0)?))
    }
}
pub(super) struct FileLease(TempDir);

impl FileLease {
    pub(super) fn write(&self, index: usize, value: &str) -> io::Result<PathBuf> {
        let path = self.path().join(format!("{FIELD_PREFIX}{index}"));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(&path)?.write_all(value.as_bytes())?;
        Ok(path)
    }

    pub(super) fn path(&self) -> &Path {
        self.0.path()
    }
}

impl Drop for FileLease {
    fn drop(&mut self) {
        if let Ok(dir) = open_workspace(self.path()) {
            let _ = wipe_fields(&dir);
        }
    }
}

fn wipe_fields(dir: &Dir) -> io::Result<()> {
    let mut options = cap_std::fs::OpenOptions::new();
    options.write(true).follow(FollowSymlinks::No);
    for field in dir.entries()? {
        let field = field?;
        if field
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(FIELD_PREFIX))
            && field.file_type()?.is_file()
            && let Ok(mut file) = field.open_with(&options)
            && let Ok(metadata) = file.metadata()
            && metadata.is_file()
            && metadata.nlink() == 1
            && file.rewind().is_ok()
        {
            let _ = io::copy(
                &mut io::repeat(0).take(metadata.len().min(MAX_SWEEP_BYTES)),
                &mut file,
            );
        }
    }
    Ok(())
}
