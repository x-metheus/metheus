//! Serializes desktop daemon launches with installation and persists the installer handoff.

use std::{
    fs::{self, File, TryLockError},
    io,
    path::Path,
    time::{Duration, SystemTime},
};

use serde::Serialize;

const RECORD_FILE: &str = "update-install.json";
const LOCK_FILE: &str = "update-install.lock";
// Allows time for the Windows installer to finish after the desktop process exits.
const LOGIN_HANDOFF_WINDOW: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct InstallRecord<'a> {
    pub(super) from_version: &'a str,
    pub(super) target_version: &'a str,
    pub(super) daemon_stopped: bool,
}

impl InstallRecord<'_> {
    pub(super) fn write(&self, directory: &Path) -> io::Result<()> {
        let file = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer(file.as_file(), self)?;
        file.as_file().sync_all()?;
        file.persist(directory.join(RECORD_FILE))
            .map_err(|failure| failure.error)?;
        Ok(())
    }

    pub(super) fn clear(directory: &Path) -> io::Result<()> {
        match fs::remove_file(directory.join(RECORD_FILE)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }
}

/// The caller keeps the lock file open through startup readiness or installer handoff.
pub(super) fn try_lock(directory: &Path) -> io::Result<Option<File>> {
    fs::create_dir_all(directory)?;
    // Keep the file in place so every process locks the same file even after a crash.
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join(LOCK_FILE))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

/// Sign-in launch observes the handoff even after the installing process has exited.
pub(super) fn try_lock_at_login(directory: &Path, now: SystemTime) -> io::Result<Option<File>> {
    let Some(lock) = try_lock(directory)? else {
        return Ok(None);
    };
    match fs::metadata(directory.join(RECORD_FILE)).and_then(|record| record.modified()) {
        Ok(written) if now.duration_since(written).unwrap_or_default() < LOGIN_HANDOFF_WINDOW => {
            Ok(None)
        }
        Ok(_) => Ok(Some(lock)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Some(lock)),
        Err(error) => Err(error),
    }
}
