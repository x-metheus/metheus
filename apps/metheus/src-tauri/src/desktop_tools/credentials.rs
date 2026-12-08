//! Private command attachments and output scrubbing on the Target Device.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use cap_fs_ext::{FollowSymlinks, MetadataExt, OpenOptionsFollowExt};
use cap_std::fs::{Dir, DirBuilder, Metadata, OpenOptions};
use metheus_credential_files::{
    ensure_dir_identity, open_absolute_dir, open_dir, sweep, Cleanup, FileLease,
};
use metheus_credential_redaction::Scrubber;
use rig_tools::LineFilter;
use serde::Deserialize;
use zeroize::Zeroizing;

pub(super) const FILE_ENV_PREFIX: &str = "METHEUS_CREDENTIAL_FILE_";
pub(super) const MAX_PAYLOAD_BYTES: usize = 512 * 1024;
const MAX_ATTACHMENTS: usize = 8;
const DIRECTORY_PREFIX: &str = "execution-";
const CLEANUP: Cleanup = Cleanup::TruncateWritten {
    max_bytes: MAX_PAYLOAD_BYTES as u64,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Detail {
    credential_labels: Vec<String>,
    field_names: Vec<String>,
    plaintext_command_access: bool,
}

impl Detail {
    pub(super) fn fields(&self) -> usize {
        self.field_names.len()
    }

    pub(super) fn warning(&self) -> Option<String> {
        if !self.plaintext_command_access
            || self.credential_labels.is_empty()
            || self.credential_labels.len() != self.field_names.len()
        {
            return None;
        }
        use std::fmt::Write;
        let mut warning = String::from(
            "\n\nThis command receives plaintext credentials. It may copy them or return them to the Bot after the temporary files are deleted.\n\nCredential fields, in file order:",
        );
        for (index, (label, name)) in self
            .credential_labels
            .iter()
            .zip(&self.field_names)
            .enumerate()
        {
            let _ = write!(
                warning,
                "\n{FILE_ENV_PREFIX}{}: {label:?} / {name:?}",
                index + 1
            );
        }
        Some(warning)
    }
}

#[derive(Deserialize)]
#[serde(transparent)]
struct Field(#[serde(deserialize_with = "field")] Zeroizing<String>);

fn field<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Zeroizing<String>, D::Error> {
    String::deserialize(input).map(Zeroizing::new)
}

pub(super) struct Payload(Vec<Field>);

impl Payload {
    pub(super) fn parse(bytes: Zeroizing<Vec<u8>>, fields: usize) -> Option<Self> {
        let values: Vec<Field> = serde_json::from_slice(&bytes).ok()?;
        (values.len() == fields && (1..=MAX_ATTACHMENTS).contains(&fields)).then_some(Self(values))
    }
}

pub(crate) struct CredentialFiles {
    root: PathBuf,
    canonical_root: PathBuf,
    locked_root: Option<LockedRoot>,
    pub(super) shell: tokio::sync::RwLock<()>,
}

struct LockedRoot {
    directory: Dir,
    _lock: File,
}

impl CredentialFiles {
    pub(crate) fn start(root: PathBuf) -> Self {
        match initialize(&root) {
            Ok((canonical_root, locked_root)) => Self {
                root,
                canonical_root,
                locked_root: Some(locked_root),
                shell: Default::default(),
            },
            Err(error) => {
                tracing::warn!(kind = ?error.kind(), "Private desktop credential files are unavailable");
                Self {
                    canonical_root: root.canonicalize().unwrap_or_else(|_| root.clone()),
                    root,
                    locked_root: None,
                    shell: Default::default(),
                }
            }
        }
    }

    pub(super) fn available(&self) -> bool {
        self.locked_root.is_some()
    }

    pub(super) fn canonical_root(&self) -> &Path {
        &self.canonical_root
    }

    pub(super) fn attach(&self, payload: &Payload) -> io::Result<Attachment> {
        let unavailable = || io::Error::other("private desktop credential directory unavailable");
        let root = self.locked_root.as_ref().ok_or_else(unavailable)?;
        let canonical = self.root.canonicalize().map_err(|_| unavailable())?;
        if canonical != self.canonical_root {
            return Err(unavailable());
        }
        ensure_dir_identity(&root.directory, &canonical).map_err(|_| unavailable())?;
        let mut lease = FileLease::new(&root.directory, &self.root, DIRECTORY_PREFIX, CLEANUP)?;
        let paths = payload
            .0
            .iter()
            .enumerate()
            .map(|(index, Field(value))| lease.write(&(index + 1).to_string(), value))
            .collect::<io::Result<_>>()?;
        Ok(Attachment {
            paths,
            _lease: lease,
        })
    }
}

fn initialize(root: &Path) -> io::Result<(PathBuf, LockedRoot)> {
    let parent = root
        .parent()
        .ok_or_else(|| io::Error::other("missing app data directory"))?;
    fs::create_dir_all(parent)?;
    let parent = open_absolute_dir(&parent.canonicalize()?)?;
    let name = root.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let builder = DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use cap_std::fs::DirBuilderExt;
        let mut builder = builder;
        builder.mode(0o700);
        builder
    };
    match parent.create_dir_with(name, &builder) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let directory = open_dir(&parent, name)?;
    #[cfg(unix)]
    {
        use cap_std::fs::PermissionsExt;
        directory.set_permissions(".", cap_std::fs::Permissions::from_mode(0o700))?;
    }
    // LocalAppData grants access through the Windows user profile ACL.
    let lock = lock_root(&directory)?;
    let canonical = root.canonicalize()?;
    ensure_dir_identity(&directory, &canonical)?;
    sweep(&directory, DIRECTORY_PREFIX, CLEANUP)?;
    Ok((
        canonical,
        LockedRoot {
            directory,
            _lock: lock,
        },
    ))
}

fn lock_root(root: &Dir) -> io::Result<File> {
    if root
        .symlink_metadata("lock")
        .is_ok_and(|metadata| !regular_file(&metadata))
    {
        return Err(io::Error::other(
            "private desktop credential lock is not a regular file",
        ));
    }
    let mut options = OpenOptions::new();
    options.write(true).create(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NONBLOCK);
    }
    let lock = root.open_with("lock", &options)?;
    let metadata = lock.metadata()?;
    if !regular_file(&metadata) || metadata.nlink() != 1 {
        return Err(io::Error::other(
            "private desktop credential lock must be a singly linked regular file",
        ));
    }
    let lock = lock.into_std();
    lock.try_lock().map_err(io::Error::other)?;
    Ok(lock)
}

