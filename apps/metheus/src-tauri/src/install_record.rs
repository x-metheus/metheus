//! Serializes desktop daemon launches with installation and persists the installer handoff.

use std::{
    fs::{self, File, TryLockError},
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

const RECORD_FILE: &str = "update-install.json";
const LOCK_FILE: &str = "update-install.lock";
// Allows time for the Windows installer to finish after the desktop process exits.
const LOGIN_HANDOFF_WINDOW: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(super) struct InstallRecord {
    pub(super) from_version: String,
    pub(super) target_version: String,
    pub(super) daemon_stopped: bool,
}

/// Held through startup readiness or installer handoff. Only a lock holder can change the record.
#[must_use]
pub(super) struct InstallLock {
    file: File,
    record_path: PathBuf,
}

impl InstallLock {
    pub(super) fn read(&self) -> io::Result<Option<InstallRecord>> {
        match File::open(&self.record_path) {
            Ok(file) => Ok(Some(serde_json::from_reader(file)?)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(super) fn revision(&mut self) -> io::Result<Option<Uuid>> {
        self.file.rewind()?;
        let mut bytes = [0; 16];
        match self.file.read_exact(&mut bytes) {
            Ok(()) => Ok(Some(Uuid::from_bytes(bytes))),
            // Older desktops left the lock file empty. An interrupted write cannot publish a record.
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(super) fn is_current(
        &mut self,
        revision: Option<Uuid>,
        expected: &InstallRecord,
    ) -> io::Result<bool> {
        Ok(self.revision()? == revision && self.read()?.as_ref() == Some(expected))
    }

    pub(super) fn write(&mut self, record: &InstallRecord) -> io::Result<Uuid> {
        let directory = self
            .record_path
            .parent()
            .expect("record has a parent directory");
        let file = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer(file.as_file(), record)?;
        file.as_file().sync_all()?;
        // Invalidate any old recovery notice before replacing the record, even for identical data.
        let revision = Uuid::new_v4();
        self.file.rewind()?;
        self.file.write_all(revision.as_bytes())?;
        self.file.sync_all()?;
        file.persist(&self.record_path)
            .map_err(|failure| failure.error)?;
        Ok(revision)
    }

    pub(super) fn clear(&self) -> io::Result<()> {
        match fs::remove_file(&self.record_path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }
}

/// Unlock before closing so a concurrent child between `fork()` and `exec()`
/// cannot cause a transient `WouldBlock` by retaining the file descriptor.
/// `Installing::restart` keeps the guard alive until process exit.
#[cfg(unix)]
impl Drop for InstallLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

pub(super) fn try_lock(directory: &Path) -> io::Result<Option<InstallLock>> {
    fs::create_dir_all(directory)?;
    // Keep the file in place so every process locks the same file even after a crash.
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join(LOCK_FILE))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(InstallLock {
            file,
            record_path: directory.join(RECORD_FILE),
        })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

/// Sign-in launch observes the handoff even after the installing process has exited.
pub(super) fn try_lock_at_login(
    directory: &Path,
    now: SystemTime,
) -> io::Result<Option<InstallLock>> {
    let Some(lock) = try_lock(directory)? else {
        return Ok(None);
    };
    match fs::metadata(&lock.record_path).and_then(|record| record.modified()) {
        Ok(written) if now.duration_since(written).unwrap_or_default() < LOGIN_HANDOFF_WINDOW => {
            Ok(None)
        }
        Ok(_) => Ok(Some(lock)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Some(lock)),
        Err(error) => Err(error),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn dropping_the_lock_releases_it_with_an_inherited_descriptor_open() {
        let directory = tempfile::tempdir().expect("create install directory");
        let guard = try_lock(directory.path())
            .expect("lock install directory")
            .expect("install lock is available");
        // A forked child shares the same open file description until exec closes its copy.
        let inherited = guard
            .file
            .try_clone()
            .expect("duplicate the lock descriptor");
        assert!(try_lock(directory.path())
            .expect("check install lock")
            .is_none());

        drop(guard);
        assert!(try_lock(directory.path())
            .expect("reacquire install lock")
            .is_some());
        drop(inherited);
    }
}
