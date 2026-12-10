use std::ffi::OsStr;
use std::fs;
use std::io::{self, ErrorKind, Read};
use std::path::{Component, Path, PathBuf};

use cap_fs_ext::{FollowSymlinks, MetadataExt, OpenOptionsFollowExt};
use cap_std::ambient_authority;
use cap_std::fs::{Dir, OpenOptions};
use metheus_credential_files::{ensure_dir_identity, open_dir};
use zeroize::Zeroizing;

use super::{MasterKey, ProtectionError};

#[derive(Clone)]
pub(crate) struct ExternalKeyFile {
    home_identity: (u64, u64),
    path: PathBuf,
}

impl ExternalKeyFile {
    pub(super) fn select(daemon_home: &Path, configured: &Path) -> Result<Self, ProtectionError> {
        let path = if let Ok(relative) = configured.strip_prefix("$CREDENTIALS_DIRECTORY") {
            if relative.as_os_str().is_empty()
                || relative
                    .components()
                    .any(|part| !matches!(part, Component::Normal(_)))
            {
                return Err(ProtectionError::KeyPathInvalid);
            }
            let directory = std::env::var_os("CREDENTIALS_DIRECTORY")
                .map(PathBuf::from)
                .ok_or(ProtectionError::KeyUnavailable)?;
            if !directory.is_absolute() {
                return Err(ProtectionError::KeyPathInvalid);
            }
            directory.join(relative)
        } else {
            configured.to_owned()
        };
        let home = Dir::open_ambient_dir(daemon_home, ambient_authority())
            .map_err(|_| ProtectionError::KeyUnavailable)?;
        let home_identity = directory_identity(&home)?;
        let source = Self {
            home_identity,
            path,
        };
        source.validate_location()?;
        Ok(source)
    }

    pub(super) fn load(&self) -> Result<MasterKey, ProtectionError> {
        let path = self.validate_location()?;
        let parent = path.parent().ok_or(ProtectionError::KeyPathInvalid)?;
        let name = path.file_name().ok_or(ProtectionError::KeyPathInvalid)?;
        let directory = self.open_external_directory(parent)?;
        Self::load_at(&directory, parent, name)
    }

    fn load_at(directory: &Dir, parent: &Path, name: &OsStr) -> Result<MasterKey, ProtectionError> {
        #[cfg(windows)]
        if name.as_encoded_bytes().contains(&b':') {
            return Err(ProtectionError::KeyPathInvalid);
        }
        let mut options = OpenOptions::new();
        options.read(true).follow(FollowSymlinks::No);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            // A substituted FIFO must not block an Agent Daemon worker.
            options.custom_flags(libc::O_NONBLOCK);
        }
        let file = directory
            .open_with(name, &options)
            .map_err(|_| ProtectionError::KeyUnavailable)?;
        let metadata = file
            .metadata()
            .map_err(|_| ProtectionError::KeyUnavailable)?;
        validate_key_metadata(&metadata)?;
        // Reconfirm the opened parent still names the resolved external directory.
        ensure_dir_identity(directory, parent).map_err(|_| ProtectionError::KeyUnavailable)?;
        read_key(file)
    }

    #[cfg(any(target_os = "macos", windows))]
    pub(super) fn open_export_destination(
        daemon_home: &Dir,
        destination: &Path,
    ) -> Result<(Dir, PathBuf), ProtectionError> {
        let parent = destination
            .parent()
            .ok_or(ProtectionError::KeyPathInvalid)?
            .canonicalize()
            .map_err(|_| ProtectionError::KeyUnavailable)?;
        let name = destination
            .file_name()
            .ok_or(ProtectionError::KeyPathInvalid)?;
        let target = Self {
            home_identity: directory_identity(daemon_home)?,
            path: parent.join(name),
        };
        let directory = target.open_external_directory(&parent)?;
        Ok((directory, target.path))
    }

    /// Resolve links before checking separation. The key or its mount may be absent at startup.
    pub(super) fn validate_location(&self) -> Result<PathBuf, ProtectionError> {
        if !self.path.is_absolute() || self.path.file_name().is_none() {
            return Err(ProtectionError::KeyPathInvalid);
        }
        let mut existing = self.path.as_path();
        let resolved = loop {
            match existing.canonicalize() {
                Ok(resolved) => break resolved,
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    if fs::symlink_metadata(existing).is_ok() {
                        // A concurrent publisher may have created the path after canonicalize.
                        // If it still cannot resolve, treat the entry as invalid, not absent.
                        break existing
                            .canonicalize()
                            .map_err(|_| ProtectionError::KeyPathInvalid)?;
                    }
                    if self
                        .path
                        .components()
                        .any(|part| part == Component::ParentDir)
                    {
                        return Err(ProtectionError::KeyPathInvalid);
                    }
                    existing = existing.parent().ok_or(ProtectionError::KeyUnavailable)?;
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::NotADirectory | ErrorKind::InvalidInput
                    ) =>
                {
                    return Err(ProtectionError::KeyPathInvalid);
                }
                Err(_) => return Err(ProtectionError::KeyUnavailable),
            }
        };
        let metadata = resolved
            .metadata()
            .map_err(|_| ProtectionError::KeyUnavailable)?;
        if existing == self.path {
            if !metadata.is_file() {
                return Err(ProtectionError::KeyPathInvalid);
            }
            let parent = resolved.parent().ok_or(ProtectionError::KeyPathInvalid)?;
            let name = resolved
                .file_name()
                .ok_or(ProtectionError::KeyPathInvalid)?;
            let directory = self.open_external_directory(parent)?;
            // cap-std obtains this metadata from a handle on Windows, including the link count.
            let metadata = directory
                .symlink_metadata(name)
                .map_err(|_| ProtectionError::KeyUnavailable)?;
            validate_key_metadata(&metadata)?;
            Ok(resolved)
        } else {
            if !metadata.is_dir() {
                return Err(ProtectionError::KeyPathInvalid);
            }
            self.open_external_directory(&resolved)?;
            let suffix = self
                .path
                .strip_prefix(existing)
                .map_err(|_| ProtectionError::KeyPathInvalid)?;
            Ok(resolved.join(suffix))
        }
    }

    fn open_external_directory(&self, parent: &Path) -> Result<Dir, ProtectionError> {
        self.walk_external_directory(parent, open_dir)
    }

    pub(super) fn walk_external_directory(
        &self,
        parent: &Path,
        open_child: impl Fn(&Dir, &OsStr) -> io::Result<Dir>,
    ) -> Result<Dir, ProtectionError> {
        // Traverse opened directories without following replacement links. Comparing
        // identities also catches alternate spellings on case-insensitive volumes.
        let root = parent
            .ancestors()
            .last()
            .ok_or(ProtectionError::KeyPathInvalid)?;
        let relative = parent
            .strip_prefix(root)
            .map_err(|_| ProtectionError::KeyPathInvalid)?;
        let mut directory = Dir::open_ambient_dir(root, ambient_authority())
            .map_err(|_| ProtectionError::KeyUnavailable)?;
        self.reject_home(&directory)?;
        for component in relative.components() {
            directory = open_child(&directory, component.as_os_str())
                .map_err(|_| ProtectionError::KeyUnavailable)?;
            self.reject_home(&directory)?;
        }
        Ok(directory)
    }

    fn reject_home(&self, directory: &Dir) -> Result<(), ProtectionError> {
        if directory_identity(directory)? == self.home_identity {
            return Err(ProtectionError::KeyPathInvalid);
        }
        Ok(())
    }
}

