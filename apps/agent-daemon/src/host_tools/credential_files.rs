//! Private, process-owned files for approved daemon-host shell calls.

use std::io;
use std::path::{Path, PathBuf};

use metheus_credential_files::{Cleanup, FileLease, open_absolute_dir, open_dir, sweep};
use metheus_daemon_instance::LockedDaemonHome;
use rig_harness::prelude::Resource;

const EXECUTION_PREFIX: &str = "execution-";
const FIELD_PREFIX: &str = "field-";
// Bound crash cleanup even if an approved command modified its attachment files.
const CLEANUP: Cleanup = Cleanup::OverwriteFields {
    prefix: FIELD_PREFIX,
    max_bytes: 2 * 1024 * 1024,
};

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
        match open_absolute_dir(&cache) {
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
        let cache = open_absolute_dir(&cache)?;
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
        let root = match open_dir(&cache, "secrets".as_ref()) {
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
        sweep(&root, EXECUTION_PREFIX, CLEANUP)?;
        Ok(host_tools_enabled.then_some(Self(path)))
    }

    pub(super) fn lease(&self) -> io::Result<FileLease> {
        let root = open_absolute_dir(&self.0)?;
        FileLease::new(&root, &self.0, EXECUTION_PREFIX, CLEANUP)
    }

    pub(super) fn write(lease: &mut FileLease, index: usize, value: &str) -> io::Result<PathBuf> {
        lease.write(&format!("{FIELD_PREFIX}{index}"), value)
    }
}
