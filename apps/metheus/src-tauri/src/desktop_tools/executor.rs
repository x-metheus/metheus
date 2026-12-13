//! Resolve and run approved operations on the paired desktop.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use metheus_local_tools::{
    self as tools, Access, AccessPoint, FileTools, Newlines, ReadContent, Seen, Shell, ShellExit,
    Target, TextExcerpt,
};
use metheus_protocol::operation::{Operation, ShellArgs};
use metheus_protocol::target_device::{CompletedOutput, ContentItem, Execution};

use super::credentials::{CredentialFiles, Payload, FILE_ENV_PREFIX};

const SHELL_TIMEOUT: Duration = Duration::from_secs(120);

pub(super) struct ScopedOperation {
    operation: Operation,
    directory: PathBuf,
    relative: PathBuf,
}

impl ScopedOperation {
    pub(super) fn new(operation: Operation) -> Result<Self, &'static str> {
        let path = match &operation {
            Operation::Read(args) => &args.path,
            Operation::Edit(args) => &args.path,
            Operation::Write(args) => &args.path,
            Operation::Shell(args) => args
                .cwd
                .as_ref()
                .ok_or("Ask in Chat which desktop folder to use.")?,
        };
        let (directory, relative) = resolve_scope(Path::new(path), known_folder)?;
        if !matches!(operation, Operation::Shell(_)) && relative.file_name().is_none() {
            return Err("Ask in Chat for a specific file path on this desktop.");
        }
        Ok(Self {
            operation,
            directory,
            relative,
        })
    }

    pub(super) async fn resolve(mut self) -> io::Result<Self> {
        self.directory = tokio::fs::canonicalize(&self.directory)
            .await
            .map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("Could not open the described desktop folder: {error}"),
                )
            })?;
        Ok(self)
    }

    pub(super) fn scope(&self) -> PathBuf {
        if self.relative == Path::new(".") {
            self.directory.clone()
        } else {
            self.directory.join(&self.relative)
        }
    }

    pub(super) async fn execute(
        self,
        seen: &Mutex<HashMap<PathBuf, Seen>>,
        files: &CredentialFiles,
        payload: Option<Payload>,
    ) -> Execution {
        let cancelled = Arc::new(AtomicBool::new(false));
        let _lease = Lease(cancelled.clone());
        let workspace = DesktopWorkspace {
            directory: self.directory,
            credential_root: files.canonical_root().into(),
            cancelled,
        };
        if let Operation::Shell(args) = self.operation {
            return execute_shell(&workspace, self.relative, files, payload, args).await;
        }
        let seen = seen
            .lock()
            .expect("desktop file history lock poisoned")
            .entry(workspace.directory.clone())
            .or_default()
            .clone();
        match tokio::task::spawn_blocking(move || {
            execute_file(&workspace, &seen, self.relative, self.operation)
        })
        .await
        {
            Ok(Ok(output)) => Execution::Completed { output },
            Ok(Err(tools::Error::Access(error) | tools::Error::Io(error))) => {
                execution_error(&error)
            }
            Ok(Err(error)) => failed(error.to_string()),
            Err(_) => failed("Could not run the approved desktop operation."),
        }
    }
}

