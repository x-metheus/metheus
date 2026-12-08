//! Private, directory-relative files for one approved shell execution.

use std::ffi::OsStr;
use std::io::{self, Read as _, Seek as _, Write as _};
use std::path::{Component, Path, PathBuf};

use cap_fs_ext::{DirExt, FollowSymlinks, MetadataExt, OpenOptionsFollowExt};
use cap_std::ambient_authority;
use cap_std::fs::{Dir, DirBuilder, File, Metadata, OpenOptions};
use uuid::Uuid;

/// Selects the host's best-effort overwrite and startup sweep behavior.
#[derive(Debug, Clone, Copy)]
pub enum Cleanup {
    /// Reopen regular, singly linked fields by prefix. Also remove matching
    /// non-directory entries from the root during startup cleanup.
    OverwriteFields {
        /// Prefix of field filenames to overwrite.
        prefix: &'static str,
        /// Maximum bytes to overwrite per file.
        max_bytes: u64,
    },
    /// On lease drop, overwrite and truncate through the original file handles.
    /// Startup cleanup only removes matching directories.
    TruncateWritten {
        /// Maximum bytes to overwrite per file before truncating it.
        max_bytes: u64,
    },
}

/// Opens an already resolved absolute path without following directory aliases.
///
/// # Errors
///
/// Returns an I/O error if the path is relative, contains parent traversal, or
/// any component cannot be opened as a real directory.
pub fn open_absolute_dir(path: &Path) -> io::Result<Dir> {
    let root = path
        .ancestors()
        .last()
        .filter(|root| path.is_absolute() && root.has_root())
        .ok_or(io::ErrorKind::InvalidInput)?;
    let mut dir = Dir::open_ambient_dir(root, ambient_authority())?;
    for part in path
        .strip_prefix(root)
        .expect("filesystem root")
        .components()
    {
        dir = open_dir(&dir, part.as_os_str())?;
    }
    Ok(dir)
}

/// Checks that an absolute path still identifies an already opened directory.
///
/// # Errors
///
/// Returns an I/O error if the path cannot be opened without following aliases,
/// its identity cannot be read, or it identifies a different directory.
pub fn ensure_dir_identity(directory: &Dir, path: &Path) -> io::Result<()> {
    let held = directory.dir_metadata()?;
    let named = open_absolute_dir(path)?.dir_metadata()?;
    if (held.dev(), held.ino()) != (named.dev(), named.ino()) {
        return Err(io::Error::other("private directory was replaced"));
    }
    Ok(())
}

/// Opens a direct child directory without following a symlink or reparse point.
///
/// # Errors
///
/// Returns an I/O error if `name` is not a single filename or the child cannot
/// be opened as a real directory.
pub fn open_dir(parent: &Dir, name: &OsStr) -> io::Result<Dir> {
    let path = Path::new(name);
    if !matches!(path.components().next(), Some(Component::Normal(part)) if part == name)
        || (cfg!(windows) && name.as_encoded_bytes().contains(&b':'))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let dir = parent.open_dir_nofollow(name)?;
    #[cfg(windows)]
    if is_alias(&dir.dir_metadata()?) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(dir)
}

fn is_alias(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use cap_fs_ext::OsMetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    metadata.is_symlink()
}

/// Owns a private execution directory and removes it when dropped.
#[derive(Debug)]
pub struct FileLease {
    directory: Option<Dir>,
    path: PathBuf,
    cleanup: Cleanup,
    files: Vec<File>,
}

impl FileLease {
    /// Creates a new execution directory relative to a host-owned private root.
    /// `root_path` is the absolute path of `root` to hand to the approved command.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the prefix contains invalid characters or the
    /// directory cannot be created or opened.
    pub fn new(root: &Dir, root_path: &Path, prefix: &str, cleanup: Cleanup) -> io::Result<Self> {
        validate_name(prefix)?;
        let name = format!("{prefix}{}", Uuid::new_v4());
        let builder = DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            use cap_std::fs::DirBuilderExt;
            let mut builder = builder;
            builder.mode(0o700);
            builder
        };
        root.create_dir_with(&name, &builder)?;
        let directory = open_dir(root, name.as_ref()).inspect_err(|_| {
            let _ = root.remove_dir(&name);
        })?;
        Ok(Self {
            directory: Some(directory),
            path: root_path.join(name),
            cleanup,
            files: Vec::new(),
        })
    }

    /// Writes a new private field and returns its path for the approved command.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the name contains invalid characters, already
    /// exists, or the file cannot be written.
    pub fn write(&mut self, name: &str, value: &str) -> io::Result<PathBuf> {
        validate_name(name)?;
        let mut options = OpenOptions::new();
        options
            .write(true)
            .create_new(true)
            .follow(FollowSymlinks::No);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let directory = self.directory.as_ref().expect("live credential file lease");
        let mut file = directory.open_with(name, &options)?;
        let result = file.write_all(value.as_bytes());
        if let Cleanup::TruncateWritten { .. } = self.cleanup {
            self.files.push(file);
        }
        result?;
        Ok(self.path.join(name))
    }

    /// Returns the path of the execution directory.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for FileLease {
    fn drop(&mut self) {
        let Some(directory) = self.directory.take() else {
            return;
        };
        match self.cleanup {
            Cleanup::OverwriteFields { prefix, max_bytes } => {
                let _ = wipe_fields(&directory, prefix, max_bytes);
            }
            Cleanup::TruncateWritten { max_bytes } => {
                for mut file in self.files.drain(..) {
                    if let Ok(metadata) = file.metadata() {
                        overwrite(&mut file, metadata.len().min(max_bytes));
                        let _ = file.set_len(0);
                    }
                }
            }
        }
        let _ = remove_directory(directory);
    }
}

