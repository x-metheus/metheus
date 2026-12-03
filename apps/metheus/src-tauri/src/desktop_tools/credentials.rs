//! Private command attachments and output scrubbing on the Target Device.

use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io::{self, Seek, Write};
use std::path::{Path, PathBuf};

use base64::{Engine, engine::general_purpose};
use rig_tools::LineFilter;
use serde::Deserialize;
use zeroize::Zeroizing;

pub(super) const FILE_ENV_PREFIX: &str = "METHEUS_CREDENTIAL_FILE_";
pub(super) const MAX_PAYLOAD_BYTES: usize = 512 * 1024;
const MAX_ATTACHMENTS: usize = 8;
const DIRECTORY_PREFIX: &str = "execution-";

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
    lock: Option<File>,
    pub(super) shell: tokio::sync::RwLock<()>,
}

impl CredentialFiles {
    pub(crate) fn start(root: PathBuf) -> Self {
        match initialize(&root) {
            Ok((canonical_root, lock)) => Self {
                root,
                canonical_root,
                lock: Some(lock),
                shell: Default::default(),
            },
            Err(error) => {
                tracing::warn!(kind = ?error.kind(), "Private desktop credential files are unavailable");
                Self {
                    canonical_root: root.canonicalize().unwrap_or_else(|_| root.clone()),
                    root,
                    lock: None,
                    shell: Default::default(),
                }
            }
        }
    }

    pub(super) fn available(&self) -> bool {
        self.lock.is_some()
    }

    pub(super) fn canonical_root(&self) -> &Path {
        &self.canonical_root
    }

    pub(super) fn attach(&self, payload: &Payload) -> io::Result<Attachment> {
        if !self.available()
            || !real_directory(&self.root)?
            || self.root.canonicalize()? != self.canonical_root
        {
            return Err(io::Error::other(
                "private desktop credential directory unavailable",
            ));
        }
        let mut builder = tempfile::Builder::new();
        builder.prefix(DIRECTORY_PREFIX);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let mut attachment = Attachment {
            files: Vec::with_capacity(payload.0.len()),
            directory: builder.tempdir_in(&self.root)?,
        };
        for (index, Field(value)) in payload.0.iter().enumerate() {
            let path = attachment.directory.path().join((index + 1).to_string());
            let file = private_file(&path, true)?;
            attachment.files.push(SecretFile { path, file });
            attachment.files[index].file.write_all(value.as_bytes())?;
        }
        Ok(attachment)
    }
}

fn initialize(root: &Path) -> io::Result<(PathBuf, File)> {
    let parent = root
        .parent()
        .ok_or_else(|| io::Error::other("missing app data directory"))?;
    fs::create_dir_all(parent)?;
    let mut directory = DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directory.mode(0o700);
    }
    match directory.create(root) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    if !real_directory(root)? {
        return Err(io::Error::other(
            "private desktop credential root is not a directory",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
    }
    // LocalAppData grants access through the Windows user profile ACL.
    let lock_path = root.join("lock");
    if fs::symlink_metadata(&lock_path)
        .is_ok_and(|metadata| !metadata.is_file() || is_alias(&metadata))
    {
        return Err(io::Error::other(
            "private desktop credential lock is not a regular file",
        ));
    }
    let lock = private_file(&lock_path, false)?;
    lock.try_lock().map_err(io::Error::other)?;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(DIRECTORY_PREFIX)
            && real_directory(&entry.path())?
        {
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok((root.canonicalize()?, lock))
}

fn private_file(path: &Path, fresh: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).create_new(fresh);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn real_directory(path: &Path) -> io::Result<bool> {
    let metadata = fs::symlink_metadata(path)?;
    Ok(metadata.is_dir() && !is_alias(&metadata))
}

fn is_alias(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    metadata.is_symlink()
}

pub(super) struct Attachment {
    files: Vec<SecretFile>,
    directory: tempfile::TempDir,
}

impl Attachment {
    pub(super) fn paths(&self) -> impl Iterator<Item = &Path> {
        self.files.iter().map(|file| file.path.as_path())
    }

    pub(super) fn output_filter(&self, payload: Payload) -> LineFilter {
        let mut patterns: Vec<_> = self
            .paths()
            .map(|path| Zeroizing::new(path.to_string_lossy().into_owned()))
            .collect();
        for Field(value) in payload.0 {
            if value.contains('\n') {
                for line in value.lines().filter(|line| !line.is_empty()) {
                    add_patterns(&mut patterns, Zeroizing::new(line.to_owned()));
                }
            }
            if !value.is_empty() {
                add_patterns(&mut patterns, value);
            }
        }
        patterns.sort_unstable_by(|left, right| {
            right.len().cmp(&left.len()).then_with(|| left.cmp(right))
        });
        patterns.dedup();
        LineFilter::new(move |line| {
            let mut text = line.to_owned();
            for pattern in &patterns {
                if text.contains(pattern.as_str()) {
                    text = text.replace(pattern.as_str(), "[redacted]");
                }
            }
            text
        })
    }
}

fn add_patterns(patterns: &mut Vec<Zeroizing<String>>, value: Zeroizing<String>) {
    patterns.push(Zeroizing::new(
        url::form_urlencoded::byte_serialize(value.as_bytes()).collect(),
    ));
    patterns.push(Zeroizing::new(percent_encode(value.as_bytes())));
    for encoder in [
        general_purpose::STANDARD,
        general_purpose::STANDARD_NO_PAD,
        general_purpose::URL_SAFE,
        general_purpose::URL_SAFE_NO_PAD,
    ] {
        patterns.push(Zeroizing::new(encoder.encode(value.as_bytes())));
    }
    patterns.push(value);
}

fn percent_encode(bytes: &[u8]) -> String {
    use std::fmt::Write;

    let mut encoded = String::new();
    for &byte in bytes {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

struct SecretFile {
    path: PathBuf,
    file: File,
}

impl Drop for SecretFile {
    fn drop(&mut self) {
        if let Ok(metadata) = self.file.metadata() {
            let mut remaining = metadata.len().min(MAX_PAYLOAD_BYTES as u64) as usize;
            if self.file.rewind().is_ok() {
                let zeros = [0; 4096];
                while remaining != 0 {
                    let size = remaining.min(zeros.len());
                    if self.file.write_all(&zeros[..size]).is_err() {
                        break;
                    }
                    remaining -= size;
                }
            }
            let _ = self.file.set_len(0);
        }
    }
}
