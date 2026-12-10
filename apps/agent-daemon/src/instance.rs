use std::fmt;
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};
use metheus_daemon_instance::{DaemonIdentity, LockedDaemonHome, generate_token};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::config::{Config, WORKSPACE};

const BACKUPS: &str = "backups";
#[cfg(unix)]
const PRIVATE_DIRECTORY_MODE: u32 = 0o700;

/// The daemon's startup settings, resolved workspace, and credentials.
pub(crate) struct Instance {
    pub(crate) config: Config,
    pub(crate) database: PathBuf,
    pub(crate) workspace: PathBuf,
    pub(crate) id: Uuid,
    pub(crate) token: Zeroizing<String>,
}

impl fmt::Debug for Instance {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Instance")
            .field("id", &self.id)
            .field("workspace", &self.workspace)
            .finish_non_exhaustive()
    }
}

impl Instance {
    pub(crate) fn initialize(home: &mut LockedDaemonHome) -> Result<Self> {
        let config: Config = home.read_config()?;
        let workspace = workspace(home.path(), &config.workspace)?;
        let DaemonIdentity { id, token } = home.initialize(generate_token)?;
        let database = prepare_database(home.path()).context("daemon_database_unavailable")?;
        Ok(Self {
            config,
            database,
            workspace,
            id,
            token,
        })
    }
}

fn workspace(home: &Path, configured: &Path) -> Result<PathBuf> {
    let home = home.canonicalize().context("daemon_home_unavailable")?;
    let default = home.join(WORKSPACE);
    let workspace = if configured.is_absolute() {
        let workspace = configured
            .canonicalize()
            .context("external_workspace_unavailable")?;
        if !workspace.is_dir() {
            anyhow::bail!("workspace_must_be_a_directory");
        }
        if workspace.starts_with(&home) || home.starts_with(&workspace) {
            anyhow::bail!("external_workspace_must_be_disjoint_from_daemon_home");
        }
        workspace
    } else if configured
        .components()
        .filter(|part| *part != Component::CurDir)
        .eq(Path::new(WORKSPACE).components())
    {
        default.clone()
    } else {
        anyhow::bail!("workspace_must_be_workspace_or_an_absolute_path");
    };
    match default.canonicalize() {
        Ok(path) if path != default => {
            anyhow::bail!("default_workspace_unavailable");
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).context("default_workspace_unavailable");
        }
    }
    private_directory(&default).context("default_workspace_unavailable")?;
    Ok(workspace)
}

fn prepare_database(home: &Path) -> io::Result<PathBuf> {
    let database = home.join("metheus.sqlite3");
    match private_file_options()
        .write(true)
        .create_new(true)
        .open(&database)
    {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    private_file(&database)?;
    #[cfg(unix)]
    for name in [
        "metheus.sqlite3-wal",
        "metheus.sqlite3-shm",
        "metheus.sqlite3-journal",
    ] {
        match private_file(&home.join(name)) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(database)
}

/// Prepares the private backup directory beside a database, creating it on demand.
///
/// # Errors
/// Returns an I/O error if the directory cannot be created or made private.
pub(crate) fn prepare_database_backups(database_parent: &Path) -> io::Result<PathBuf> {
    let directory = database_parent.join(BACKUPS);
    private_directory(&directory)?;
    #[cfg(unix)]
    tighten_backup_files(&directory)?;
    Ok(directory)
}

/// Tightens an existing backup directory and its regular files on Unix.
///
/// Call after validating the database schema, before serving requests.
///
/// # Errors
/// Returns an I/O error if existing backup permissions cannot be tightened.
pub(crate) fn tighten_database_backup_permissions(database_parent: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        let directory = database_parent.join(BACKUPS);
        if directory.is_dir() {
            set_mode(&directory, PRIVATE_DIRECTORY_MODE)?;
            tighten_backup_files(&directory)?;
        }
    }
    #[cfg(not(unix))]
    let _ = database_parent;
    Ok(())
}

#[cfg(unix)]
fn tighten_backup_files(directory: &Path) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            set_mode(&entry.path(), 0o600)?;
        }
    }
    Ok(())
}

fn private_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    let created = {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .mode(PRIVATE_DIRECTORY_MODE)
            .create(path)
    };
    #[cfg(not(unix))]
    let created = fs::create_dir(path);
    match created {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            if !fs::metadata(path)?.is_dir() {
                return Err(error);
            }
        }
        Err(error) => return Err(error),
    }
    #[cfg(unix)]
    set_mode(path, PRIVATE_DIRECTORY_MODE)?;
    Ok(())
}

fn require_regular_file(path: &Path) -> io::Result<()> {
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a regular file",
        ));
    }
    Ok(())
}

fn private_file(path: &Path) -> io::Result<()> {
    require_regular_file(path)?;
    #[cfg(unix)]
    set_mode(path, 0o600)?;
    Ok(())
}

fn private_file_options() -> OpenOptions {
    let options = OpenOptions::new();
    #[cfg(unix)]
    let options = {
        use std::os::unix::fs::OpenOptionsExt;
        let mut options = options;
        options.mode(0o600);
        options
    };
    options
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use metheus_daemon_instance::DaemonHome;

    #[cfg(unix)]
    #[test]
    fn startup_tightens_existing_permissions_before_sqlite_opens_any_files() {
        use std::os::unix::fs::PermissionsExt;

        let profile = tempfile::tempdir().unwrap();
        let path = profile.path().join(".metheus");
        fs::create_dir(&path).unwrap();
        set_mode(&path, 0o755).unwrap();
        let directories = ["workspace", "cache", "logs", "backups", "backups/operator"];
        for name in directories {
            fs::create_dir(path.join(name)).unwrap();
            set_mode(&path.join(name), 0o755).unwrap();
        }
        let files = [
            (
                "settings-token",
                "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8",
            ),
            ("instance-id", "00000000-0000-4000-8000-000000000000"),
            ("metheus.sqlite3", ""),
            ("metheus.sqlite3-wal", ""),
            ("metheus.sqlite3-shm", ""),
            ("metheus.sqlite3-journal", ""),
            ("backups/automatic.bak", "snapshot"),
            ("backups/manual.sqlite3", "operator snapshot"),
        ];
        for (name, contents) in files {
            fs::write(path.join(name), contents).unwrap();
            set_mode(&path.join(name), 0o644).unwrap();
        }
        std::os::unix::fs::symlink(path.join("backups/operator"), path.join("backups/link"))
            .unwrap();
        let mut home = DaemonHome::at(&path).unwrap().lock().unwrap();
        Instance::initialize(&mut home).unwrap();
        let unix_mode = |name| fs::metadata(path.join(name)).unwrap().permissions().mode() & 0o777;
        for name in [".", "workspace", "cache", "logs"] {
            assert_eq!(unix_mode(name), 0o700, "{name}");
        }
        assert_eq!(unix_mode("backups"), 0o755);
        for (name, _) in files {
            let expected = if name.starts_with("backups/") {
                0o644
            } else {
                0o600
            };
            assert_eq!(unix_mode(name), expected, "{name}");
        }

        tighten_database_backup_permissions(&path).unwrap();
        assert_eq!(unix_mode("backups"), 0o700);
        assert_eq!(unix_mode("backups/operator"), 0o755);
        for name in ["backups/automatic.bak", "backups/manual.sqlite3"] {
            assert_eq!(unix_mode(name), 0o600, "{name}");
        }
    }
}
