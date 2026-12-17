//! Each copy has an independently locked ownership record. Never lock the
//! document itself: on Windows that would also block the external reader.

use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use cap_fs_ext::{FollowSymlinks, MetadataExt, OpenOptionsFollowExt};
use cap_std::fs::{Dir, Metadata, OpenOptions};
use metheus_private_fs::{
    create_private_dir_all, create_private_dir_at, ensure_dir_identity, is_regular_file,
    is_singly_linked_file, open_absolute_dir,
};
use uuid::Uuid;

const DIRECTORY: &str = "opened-attachments";

pub(crate) struct OpenDirectory(Option<Arc<Root>>);

struct Root {
    dir: Dir,
    path: PathBuf,
}

impl OpenDirectory {
    pub(crate) fn start(data: &Path) -> Self {
        match Root::initialize(data) {
            Ok(root) => Self(Some(Arc::new(root))),
            Err(error) => {
                tracing::warn!(kind = ?error.kind(), "Private attachment copies are unavailable");
                Self(None)
            }
        }
    }

    pub(in crate::daemon_proxy) fn create(&self, suffix: &str) -> io::Result<(OpenCopy, File)> {
        let root = self
            .0
            .as_ref()
            .ok_or_else(|| io::Error::other("private attachment directory unavailable"))?;
        let name = format!("copy-{}{suffix}", Uuid::new_v4());
        let mut options = OpenOptions::new();
        options
            .read(true)
            .write(true)
            .create_new(true)
            .follow(FollowSymlinks::No);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut lock = root
            .dir
            .open_with(format!("{name}.lock"), &options)?
            .into_std();
        lock.try_lock().map_err(io::Error::other)?;
        let file = root.dir.open_with(&name, &options)?;
        // Record the random filename and identity before staging any private bytes.
        lock.write_all(stamp(&name, &file.metadata()?).as_bytes())?;
        lock.sync_data()?;
        Ok((
            OpenCopy {
                root: Arc::clone(root),
                name,
                lock,
            },
            file.into_std(),
        ))
    }
}

impl Root {
    fn initialize(data: &Path) -> io::Result<Self> {
        create_private_dir_all(data)?;
        let data = data.canonicalize()?;
        let dir = create_private_dir_at(&open_absolute_dir(&data)?, DIRECTORY.as_ref())?;
        let root = Self {
            dir,
            path: data.join(DIRECTORY),
        };
        ensure_dir_identity(&root.dir, &root.path)?;
        for entry in root.dir.entries()?.flatten() {
            let filename = entry.file_name();
            let Some(filename) = filename.to_str() else {
                continue;
            };
            let Some(name) = filename.strip_suffix(".lock") else {
                continue;
            };
            let Some((id, _)) = name
                .strip_prefix("copy-")
                .and_then(|rest| rest.split_once('.'))
            else {
                continue;
            };
            if !Uuid::try_parse(id).is_ok_and(|uuid| uuid.to_string() == id) {
                continue;
            }
            if let Ok(file) = root.existing(filename) {
                let mut lock = file.into_std();
                if lock.try_lock().is_ok() {
                    let _ = root.remove(name, &mut lock);
                }
            }
        }
        Ok(root)
    }

    fn existing(&self, name: &str) -> io::Result<cap_std::fs::File> {
        if !is_regular_file(&self.dir.symlink_metadata(name)?) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut options = OpenOptions::new();
        options.read(true).follow(FollowSymlinks::No);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NONBLOCK);
        }
        let file = self.dir.open_with(name, &options)?;
        if !is_singly_linked_file(&file.metadata()?) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(file)
    }

    fn verify(&self, name: &str, lock: &mut File) -> io::Result<()> {
        let expected = stamp(name, &self.existing(name)?.metadata()?);
        let mut actual = String::new();
        lock.rewind()?;
        lock.take(expected.len() as u64 + 1)
            .read_to_string(&mut actual)?;
        if actual != expected {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }

    fn remove(&self, name: &str, lock: &mut File) -> io::Result<()> {
        self.verify(name, lock)?;
        // Keep the record for a later launch if a Windows reader blocks removal.
        self.dir.remove_file(name)?;
        let marker = format!("{name}.lock");
        let held = cap_std::fs::File::from_std(lock.try_clone()?).metadata()?;
        let named = self.existing(&marker)?.metadata()?;
        if (held.dev(), held.ino()) == (named.dev(), named.ino()) {
            self.dir.remove_file(marker)?;
        }
        Ok(())
    }
}

fn stamp(name: &str, metadata: &Metadata) -> String {
    format!(
        "metheus-open-v1 {name} {} {}",
        metadata.dev(),
        metadata.ino()
    )
}

pub(in crate::daemon_proxy) struct OpenCopy {
    root: Arc<Root>,
    name: String,
    lock: File,
}

impl OpenCopy {
    pub(in crate::daemon_proxy) fn path(&mut self) -> io::Result<PathBuf> {
        ensure_dir_identity(&self.root.dir, &self.root.path)?;
        self.root.verify(&self.name, &mut self.lock)?;
        Ok(self.root.path.join(&self.name))
    }
}

impl Drop for OpenCopy {
    fn drop(&mut self) {
        let _ = self.root.remove(&self.name, &mut self.lock);
    }
}