fn execute_file(
    workspace: &DesktopWorkspace,
    seen: &Seen,
    path: PathBuf,
    operation: Operation,
) -> Result<CompletedOutput, tools::Error> {
    let files = FileTools::new(workspace, seen);
    let shown = path.to_string_lossy().into_owned();
    match operation {
        Operation::Read(args) => {
            let range = |value: Option<u64>| {
                value
                    .map(usize::try_from)
                    .transpose()
                    .map_err(|_| tools::Error::InvalidRange)
            };
            let result = files.read(tools::ReadArgs {
                path,
                offset: range(args.offset)?,
                limit: range(args.limit)?,
            })?;
            match result.content {
                ReadContent::Text(excerpt) => Ok(text_output(read_text(excerpt))),
                ReadContent::Image(image) => Ok(ContentItem::Image {
                    mime_type: image.mime.as_str().into(),
                    data: image.base64,
                }
                .into()),
            }
        }
        Operation::Edit(args) => {
            let edits = args
                .edits
                .into_iter()
                .map(|edit| tools::Replacement {
                    old_text: edit.old_text,
                    new_text: edit.new_text,
                    replace_all: edit.replace_all,
                })
                .collect();
            let result = files.edit(tools::EditArgs { path, edits })?;
            Ok(text_output(format!(
                "Edited {shown}. Replacements applied: {}.",
                result.replacements
            )))
        }
        Operation::Write(args) => {
            let result = files.write(tools::WriteArgs {
                path,
                content: args.content,
            })?;
            let action = if result.before.is_some() {
                "Replaced"
            } else {
                "Created"
            };
            Ok(text_output(format!("{action} {shown}.")))
        }
        Operation::Shell(_) => unreachable!("shell operations use the native launcher"),
    }
}

fn read_text(excerpt: TextExcerpt) -> String {
    let mut text = excerpt.text;
    if excerpt.clipped_lines > 0 {
        let _ = writeln!(text, "[Clipped lines: {}]", excerpt.clipped_lines);
    }
    if let Some(next) = excerpt.next_offset {
        let _ = writeln!(
            text,
            "[More lines are available. Continue with offset={next}.]"
        );
    }
    match excerpt.newlines {
        Newlines::Lf => {}
        Newlines::Crlf => text.push_str("[CRLF line endings; edit keeps them]\n"),
        Newlines::Mixed => text.push_str("[Mixed CRLF and LF line endings]\n"),
    }
    if excerpt.total_lines == 0 {
        text.push_str("[empty file]\n");
    } else if excerpt.first_line > excerpt.total_lines {
        let _ = writeln!(
            text,
            "[offset {} is past the end: the file has {} lines]",
            excerpt.first_line, excerpt.total_lines
        );
    }
    text
}

async fn execute_shell(
    workspace: &DesktopWorkspace,
    relative: PathBuf,
    files: &CredentialFiles,
    payload: Option<Payload>,
    args: ShellArgs,
) -> Execution {
    // Ordinary commands must finish or wait outside a credential file's lifetime.
    let _ordinary;
    let _exclusive;
    if payload.is_some() {
        _exclusive = files.shell.write().await;
    } else {
        _ordinary = files.shell.read().await;
    }
    let cwd = match tokio::task::spawn_blocking({
        let workspace = workspace.clone();
        move || workspace.resolve(&relative)
    })
    .await
    {
        Ok(Ok(cwd)) => cwd,
        Ok(Err(error)) => return execution_error(&error),
        Err(_) => return failed("Could not open the approved desktop directory."),
    };
    let mut shell = Shell::default().with_timeout_ceiling(SHELL_TIMEOUT);
    let attachment = if let Some(payload) = payload {
        let Ok(attachment) = files.attach(&payload) else {
            return failed("Could not prepare the private desktop credential file.");
        };
        for (index, path) in attachment.paths().enumerate() {
            shell = shell.with_env(format!("{FILE_ENV_PREFIX}{}", index + 1), path);
        }
        let scrubber = attachment.scrubber(payload);
        shell = shell.with_line_filter(move |line| scrubber.redact(line));
        Some(attachment)
    } else {
        None
    };
    let run = shell
        .run(tools::ShellArgs {
            command: args.command,
            cwd: Some(cwd),
            timeout_secs: args.timeout_secs,
        })
        .await;
    let mut run = match run {
        Ok(run) => run,
        Err(_) if attachment.is_some() => {
            return failed("Could not run the approved desktop command.")
        }
        Err(tools::ShellError::Spawn(error)) => return execution_error(&error),
        Err(error) => return failed(error.to_string()),
    };
    if let Some(cut) = run.truncation {
        let qualifier = if cut.incomplete { "at least " } else { "" };
        let _ = writeln!(
            run.output,
            "[Output truncated. Omitted {qualifier}{} lines.]",
            cut.omitted_lines
        );
    }
    if !run.output.is_empty() && !run.output.ends_with('\n') {
        run.output.push('\n');
    }
    let status = match run.status {
        ShellExit::Exited(code) => format!("[exit code {code}]"),
        ShellExit::Signaled(signal) => format!("[killed by signal {signal}]"),
        ShellExit::TimedOut => "[timed out]".into(),
        ShellExit::Cancelled => "[cancelled]".into(),
        ShellExit::MissingExitStatus => "[missing exit status]".into(),
    };
    run.output.push_str(&status);
    if matches!(run.status, ShellExit::Cancelled) {
        failed(run.output)
    } else {
        Execution::Completed {
            output: text_output(run.output),
        }
    }
}

