use std::fmt;
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};
use cap_std::fs::Dir;
use metheus_daemon_instance::{DaemonIdentity, LockedDaemonHome, generate_token};
use metheus_private_fs::{create_private_dir, create_private_dir_at};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::config::{Config, WORKSPACE};

const BACKUPS: &str = "backups";

/// The daemon's startup settings, resolved workspace, and credentials.
pub struct Instance {
    pub config: Config,
    pub database: PathBuf,
    pub knowledge_database: PathBuf,
    pub workspace: PathBuf,
    pub id: Uuid,
    pub token: Zeroizing<String>,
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
    pub fn initialize(home: &mut LockedDaemonHome) -> Result<Self> {
        let config = home.read_config()?;
        Self::initialize_with_config(home, config)
    }

    /// Resolve the Agent Workspace and initialize identity using effective startup settings.
    pub fn initialize_with_config(home: &mut LockedDaemonHome, config: Config) -> Result<Self> {
        let workspace = workspace(home.path(), &config.workspace)?;
        let DaemonIdentity { id, token } = home.initialize(generate_token)?;
        let database =
            prepare_database(database_path(home.path())).context("daemon_database_unavailable")?;
        let knowledge_database = prepare_database(home.path().join("knowledge.db"))
            .context("daemon_database_unavailable")?;
        Ok(Self {
            config,
            database,
            knowledge_database,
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
    create_private_dir(&default).context("default_workspace_unavailable")?;
    Ok(workspace)
}

pub(crate) fn database_path(home: &Path) -> PathBuf {
    home.join("metheus.sqlite3")
}

/// The main snapshot retained until the upgraded daemon serves its local API.
/// Startup deletes this file, so its name must not resemble a copy a user would make.
pub fn database_backup_path(home: &Path) -> PathBuf {
    home.join(BACKUPS).join("metheus.sqlite3.pre-upgrade.bak")
}

/// The Bot Library snapshot retained until both databases are serving.
pub fn knowledge_backup_path(home: &Path) -> PathBuf {
    home.join(BACKUPS).join("knowledge.db.pre-upgrade.bak")
}

/// Direct children are canonical Bot UUIDs. Deletion opens only the named child.
pub const LIBRARY_ASSETS: &str = "library-assets";

/// Open or create the owner's private asset directory under the locked Daemon Home.
///
/// # Errors
/// Returns an I/O error if either directory is an alias or cannot be made private.
pub fn prepare_library_assets(home: &Dir, bot: Uuid) -> io::Result<Dir> {
    let root = create_private_dir_at(home, LIBRARY_ASSETS.as_ref())?;
    create_private_dir_at(&root, bot.to_string().as_ref())
}

fn prepare_database(database: PathBuf) -> io::Result<PathBuf> {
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
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = database.as_os_str().to_owned();
        sidecar.push(suffix);
        match private_file(Path::new(&sidecar)) {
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
    create_private_dir(&directory)?;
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
            metheus_private_fs::set_private_dir_permissions(&directory)?;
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

fn require_regular_file(path: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(path)?.is_file() {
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

    #[test]
    fn bot_asset_directories_are_private_and_never_follow_workspace_aliases() -> anyhow::Result<()>
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let profile = tempfile::tempdir()?;
        let home = DaemonHome::at(profile.path())?.lock()?;
        let root = profile.path().join("library-assets");
        let bot = Uuid::new_v4();
        let path = root.join(bot.to_string());
        fs::create_dir_all(&path)?;
        for dir in [&root, &path] {
            set_mode(dir, 0o755)?;
        }
        let assets = prepare_library_assets(home.directory(), bot)?;
        assets.write("thumbnail", b"private")?;
        for dir in [&root, &path] {
            assert_eq!(fs::metadata(dir)?.permissions().mode() & 0o777, 0o700);
        }
        let other = Uuid::new_v4();
        assert!(!prepare_library_assets(home.directory(), other)?.exists("thumbnail"));
        let workspace = profile.path().join("workspace");
        fs::create_dir_all(&workspace)?;
        let alias = Uuid::new_v4();
        symlink(&workspace, root.join(alias.to_string()))?;
        assert!(prepare_library_assets(home.directory(), alias).is_err());
        Ok(())
    }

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
            ("knowledge.db", ""),
            ("knowledge.db-journal", ""),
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
