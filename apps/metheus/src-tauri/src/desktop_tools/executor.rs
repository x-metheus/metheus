//! Resolve and run approved Rig tools on the paired desktop.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rig_core::tool::{
    Tool, ToolContext, ToolErrorKind, ToolExecutionError, ToolOutput, decode_args,
};
use rig_tools::process::{Launcher, Process, Spawn};
use rig_tools::workspace::{Contents, Listed, Listing, Local, Root, Stat, Workspace};
use rig_tools::{Edit, EditArgs, Read, ReadArgs, Seen, Shell, ShellArgs, Write, WriteArgs};
use serde::Deserialize;
use serde_json::Value;

const SHELL_TIMEOUT_SECS: u64 = 120;

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Name {
    Read,
    Edit,
    Write,
    Shell,
}

pub(super) struct Operation {
    action: Action,
    directory: PathBuf,
    scope: PathBuf,
}

enum Action {
    Read(ReadArgs),
    Edit(EditArgs),
    Write(WriteArgs),
    Shell(ShellArgs),
}

impl Name {
    pub(super) fn decode(self, arguments: &Value) -> Result<Operation, &'static str> {
        let mut action = match self {
            Self::Read => decode_args(arguments).map(Action::Read),
            Self::Edit => decode_args(arguments).map(Action::Edit),
            Self::Write => decode_args(arguments).map(Action::Write),
            Self::Shell => decode_args(arguments).map(Action::Shell),
        }
        .map_err(|_| "Invalid desktop tool arguments.")?;
        let path = match &mut action {
            Action::Read(args) => &mut args.path,
            Action::Edit(args) => &mut args.path,
            Action::Write(args) => &mut args.path,
            Action::Shell(args) => args
                .cwd
                .as_mut()
                .ok_or("Ask in Chat which desktop folder to use.")?,
        };
        let (directory, relative) = resolve_scope(Path::new(path), known_folder)?;
        if !matches!(self, Self::Shell) && relative.file_name().is_none() {
            return Err("Ask in Chat for a specific file path on this desktop.");
        }
        let scope = if relative == Path::new(".") {
            directory.clone()
        } else {
            directory.join(&relative)
        };
        *path = relative
            .to_str()
            .ok_or("The desktop tool path must be UTF-8.")?
            .to_owned();
        Ok(Operation {
            action,
            directory,
            scope,
        })
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Read => "Read a file",
            Self::Edit => "Edit a file",
            Self::Write => "Write a file",
            Self::Shell => "Run a shell command",
        }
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

impl Operation {
    pub(super) async fn resolve(mut self) -> Result<Self, ToolExecutionError> {
        let directory = self.directory.clone();
        let resolved = rig_tools::blocking(move || {
            directory.canonicalize().map_err(|error| {
                let kind = match error.kind() {
                    io::ErrorKind::PermissionDenied => ToolErrorKind::PermissionDenied,
                    io::ErrorKind::NotFound => ToolErrorKind::NotFound,
                    _ => ToolErrorKind::Other,
                };
                ToolExecutionError::new(
                    kind,
                    format!("Could not open the described desktop folder: {error}"),
                )
            })
        })
        .await?;
        let relative = self
            .scope
            .strip_prefix(&self.directory)
            .expect("scope is within its directory");
        self.scope = if relative.as_os_str().is_empty() {
            resolved.clone()
        } else {
            resolved.join(relative)
        };
        self.directory = resolved;
        Ok(self)
    }

    pub(super) fn scope(&self) -> &Path {
        &self.scope
    }

    pub(super) async fn execute(
        self,
        seen: &Mutex<HashMap<PathBuf, Seen>>,
    ) -> Result<ToolOutput, ToolExecutionError> {
        let seen = seen
            .lock()
            .expect("desktop file history lock poisoned")
            .entry(self.directory.clone())
            .or_default()
            .clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let _lease = Lease(cancelled.clone());
        let workspace = Arc::new(DesktopWorkspace {
            directory: self.directory.into(),
            cancelled,
        });
        let root = Root::from(workspace.clone() as Arc<dyn Workspace>);
        let mut context = ToolContext::new();
        match self.action {
            Action::Read(args) => Read { root, seen }.call(&mut context, args).await,
            Action::Edit(args) => Edit { root, seen }
                .call(&mut context, args)
                .await
                .map(ToolOutput::text),
            Action::Write(args) => Write { root, seen }
                .call(&mut context, args)
                .await
                .map(ToolOutput::text),
            Action::Shell(mut args) => {
                args.timeout_secs = Some(
                    args.timeout_secs
                        .unwrap_or(SHELL_TIMEOUT_SECS)
                        .min(SHELL_TIMEOUT_SECS),
                );
                let shell = Shell {
                    workspace,
                    launcher: Launcher::default().in_dir(".").without_env([
                        "OMARCHY_BOT_DEVICE_TOKEN",
                        "OPENAI_API_KEY",
                        "ANTHROPIC_API_KEY",
                        "OMARCHY_AGENT_MASTER_KEY_FILE",
                        "OMARCHY_AGENT_SETTINGS_TOKEN_FILE",
                    ]),
                    ..Shell::default()
                };
                shell.call(&mut context, args).await.map(ToolOutput::text)
            }
        }
    }
}