fn regular_file(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use cap_fs_ext::OsMetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    metadata.is_file()
}

pub(super) struct Attachment {
    paths: Vec<PathBuf>,
    _lease: FileLease,
}

impl Attachment {
    pub(super) fn paths(&self) -> impl Iterator<Item = &Path> {
        self.paths.iter().map(PathBuf::as_path)
    }

    pub(super) fn output_filter(&self, payload: Payload) -> LineFilter {
        let scrubber = Scrubber::for_lines(
            payload.0.into_iter().map(|Field(value)| value),
            self.paths().map(|path| path.to_string_lossy().into_owned()),
        );
        LineFilter::new(move |line| scrubber.redact(line))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::CredentialFiles;
    #[cfg(unix)]
    use super::Payload;

    #[test]
    fn startup_sweeps_only_after_acquiring_the_desktop_lock() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("credentials");
        let first = CredentialFiles::start(root.clone());
        assert!(first.available());
        let orphan = root.join("execution-stale");
        fs::create_dir(&orphan).unwrap();
        let field = orphan.join("1");
        fs::write(&field, "crash fixture").unwrap();

        let second = CredentialFiles::start(root.clone());
        assert!(!second.available());
        assert_eq!(fs::read_to_string(&field).unwrap(), "crash fixture");

        #[cfg(unix)]
        {
            let moved = fixture.path().join("moved");
            fs::rename(&root, &moved).unwrap();
            fs::create_dir(&root).unwrap();
            let payload = Payload::parse(br#"["fixture"]"#.to_vec().into(), 1).unwrap();
            assert!(first.attach(&payload).is_err());
            assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
            fs::remove_dir(&root).unwrap();
            fs::rename(moved, &root).unwrap();
        }

        drop(first);
        assert!(CredentialFiles::start(root).available());
        assert!(!orphan.exists());
    }

    #[test]
    fn refuses_a_hard_link_as_the_lock_before_sweeping() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("credentials");
        let stale = root.join("execution-stale");
        fs::create_dir_all(&stale).unwrap();
        let field = stale.join("1");
        fs::write(&field, "crash fixture").unwrap();
        let target = fixture.path().join("other-file");
        fs::write(&target, "keep fixture").unwrap();
        fs::hard_link(&target, root.join("lock")).unwrap();

        assert!(!CredentialFiles::start(root).available());
        assert_eq!(fs::read_to_string(&field).unwrap(), "crash fixture");
        assert_eq!(fs::read_to_string(target).unwrap(), "keep fixture");
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_symlink_as_the_root_or_lock() {
        use std::os::unix::fs::symlink;

        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("credentials");
        let outside = fixture.path().join("outside");
        fs::create_dir(&outside).unwrap();
        symlink(&outside, &root).unwrap();
        assert!(!CredentialFiles::start(root.clone()).available());
        assert!(!outside.join("lock").exists());

        fs::remove_file(&root).unwrap();
        fs::create_dir(&root).unwrap();
        let target = outside.join("target");
        fs::write(&target, "keep fixture").unwrap();
        symlink(&target, root.join("lock")).unwrap();
        assert!(!CredentialFiles::start(root).available());
        assert_eq!(fs::read_to_string(target).unwrap(), "keep fixture");
    }
}