/// Removes stale execution entries with the host's prefix.
///
/// The caller must hold exclusive ownership of the root for the entire sweep.
///
/// # Errors
///
/// Returns an I/O error if the prefix is invalid or a stale entry cannot be
/// inspected or removed. Overwriting is best effort and bounded per file.
pub fn sweep(root: &Dir, prefix: &str, cleanup: Cleanup) -> io::Result<()> {
    validate_name(prefix)?;
    for entry in root.entries()? {
        let entry = entry?;
        let name = entry.file_name();
        if !starts_with(&name, prefix) {
            continue;
        }
        if entry.file_type()?.is_dir() && !is_alias(&entry.metadata()?) {
            let directory = open_dir(root, &name)?;
            if let Cleanup::OverwriteFields { prefix, max_bytes } = cleanup {
                let _ = wipe_fields(&directory, prefix, max_bytes);
            }
            remove_directory(directory)?;
        } else if let Cleanup::OverwriteFields { .. } = cleanup {
            root.remove_file_or_symlink(&name)?;
        }
    }
    Ok(())
}

fn remove_directory(directory: Dir) -> io::Result<()> {
    for entry in directory.entries()? {
        let entry = entry?;
        let name = entry.file_name();
        let metadata = entry.metadata()?;
        if metadata.is_dir() {
            if is_alias(&metadata) {
                entry.remove_dir()?;
            } else {
                remove_directory(open_dir(&directory, &name)?)?;
            }
        } else {
            directory.remove_file_or_symlink(name)?;
        }
    }
    remove_empty_directory(directory)
}

fn remove_empty_directory(directory: Dir) -> io::Result<()> {
    // Windows closes the handle before removing its name. The empty-only
    // operation preserves the contents of a directory installed in that gap.
    directory.remove_open_dir()
}

fn wipe_fields(directory: &Dir, prefix: &str, max_bytes: u64) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        // A field replaced by a FIFO between the type check and open cannot block cleanup.
        options.custom_flags(libc::O_NONBLOCK);
    }
    for field in directory.entries()? {
        let field = field?;
        if starts_with(&field.file_name(), prefix)
            && field.file_type()?.is_file()
            && let Ok(mut file) = field.open_with(&options)
            && let Ok(metadata) = file.metadata()
            && metadata.is_file()
            && !is_alias(&metadata)
            && metadata.nlink() == 1
        {
            overwrite(&mut file, metadata.len().min(max_bytes));
        }
    }
    Ok(())
}

fn overwrite(file: &mut File, bytes: u64) {
    if file.rewind().is_ok() {
        let _ = io::copy(&mut io::repeat(0).take(bytes), file);
    }
}

fn starts_with(name: &OsStr, prefix: &str) -> bool {
    name.as_encoded_bytes().starts_with(prefix.as_bytes())
}

fn validate_name(name: &str) -> io::Result<()> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{fs, io};

    use super::{open_absolute_dir, open_dir, remove_empty_directory};

    #[test]
    fn final_removal_preserves_a_nonempty_directory() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let parent = open_absolute_dir(&root).unwrap();
        let retained = root.join("execution/nested/file");
        fs::create_dir_all(retained.parent().unwrap()).unwrap();
        fs::write(&retained, "keep fixture").unwrap();
        let directory = open_dir(&parent, "execution".as_ref()).unwrap();

        // Model an entry present at final removal, after the recursive pass.
        let error = remove_empty_directory(directory).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::DirectoryNotEmpty);
        assert_eq!(fs::read_to_string(retained).unwrap(), "keep fixture");
    }
}