fn text_output(text: impl Into<String>) -> CompletedOutput {
    ContentItem::Text { text: text.into() }.into()
}

fn execution_error(error: &io::Error) -> Execution {
    if error.kind() == io::ErrorKind::PermissionDenied {
        Execution::Refused {
            message: error.to_string(),
        }
    } else {
        failed(error.to_string())
    }
}

fn failed(message: impl Into<String>) -> Execution {
    Execution::Failed {
        message: message.into(),
    }
}

fn known_folder(name: &OsStr) -> Option<PathBuf> {
    if name == "~" {
        return dirs::home_dir();
    }
    let name = name.to_str()?;
    if name.eq_ignore_ascii_case("Documents") {
        return dirs::document_dir();
    }
    if name.eq_ignore_ascii_case("Desktop") {
        return dirs::desktop_dir();
    }
    if name.eq_ignore_ascii_case("Downloads") {
        return dirs::download_dir();
    }
    None
}

fn resolve_scope(
    path: &Path,
    folder: impl FnOnce(&OsStr) -> Option<PathBuf>,
) -> Result<(PathBuf, PathBuf), &'static str> {
    let mut parts = path.components();
    let directory = if path.is_absolute() {
        path.components()
            .take_while(|part| matches!(part, Component::Prefix(_) | Component::RootDir))
            .collect()
    } else {
        let Some(Component::Normal(name)) = parts.next() else {
            return Err("Ask in Chat for an absolute desktop path or a folder such as Documents.");
        };
        folder(name)
            .ok_or("Ask in Chat for an absolute desktop path or a folder such as Documents.")?
    };
    if path.is_absolute() {
        parts = path
            .strip_prefix(&directory)
            .map_err(|_| "The desktop volume is unavailable.")?
            .components();
    }
    let relative = if parts.as_path().as_os_str().is_empty() {
        Path::new(".")
    } else {
        parts.as_path()
    };
    if !directory.is_absolute() || !relative_path(relative) {
        return Err("Use a desktop path without parent traversal or alternate data streams.");
    }
    Ok((directory, relative.into()))
}

struct Lease(Arc<AtomicBool>);

impl Drop for Lease {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

#[derive(Clone, Debug)]
struct DesktopWorkspace {
    directory: PathBuf,
    credential_root: PathBuf,
    cancelled: Arc<AtomicBool>,
}

fn relative_path(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path.components().all(|component| match component {
            Component::CurDir => true,
            Component::Normal(name) => !cfg!(windows) || !name.to_string_lossy().contains(':'),
            _ => false,
        })
}

impl DesktopWorkspace {
    fn resolve(&self, path: &Path) -> io::Result<PathBuf> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "desktop operation cancelled",
            ));
        }
        if !relative_path(path) || fs::canonicalize(&self.directory)? != self.directory {
            return Err(permission_denied());
        }
        let mut scoped = self.directory.clone();
        let mut existing = self.directory.clone();
        for part in path.components() {
            if let Component::Normal(part) = part {
                scoped.push(part);
                match fs::symlink_metadata(&scoped) {
                    Ok(metadata) if is_alias(&metadata) => return Err(permission_denied()),
                    Ok(_) => existing.clone_from(&scoped),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
        }
        let canonical = existing.canonicalize()?;
        if !canonical.starts_with(&self.directory)
            || scoped.starts_with(&self.credential_root)
            || canonical.starts_with(&self.credential_root)
        {
            return Err(permission_denied());
        }
        Ok(scoped)
    }
}

