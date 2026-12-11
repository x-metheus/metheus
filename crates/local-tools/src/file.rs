use std::ffi::OsStr;
use std::io::{self, Read as _, Write as _};
use std::path::{Component, Path};

use cap_fs_ext::{FollowSymlinks, MetadataExt, OpenOptionsFollowExt, OpenOptionsSyncExt};
use cap_std::fs::{Dir, File, Metadata, OpenOptions};
use metheus_private_fs::{
    create_private_dir_at, ensure_dir_identity, is_regular_file, open_absolute_dir, open_dir,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{ContentHash, Error, Fingerprint, MAX_TEXT_FILE_BYTES};

pub(super) fn validate(path: &Path) -> Result<(), Error> {
    if !path.is_absolute()
        || !path.components().all(|part| match part {
            Component::Prefix(_) | Component::RootDir => true,
            Component::Normal(name) => !cfg!(windows) || !name.as_encoded_bytes().contains(&b':'),
            _ => false,
        })
        || path.file_name().is_none()
    {
        return Err(Error::InvalidTarget);
    }
    Ok(())
}

pub(super) struct Location<'a> {
    parent_path: &'a Path,
    parent: Dir,
    name: &'a OsStr,
}

impl<'a> Location<'a> {
    pub(super) fn open(path: &'a Path) -> Result<Self, Error> {
        let parent_path = path.parent().ok_or(Error::InvalidTarget)?;
        let name = path.file_name().ok_or(Error::InvalidTarget)?;
        let parent = open_absolute_dir(parent_path)?;
        Ok(Self {
            parent_path,
            parent,
            name,
        })
    }

    pub(super) fn create_parent(path: &'a Path) -> Result<Self, Error> {
        let parent_path = path.parent().ok_or(Error::InvalidTarget)?;
        let name = path.file_name().ok_or(Error::InvalidTarget)?;
        let parent = open_or_create_dirs(parent_path)?;
        Ok(Self {
            parent_path,
            parent,
            name,
        })
    }

    pub(super) fn recheck(&self) -> io::Result<()> {
        ensure_dir_identity(&self.parent, self.parent_path)
    }

    pub(super) fn open_file(&self) -> Result<File, Error> {
        if !is_regular_file(&self.parent.symlink_metadata(self.name)?) {
            return Err(Error::NotRegularFile);
        }
        let mut options = OpenOptions::new();
        options.read(true).follow(FollowSymlinks::No).nonblock(true);
        let file = self.parent.open_with(self.name, &options)?;
        if !is_regular_file(&file.metadata()?) {
            return Err(Error::NotRegularFile);
        }
        Ok(file)
    }

    pub(super) fn read(&self) -> Result<Vec<u8>, Error> {
        let mut bytes = Vec::new();
        self.open_file()?
            .take(MAX_TEXT_FILE_BYTES + 1)
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    fn check_baseline(&self, expected: Fingerprint) -> Result<Metadata, Error> {
        let file = match self.open_file() {
            Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return Err(Error::Conflict);
            }
            Err(Error::NotRegularFile) => return Err(Error::Conflict),
            result => result?,
        };
        let initial = file.metadata()?;
        if initial.len() != expected.bytes {
            return Err(Error::Conflict);
        }
        let mut file = file.take(expected.bytes.saturating_add(1));
        let mut digest = Sha256::new();
        let mut buffer = [0; 16 * 1024];
        let mut bytes = 0;
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            digest.update(&buffer[..count]);
            bytes += count as u64;
        }
        if bytes != expected.bytes || ContentHash(digest.finalize().into()) != expected.hash {
            return Err(Error::Conflict);
        }
        let named = match self.parent.symlink_metadata(self.name) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(Error::Conflict),
            result => result?,
        };
        if !is_regular_file(&named)
            || (
                initial.dev(),
                initial.ino(),
                initial.len(),
                initial.modified().ok(),
            ) != (named.dev(), named.ino(), named.len(), named.modified().ok())
        {
            return Err(Error::Conflict);
        }
        if named.permissions().readonly() {
            return Err(
                io::Error::new(io::ErrorKind::PermissionDenied, "target is read-only").into(),
            );
        }
        Ok(named)
    }

    pub(super) fn stage(&self, bytes: &[u8]) -> Result<StagedFile, Error> {
        self.recheck()?;
        let name = format!(".metheus-write-{}", Uuid::new_v4());
        let directory = create_private_dir_at(&self.parent, name.as_ref())?;
        let staged = StagedFile(Some(directory));
        let mut options = OpenOptions::new();
        options
            .write(true)
            .create_new(true)
            .follow(FollowSymlinks::No);
        let mut file = staged.directory().open_with(StagedFile::DATA, &options)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(staged)
    }
}

fn open_or_create_dirs(path: &Path) -> io::Result<Dir> {
    let mut missing = Vec::new();
    let mut current = path;
    let mut directory = loop {
        match open_absolute_dir(current) {
            Ok(directory) => break directory,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                missing.push(current.file_name().ok_or(io::ErrorKind::InvalidInput)?);
                current = current.parent().ok_or(io::ErrorKind::InvalidInput)?;
            }
            Err(error) => return Err(error),
        }
    };
    ensure_dir_identity(&directory, current)?;
    for name in missing.into_iter().rev() {
        match directory.create_dir(name) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        directory = open_dir(&directory, name)?;
    }
    ensure_dir_identity(&directory, path)?;
    Ok(directory)
}

pub(super) struct StagedFile(Option<Dir>);

impl StagedFile {
    const DATA: &str = "data";

    fn directory(&self) -> &Dir {
        self.0.as_ref().expect("live staging directory")
    }

    pub(super) fn publish(
        &self,
        location: &Location<'_>,
        expected: Option<Fingerprint>,
        bytes: &[u8],
    ) -> Result<(), Error> {
        location.recheck()?;
        let directory = self.directory();
        if let Some(expected) = expected {
            let baseline = location.check_baseline(expected)?;
            directory.set_permissions(Self::DATA, baseline.permissions())?;
            location.recheck()?;
            directory.rename(Self::DATA, &location.parent, location.name)?;
        } else {
            match directory.hard_link(Self::DATA, &location.parent, location.name) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    return Err(Error::UnseenFile);
                }
                Err(error) if hard_link_unsupported(&error) => {
                    let mut options = OpenOptions::new();
                    options
                        .write(true)
                        .create_new(true)
                        .follow(FollowSymlinks::No);
                    let mut file = match location.parent.open_with(location.name, &options) {
                        Ok(file) => file,
                        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                            return Err(Error::UnseenFile);
                        }
                        Err(error) => return Err(error.into()),
                    };
                    file.write_all(bytes)?;
                    file.sync_all()?;
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
}

fn hard_link_unsupported(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::Unsupported
            | io::ErrorKind::CrossesDevices
            | io::ErrorKind::PermissionDenied
    )
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if let Some(directory) = self.0.take() {
            let _ = directory.remove_file(Self::DATA);
            let _ = directory.remove_open_dir();
        }
    }
}

pub(super) fn as_text(bytes: &[u8]) -> Result<&str, Error> {
    if bytes.len() as u64 > MAX_TEXT_FILE_BYTES {
        return Err(Error::TooLarge {
            max_bytes: MAX_TEXT_FILE_BYTES,
        });
    }
    std::str::from_utf8(bytes)
        .ok()
        .filter(|text| !text.contains('\0'))
        .ok_or(Error::NotText)
}