struct Lease(Arc<AtomicBool>);

impl Drop for Lease {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

#[derive(Debug)]
struct DesktopWorkspace {
    directory: Arc<Path>,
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
        if !relative_path(path) || fs::canonicalize(&self.directory)? != *self.directory {
            return Err(permission_denied());
        }
        let mut scoped = self.directory.to_path_buf();
        for part in path.components() {
            if let Component::Normal(part) = part {
                scoped.push(part);
                match fs::symlink_metadata(&scoped) {
                    Ok(metadata) if metadata.is_symlink() => return Err(permission_denied()),
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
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

impl Workspace for DesktopWorkspace {
    fn canonical(&self, path: &Path) -> PathBuf {
        // Keep model-visible labels relative to the desktop-only root.
        path.components().collect()
    }

    fn stat(&self, path: &Path) -> io::Result<Stat> {
        Local.stat(&self.resolve(path)?)
    }

    fn read(&self, path: &Path, limit: u64) -> io::Result<Contents> {
        Local.read(&self.resolve(path)?, limit)
    }

    fn write_if(
        &self,
        path: &Path,
        bytes: &[u8],
        held: Option<&rig_core::tool::ContentHash>,
    ) -> io::Result<Option<Contents>> {
        Local.write_if(&self.resolve(path)?, bytes, held)
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        Local.write(&self.resolve(path)?, bytes)
    }

    fn remove(&self, _: &Path) -> io::Result<()> {
        Err(permission_denied())
    }

    fn rename(&self, _: &Path, _: &Path) -> io::Result<()> {
        Err(permission_denied())
    }

    fn files(&self, _: &Path, _: Option<&str>, _: Listing) -> io::Result<Listed> {
        Err(permission_denied())
    }

    fn spawn(
        &self,
        launcher: &Launcher,
        dir: Option<&Path>,
        program: &OsStr,
        args: &[OsString],
        how: Spawn,
    ) -> io::Result<Process> {
        let dir = self.resolve(dir.unwrap_or_else(|| Path::new(".")))?;
        #[cfg(unix)]
        return Local.spawn(launcher, Some(&dir), program, args, how);
        #[cfg(windows)]
        {
            use base64::{Engine, engine::general_purpose::STANDARD};

            let [flag, script] = args else {
                return Err(permission_denied());
            };
            let script = script
                .to_str()
                .filter(|_| program == "sh" && flag == "-c")
                .ok_or_else(permission_denied)?;
            let executable = PathBuf::from(
                std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()),
            )
            .join("System32/WindowsPowerShell/v1.0/powershell.exe");
            let script: Vec<u8> = "[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)\n"
                .encode_utf16()
                .chain(script.encode_utf16())
                .flat_map(u16::to_le_bytes)
                .collect();
            let args = [
                "-NoLogo".into(),
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-EncodedCommand".into(),
                STANDARD.encode(script).into(),
            ];
            // shortcut: Rig stops PowerShell itself, use a Job Object for descendant cancellation on Windows.
            Local.spawn(launcher, Some(&dir), executable.as_os_str(), &args, how)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
        let read = Name::Read
            .decode(&json!({"path": path}))
            .expect("read the described file")
            .resolve()
            .await
            .expect("resolve the scope");
        assert_eq!(read.scope(), path);
        let output = read.execute(&seen).await.expect("read the sample");
        assert!(
            output
                .as_text()
                .expect("read returns text")
                .contains("initial sample")
        );
        assert!(Name::Read.decode(&json!({"path": "sample.txt"})).is_err());
        assert!(
            Name::Shell
                .decode(&json!({"command": "printf sample"}))
                .is_err()
        );
        assert!(
            Name::Write
                .decode(&json!({"path": "Documents/../sample.txt", "content": "outside"}))
                .is_err()
        );

        fs::write(&path, "changed after read\n").expect("update the fixture sample");
        let write = Name::Write
            .decode(&json!({"path": path, "content": "replacement"}))
            .expect("scope the write")
            .resolve()
            .await
            .expect("resolve the scope");
        assert!(write.execute(&seen).await.is_err());
        assert_eq!(
            fs::read_to_string(path).expect("read the preserved sample"),
            "changed after read\n"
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
        let read = Name::Read
            .decode(&json!({"path": path}))
            .expect("scope the file")
            .resolve()
            .await
            .expect("resolve the fixture volume");
        let error = read
            .execute(&Mutex::default())
            .await
            .expect_err("the OS must deny the file read");
        assert_eq!(error.kind(), ToolErrorKind::PermissionDenied);
    }
}