fn permission_denied() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "path is outside the selected desktop directory or uses a symbolic link",
    )
}

fn is_alias(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    metadata.is_symlink()
}

impl Access for DesktopWorkspace {
    fn resolve(&self, requested: &Path, _: tools::Operation) -> io::Result<Target> {
        self.resolve(requested).map(Target::new)
    }

    fn recheck(
        &self,
        requested: &Path,
        _: tools::Operation,
        target: &Target,
        _: AccessPoint,
    ) -> io::Result<()> {
        if self.resolve(requested)? != target.canonical() {
            return Err(permission_denied());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn scoped(name: &str, arguments: Value) -> Result<ScopedOperation, &'static str> {
        let operation =
            serde_json::from_value(json!({"name": name, "arguments": arguments})).unwrap();
        ScopedOperation::new(operation)
    }

    fn completed_text(result: &Execution) -> &str {
        let Execution::Completed { output } = result else {
            panic!("expected completed output, got {result:?}")
        };
        let [ContentItem::Text { text }] = output.as_slice() else {
            panic!("expected text, got {output:?}")
        };
        text
    }

    #[tokio::test]
    async fn described_desktop_paths_keep_scope_local_and_protect_unseen_versions() {
        let fixture = tempfile::tempdir().expect("create a disposable desktop workspace");
        let root = fixture
            .path()
            .canonicalize()
            .expect("resolve the fixture root");
        let path = root.join("sample.txt");
        fs::write(&path, "initial sample\n").expect("write the fixture sample");
        let (directory, relative) = resolve_scope(Path::new("Documents/sample.txt"), |name| {
            (name == "Documents").then(|| root.clone())
        })
        .expect("resolve a native Documents path");
        assert_eq!(directory.join(relative), path);
        let seen = Mutex::default();
        let credentials = CredentialFiles::start(root.join("private"));
        let read = scoped("read", json!({"path": path}))
            .expect("read the described file")
            .resolve()
            .await
            .expect("resolve the scope");
        assert_eq!(read.scope(), path);
        let output = read.execute(&seen, &credentials, None).await;
        assert!(completed_text(&output).contains("initial sample"));
        assert!(scoped("read", json!({"path": "sample.txt"})).is_err());
        assert!(scoped("shell", json!({"command": "printf sample"})).is_err());
        assert!(scoped(
            "write",
            json!({"path": "Documents/../sample.txt", "content": "outside"})
        )
        .is_err());

        fs::write(&path, "changed after read\n").expect("update the fixture sample");
        let write = scoped("write", json!({"path": path, "content": "replacement"}))
            .expect("scope the write")
            .resolve()
            .await
            .expect("resolve the scope");
        assert!(matches!(
            write.execute(&seen, &credentials, None).await,
            Execution::Failed { .. }
        ));
        assert_eq!(
            fs::read_to_string(path).expect("read the preserved sample"),
            "changed after read\n"
        );

        let image = root.join("image.png");
        fs::write(&image, b"\x89PNG\r\n\x1a\n").expect("write the fixture image signature");
        let read = scoped("read", json!({"path": image}))
            .unwrap()
            .resolve()
            .await
            .unwrap();
        assert_eq!(
            read.execute(&seen, &credentials, None).await,
            Execution::Completed {
                output: ContentItem::Image {
                    mime_type: "image/png".into(),
                    data: "iVBORw0KGgo=".into(),
                }
                .into(),
            },
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn desktop_file_read_reports_operating_system_permission_denial() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let fixture = tempfile::tempdir().expect("create a disposable desktop workspace");
        let path = fixture.path().canonicalize().unwrap().join("protected.txt");
        fs::write(&path, "permission fixture").unwrap();
        if fs::metadata(&path).unwrap().uid() == 0 {
            return; // A root test runner bypasses file mode bits.
        }
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        let read = scoped("read", json!({"path": path}))
            .expect("scope the file")
            .resolve()
            .await
            .expect("resolve the fixture volume");
        let error = read
            .execute(
                &Mutex::default(),
                &CredentialFiles::start(fixture.path().join("private")),
                None,
            )
            .await;
        assert!(matches!(error, Execution::Refused { .. }));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn desktop_credential_files_stay_private_through_exit_timeout_and_abort() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        use std::time::Duration;

        let fixture = tempfile::tempdir().unwrap();
        let fixture_path = fixture.path().canonicalize().unwrap();
        let root = fixture_path.join("credentials");
        let orphan = root.join("execution-stale");
        fs::create_dir_all(&orphan).unwrap();
        fs::write(orphan.join("1"), "crash fixture").unwrap();
        let files = CredentialFiles::start(root.clone());
        assert!(files.available());
        assert!(
            !orphan.exists(),
            "startup must sweep the old execution directory"
        );
        assert_eq!(
            fs::metadata(&root).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let cwd = fixture_path.join("workspace");
        fs::create_dir(&cwd).unwrap();
        let seen = Mutex::default();
        let payload = || Payload::parse(br#"["sample fixture+\nsecond fixture"]"#, 1).unwrap();

        let output = scoped("shell", json!({"cwd":cwd,"command":
            "cat \"$METHEUS_CREDENTIAL_FILE_1\" && printf '\\nfixture ran\\n'; printf 'sample+fixture%%2B\\nsecond+fixture\\nc2FtcGxlIGZpeHR1cmUr\\n' >&2"}))
            .unwrap().resolve().await.unwrap().execute(&seen, &files, Some(payload())).await;
        let text = completed_text(&output);
        assert!(
            text.contains("fixture ran"),
            "the command must be able to read the file"
        );
        assert!(text.contains("[redacted]"));
        for variant in [
            "sample fixture+",
            "second fixture",
            "second+fixture",
            "sample+fixture%2B",
            "c2FtcGxlIGZpeHR1cmUr",
        ] {
            assert!(
                !text.contains(variant),
                "both output streams must be scrubbed"
            );
        }
        let execution = || {
            fs::read_dir(&root)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| path.is_dir())
        };
        assert!(execution().is_none());

        let timed = scoped(
            "shell",
            json!({"cwd":cwd,"command":"sleep 10","timeout_secs":1}),
        )
        .unwrap()
        .resolve()
        .await
        .unwrap()
        .execute(&seen, &files, Some(payload()))
        .await;
        let Execution::Completed { output } = timed else {
            panic!("expected completed timeout output");
        };
        assert!(matches!(
            output.into_items().as_slice(),
            [ContentItem::Text { text }] if text.contains("timed out")
        ));
        assert!(execution().is_none());

        let blocked = scoped("shell", json!({"cwd":cwd,"command":"sleep 10"}))
            .unwrap()
            .resolve()
            .await
            .unwrap();
        let mut running = Box::pin(blocked.execute(&seen, &files, Some(payload())));
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(50)) => {}
            _ = &mut running => panic!("fixture command must still be running"),
        }
        let dir = execution().expect("the running command holds its attachment");
        let path = dir.join("1");
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(!dir.starts_with(&cwd));
        let alias = cwd.join("alias");
        symlink(&dir, &alias).unwrap();
        for path in [path, alias.join("1")] {
            let read = scoped("read", json!({"path":path}))
                .unwrap()
                .resolve()
                .await
                .unwrap();
            let error = read.execute(&seen, &files, None).await;
            assert!(
                matches!(error, Execution::Refused { .. }),
                "deny file-tool access to the private root"
            );
        }
        let ordinary = scoped(
            "shell",
            json!({"cwd":cwd,"command":"printf ordinary-fixture"}),
        )
        .unwrap()
        .resolve()
        .await
        .unwrap();
        let mut ordinary = Box::pin(ordinary.execute(&seen, &files, None));
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut ordinary)
                .await
                .is_err()
        );
        drop(running);
        assert!(execution().is_none());
        let output = ordinary.await;
        assert!(completed_text(&output).contains("ordinary-fixture"));
    }
}