fn validate_key_metadata(metadata: &cap_std::fs::Metadata) -> Result<(), ProtectionError> {
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(ProtectionError::KeyPathInvalid);
    }
    #[cfg(windows)]
    {
        use cap_fs_ext::OsMetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(ProtectionError::KeyPathInvalid);
        }
    }
    Ok(())
}

pub(super) fn read_key(mut file: impl Read) -> Result<MasterKey, ProtectionError> {
    let mut key = Zeroizing::new([0; 32]);
    file.read_exact(&mut key[..])
        .map_err(|error| match error.kind() {
            ErrorKind::UnexpectedEof => ProtectionError::KeyInvalid,
            _ => ProtectionError::KeyUnavailable,
        })?;
    match file.read_exact(&mut Zeroizing::new([0; 1])[..]) {
        Err(error) if error.kind() == ErrorKind::UnexpectedEof => Ok(key),
        Ok(()) => Err(ProtectionError::KeyInvalid),
        Err(_) => Err(ProtectionError::KeyUnavailable),
    }
}

fn directory_identity(directory: &Dir) -> Result<(u64, u64), ProtectionError> {
    let metadata = directory
        .dir_metadata()
        .map_err(|_| ProtectionError::KeyUnavailable)?;
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;

    #[test]
    fn explicit_key_rejects_hard_links_at_selection_and_after_opening() {
        let profile = tempfile::tempdir().unwrap();
        let home = profile.path().join("daemon");
        let external = profile.path().join("vault.key");
        let inside = home.join("vault.key");
        fs::create_dir(&home).unwrap();
        fs::write(&external, [0x51; 32]).unwrap();
        let source = ExternalKeyFile::select(&home, &external).unwrap();
        let resolved = source.validate_location().unwrap();
        let parent = resolved.parent().unwrap();
        let directory = source.open_external_directory(parent).unwrap();

        fs::hard_link(&external, &inside).unwrap();
        assert!(matches!(
            ExternalKeyFile::select(&home, &external),
            Err(ProtectionError::KeyPathInvalid)
        ));
        assert!(matches!(
            ExternalKeyFile::load_at(&directory, parent, resolved.file_name().unwrap()),
            Err(ProtectionError::KeyPathInvalid)
        ));
        fs::remove_file(inside).unwrap();
        assert_eq!(*source.load().unwrap(), [0x51; 32]);
    }
}
