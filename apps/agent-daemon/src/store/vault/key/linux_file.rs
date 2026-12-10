//! Persistent key file used by the Linux daemon when no override is configured.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use cap_fs_ext::OsMetadataExt as _;
use cap_std::fs::{Dir, DirBuilder, DirBuilderExt as _};
use metheus_credential_files::{ensure_dir_identity, open_dir};
use ring::rand::{SecureRandom, SystemRandom};
use rustix::fs::{self, Mode, OFlags};
use rustix::io::Errno;

use super::external_file::{ExternalKeyFile, read_key};
use super::publication::StagingCleanupError;
use super::unix_file::{KEY_MODE, write_private};
use super::{KeyUse, MasterKey, ProtectionError};

const DIRECTORY_MODE: u32 = 0o700;
const PERMISSION_BITS: u32 = 0o777;

#[derive(Clone)]
pub(crate) struct LinuxKeyFile(ExternalKeyFile);

impl LinuxKeyFile {
    pub(super) fn select(daemon_home: &Path) -> Result<Self, ProtectionError> {
        let xdg = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
        let root = config_root(xdg, std::env::home_dir)?;
        Self::select_in(daemon_home, &root)
    }

    fn select_in(daemon_home: &Path, config_root: &Path) -> Result<Self, ProtectionError> {
        ExternalKeyFile::select(daemon_home, &config_root.join("metheus/vault.key")).map(Self)
    }

    pub(super) fn acquire(&self, purpose: KeyUse) -> Result<MasterKey, ProtectionError> {
        let path = self.0.validate_location()?;
        let parent = path.parent().ok_or(ProtectionError::KeyPathInvalid)?;
        let name = path.file_name().ok_or(ProtectionError::KeyPathInvalid)?;
        let directory =
            self.0
                .walk_external_directory(parent, |directory, name| match purpose {
                    KeyUse::Existing => open_dir(directory, name),
                    KeyUse::FirstWrite => open_or_create_directory(directory, name),
                })?;
        ensure_dir_identity(&directory, parent).map_err(|_| ProtectionError::KeyUnavailable)?;
        let metadata = directory
            .dir_metadata()
            .map_err(|_| ProtectionError::KeyUnavailable)?;
        // SAFETY: geteuid takes no arguments and always returns the process's effective user ID.
        let uid = unsafe { libc::geteuid() };
        if metadata.uid() != uid || metadata.mode() & PERMISSION_BITS != DIRECTORY_MODE {
            return Err(ProtectionError::KeyPathInvalid);
        }

        let file = match open_key(&directory, name) {
            Ok(file) => file,
            Err(Errno::NOENT) if matches!(purpose, KeyUse::FirstWrite) => {
                publish_key(&directory, &path)?;
                open_key(&directory, name).map_err(|_| ProtectionError::KeyUnavailable)?
            }
            Err(_) => return Err(ProtectionError::KeyUnavailable),
        };
        let metadata = file
            .metadata()
            .map_err(|_| ProtectionError::KeyUnavailable)?;
        if !metadata.is_file()
            || metadata.uid() != uid
            || metadata.mode() & PERMISSION_BITS != KEY_MODE
            || metadata.nlink() != 1
        {
            return Err(ProtectionError::KeyPathInvalid);
        }
        let key = read_key(&file)?;
        if matches!(purpose, KeyUse::FirstWrite) {
            // A previous process may have published the key before its directory sync.
            file.sync_all()
                .map_err(|_| ProtectionError::KeyUnavailable)?;
            sync_directory(&directory).map_err(|_| ProtectionError::KeyUnavailable)?;
        }
        Ok(key)
    }
}

fn open_or_create_directory(parent: &Dir, name: &OsStr) -> io::Result<Dir> {
    let directory = match open_dir(parent, name) {
        Ok(directory) => directory,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let mut builder = DirBuilder::new();
            builder.mode(DIRECTORY_MODE);
            match parent.create_dir_with(name, &builder) {
                Ok(()) => (),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => (),
                Err(error) => return Err(error),
            }
            open_dir(parent, name)?
        }
        Err(error) => return Err(error),
    };
    // Persist each path component even when another or interrupted process created it.
    sync_directory(parent)?;
    Ok(directory)
}

fn sync_directory(directory: &Dir) -> io::Result<()> {
    let fd = fs::openat(
        directory,
        ".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    fs::fsync(fd)?;
    Ok(())
}

fn open_key(directory: &Dir, name: &OsStr) -> rustix::io::Result<File> {
    fs::openat(
        directory,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map(File::from)
}

fn publish_key(directory: &Dir, destination: &Path) -> Result<(), ProtectionError> {
    let mut key = MasterKey::new([0; 32]);
    SystemRandom::new()
        .fill(&mut key[..])
        .map_err(|_| ProtectionError::EncryptionFailed)?;
    write_private(directory, destination, &key).map_err(|error| {
        let Some(cleanup) = StagingCleanupError::from_io_error(&error) else {
            return ProtectionError::KeyUnavailable;
        };
        let protection_error = ProtectionError::KeyCleanupFailed;
        let (code, _, remedy) = protection_error.diagnostic();
        cleanup.log(code, remedy);
        protection_error
    })
}

fn config_root(
    xdg: Option<PathBuf>,
    home: impl FnOnce() -> Option<PathBuf>,
) -> Result<PathBuf, ProtectionError> {
    xdg.filter(|path| path.is_absolute())
        .or_else(|| {
            home()
                .filter(|path| path.is_absolute())
                .map(|path| path.join(".config"))
        })
        .ok_or(ProtectionError::KeyUnavailable)
}

#[cfg(test)]
mod tests;
