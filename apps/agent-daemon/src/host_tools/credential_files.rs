//! Private, process-owned files for approved daemon-host shell calls.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use cap_std::fs::Dir;
use metheus_daemon_instance::LockedDaemonHome;
use metheus_private_fs::{
    Cleanup, FileLease, create_private_dir_at, ensure_dir_identity, open_dir, sweep,
};
use rig_harness::prelude::Resource;

const EXECUTION_PREFIX: &str = "execution-";
const FIELD_PREFIX: &str = "field-";
// Bound crash cleanup even if an approved command modified its attachment files.
const CLEANUP: Cleanup = Cleanup::OverwriteFields {
    prefix: FIELD_PREFIX,
    max_bytes: 2 * 1024 * 1024,
};

#[derive(Clone, Resource)]
pub(crate) struct CredentialFiles {
    path: PathBuf,
    root: Arc<Dir>,
}

impl CredentialFiles {
    pub(crate) fn prepare(
        home: &LockedDaemonHome,
        workspace: &Path,
        host_tools_enabled: bool,
    ) -> io::Result<Option<Self>> {
        let home_path = home.path().canonicalize()?;
        let home_directory = home.directory();
        ensure_dir_identity(home_directory, &home_path)?;
        let cache = if host_tools_enabled {
            Some(create_private_dir_at(home_directory, "cache".as_ref())?)
        } else {
            match open_dir(home_directory, "cache".as_ref()) {
                Ok(cache) => Some(cache),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(error),
            }
        };
        let Some(cache) = cache else {
            return Ok(None);
        };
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
        let root = if host_tools_enabled {
            create_private_dir_at(&cache, "secrets".as_ref())?
        } else {
            let root = match open_dir(&cache, "secrets".as_ref()) {
                Ok(root) => root,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error),
            };
            #[cfg(unix)]
            metheus_private_fs::set_private_dir_permissions_at(&root)?;
            root
        };
        ensure_dir_identity(&root, &path)?;
        sweep(&root, EXECUTION_PREFIX, CLEANUP)?;
        Ok(host_tools_enabled.then(|| Self {
            path,
            root: Arc::new(root),
        }))
    }

    pub(super) fn lease(&self) -> io::Result<FileLease> {
        ensure_dir_identity(&self.root, &self.path)?;
        FileLease::new(&self.root, &self.path, EXECUTION_PREFIX, CLEANUP)
    }

    pub(super) fn write(lease: &mut FileLease, index: usize, value: &str) -> io::Result<PathBuf> {
        lease.write(&format!("{FIELD_PREFIX}{index}"), value)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use metheus_daemon_instance::DaemonHome;

    use super::CredentialFiles;

    #[test]
    fn disabled_host_sweep_preserves_cache_mode() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().canonicalize().unwrap();
        let home_path = path.join("home");
        let home = DaemonHome::at(&home_path).unwrap().lock().unwrap();
        let cache = home_path.join("cache");
        let secrets = cache.join("secrets");
        let stale = secrets.join("execution-stale");
        fs::create_dir_all(&stale).unwrap();
        fs::write(stale.join("field-0"), "crash fixture").unwrap();
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o750)).unwrap();
        fs::set_permissions(&secrets, fs::Permissions::from_mode(0o755)).unwrap();

        let files = CredentialFiles::prepare(&home, &path.join("workspace"), false).unwrap();

        assert!(files.is_none());
        assert_eq!(
            fs::metadata(cache).unwrap().permissions().mode() & 0o777,
            0o750
        );
        assert_eq!(
            fs::metadata(secrets).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert!(!stale.exists());
    }

    #[test]
    fn refuses_a_replaced_credential_root() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().canonicalize().unwrap();
        let home_path = path.join("home");
        let home = DaemonHome::at(&home_path).unwrap().lock().unwrap();
        let files = CredentialFiles::prepare(&home, &path.join("workspace"), true)
            .unwrap()
            .unwrap();
        let root = home_path.join("cache/secrets");
        fs::rename(&root, path.join("moved")).unwrap();
        fs::create_dir(&root).unwrap();

        assert!(files.lease().is_err());
        assert_eq!(fs::read_dir(root).unwrap().count(), 0);
    }

    #[test]
    fn refuses_to_sweep_a_replaced_daemon_home() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().canonicalize().unwrap();
        let home_path = path.join("home");
        let home = DaemonHome::at(&home_path).unwrap().lock().unwrap();
        fs::rename(&home_path, path.join("moved")).unwrap();
        let stale = home_path.join("cache/secrets/execution-stale");
        fs::create_dir_all(&stale).unwrap();
        let field = stale.join("field-0");
        fs::write(&field, "crash fixture").unwrap();

        assert!(CredentialFiles::prepare(&home, &path.join("workspace"), false).is_err());
        assert_eq!(fs::read_to_string(field).unwrap(), "crash fixture");
    }
}
