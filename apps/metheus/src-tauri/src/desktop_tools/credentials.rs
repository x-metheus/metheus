//! Private command attachments and output scrubbing on the Target Device.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::{Dir, OpenOptions};
use metheus_credential_redaction::Scrubber;
use metheus_private_fs::{
    create_private_dir_at, ensure_dir_identity, is_regular_file, is_singly_linked_file,
    open_absolute_dir, sweep, Cleanup, FileLease,
};
use metheus_protocol::target_device::{
    CredentialDetail, CredentialPayload, MAX_CREDENTIAL_PAYLOAD_BYTES,
};
use zeroize::Zeroizing;

pub(super) const FILE_ENV_PREFIX: &str = "METHEUS_CREDENTIAL_FILE_";
const MAX_ATTACHMENTS: usize = 8;
const DIRECTORY_PREFIX: &str = "execution-";
const CLEANUP: Cleanup = Cleanup::TruncateWritten {
    max_bytes: MAX_CREDENTIAL_PAYLOAD_BYTES as u64,
};

pub(super) struct CredentialDialog {
    pub title: &'static str,
    pub device: &'static str,
    pub scope: &'static str,
    pub operation: &'static str,
    pub warning: &'static str,
    pub allow: &'static str,
    pub deny: &'static str,
}

impl super::DisplayLanguage {
    pub(super) fn credential_dialog(self) -> CredentialDialog {
        match self {
            Self::English => CredentialDialog {
                title: "Approve credential use", device: "Paired device", scope: "Requested scope",
                operation: "Run a shell command", allow: "Allow once", deny: "Deny",
                warning: "The command runs with your desktop account’s permissions and receives plaintext credentials. It may copy them or return them to the Bot after the temporary files are deleted.\n\nCredential fields, in file order:",
            },
            Self::SimplifiedChinese => CredentialDialog {
                title: "审批凭据使用请求", device: "已配对设备", scope: "请求的访问范围",
                operation: "运行 Shell 命令", allow: "允许一次", deny: "拒绝",
                warning: "此命令将以你的桌面账户权限运行，并接收明文凭据。即使临时文件已删除，命令仍可能复制凭据或将其返回给 Bot。\n\n凭据字段（按文件顺序排列）：",
            },
            Self::TraditionalChinese => CredentialDialog {
                title: "核准憑證使用要求", device: "已配對的裝置", scope: "要求的存取範圍",
                operation: "執行 Shell 指令", allow: "允許一次", deny: "拒絕",
                warning: "此指令會以你的桌面帳號權限執行，並接收明文憑證。即使暫存檔已刪除，指令仍可能複製憑證或將憑證傳回給 Bot。\n\n憑證欄位（依檔案順序排列）：",
            },
            Self::Japanese => CredentialDialog {
                title: "認証情報の使用を承認", device: "ペアリング済みのデバイス", scope: "要求されたアクセス範囲",
                operation: "シェルコマンドを実行", allow: "今回のみ許可", deny: "拒否",
                warning: "このコマンドはデスクトップアカウントの権限で実行され、平文の認証情報を受け取ります。一時ファイルが削除された後も、コマンドが認証情報をコピーしたり、Bot に返したりする可能性があります。\n\n認証情報のフィールド（ファイル順）：",
            },
        }
    }
}

pub(super) fn warning(detail: &CredentialDetail, message: &str) -> String {
    use std::fmt::Write;
    let mut warning = String::from(message);
    for (index, (label, name)) in detail
        .credential_labels
        .iter()
        .zip(&detail.field_names)
        .enumerate()
    {
        let _ = write!(
            warning,
            "\n{FILE_ENV_PREFIX}{}: {label:?} / {name:?}",
            index + 1
        );
    }
    warning
}

pub(super) struct Payload(Vec<Zeroizing<String>>);

impl Payload {
    pub(super) fn parse(bytes: &[u8], fields: usize) -> Option<Self> {
        let values = serde_json::from_slice::<CredentialPayload>(bytes)
            .ok()?
            .into_values();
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
            .map(|(index, value)| lease.write(&(index + 1).to_string(), value))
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
    // LocalAppData grants access through the Windows user profile ACL.
    let directory = create_private_dir_at(&parent, name)?;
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
        .is_ok_and(|metadata| !is_regular_file(&metadata))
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
    if !is_singly_linked_file(&lock.metadata()?) {
        return Err(io::Error::other(
            "private desktop credential lock must be a singly linked regular file",
        ));
    }
    let lock = lock.into_std();
    lock.try_lock().map_err(io::Error::other)?;
    Ok(lock)
}

pub(super) struct Attachment {
    paths: Vec<PathBuf>,
    _lease: FileLease,
}

impl Attachment {
    pub(super) fn paths(&self) -> impl Iterator<Item = &Path> {
        self.paths.iter().map(PathBuf::as_path)
    }

    pub(super) fn scrubber(&self, payload: Payload) -> Scrubber {
        Scrubber::for_lines(
            payload.0,
            self.paths().map(|path| path.to_string_lossy().into_owned()),
        )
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
            let payload = Payload::parse(br#"["fixture"]"#, 1).unwrap();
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
