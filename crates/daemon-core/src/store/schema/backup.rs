//! Private, standalone SQLite snapshots made before forward migrations.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Context;
use cap_std::fs::Dir;
use metheus_private_fs::open_dir;
use rusqlite::backup::{Backup, StepResult};
use rusqlite::{Connection, ErrorCode, OpenFlags, ffi};
use tempfile::{Builder, TempPath};

use crate::instance::{
    database_backup_path, prepare_database_backups, tighten_database_backup_permissions,
};

const STAGING: &str = ".metheus.sqlite3.pre-upgrade.tmp";
const RETRY_TIMEOUT: Duration = Duration::from_secs(1);
const RETRY_DELAY: Duration = Duration::from_millis(50);

/// Static operation context that can be logged separately from the underlying error.
#[derive(Debug)]
pub(crate) struct BackupOperation(pub(crate) &'static str);

impl fmt::Display for BackupOperation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

fn database_parent(database: &Path) -> &Path {
    database
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

pub(super) fn tighten_existing_permissions(database: &Path) -> anyhow::Result<()> {
    tighten_database_backup_permissions(database_parent(database))
        .context(BackupOperation("tighten existing backup permissions"))
}

/// Returns only a newly published snapshot. A prior upgrade's snapshot must
/// survive even if this attempt rolls back.
///
/// # Errors
/// Returns an error if SQLite cannot copy the database or the snapshot cannot be persisted.
pub(super) fn create(db: &Connection, database: &Path) -> anyhow::Result<Option<PathBuf>> {
    let parent = database_parent(database);
    let directory =
        prepare_database_backups(parent).context(BackupOperation("prepare backup directory"))?;
    let path = database_backup_path(parent);
    match path.symlink_metadata() {
        Ok(metadata) if metadata.is_file() => return Ok(None),
        Ok(_) => {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists))
                .context(BackupOperation("check existing backup"));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context(BackupOperation("check existing backup")),
    }
    // Make the directory entry durable before publishing any snapshot inside it.
    sync_directory(parent).context(BackupOperation("sync database directory"))?;
    // Use normal file attributes so the published snapshot is never marked temporary on Windows.
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    // The daemon holds the home lock. A prior process may have died before publication.
    remove(&directory.join(STAGING));
    let (file, temp) = Builder::new()
        .prefix(STAGING)
        .rand_bytes(0)
        .make_in(&directory, |path| options.open(path))
        .context(BackupOperation("create temporary backup"))?
        .into_parts();
    let snapshot = write_snapshot(db, &file, &temp);
    drop(file);
    if let Err(error) = snapshot {
        discard_temp(temp);
        return Err(error);
    }

    publish(temp, &path, || sync_directory(&directory))?;
    // A process killed after commit cannot report a startup error.
    tracing::info!(backup_path = %path.display(), "Database upgrade backup created");
    Ok(Some(path))
}

fn write_snapshot(db: &Connection, file: &File, path: &Path) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Restore owner permissions if the umask masked them at creation.
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .context(BackupOperation("set temporary backup permissions"))?;
    }
    let mut destination = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .context(BackupOperation("open temporary backup"))?;
    // This file is worthless until published, so don't risk leaving its journal
    // beside it if the process is killed during the copy.
    destination
        .execute_batch("PRAGMA journal_mode = MEMORY")
        .context(BackupOperation("configure temporary backup"))?;
    copy_database(db, &mut destination).context(BackupOperation("copy SQLite database"))?;
    destination
        .close()
        .map_err(|(_, error)| error)
        .context(BackupOperation("close temporary backup"))?;
    file.sync_all()
        .context(BackupOperation("sync temporary backup"))
}

pub(super) fn publish(
    mut temp: TempPath,
    path: &Path,
    sync: impl Fn() -> io::Result<()>,
) -> anyhow::Result<()> {
    if let Err(error) = rename_noreplace(&temp, path) {
        discard_temp(temp);
        return Err(error).context(BackupOperation("rename temporary backup"));
    }
    temp.disable_cleanup(true);
    if let Err(error) = sync() {
        match fs::remove_file(path) {
            Ok(()) => log_cleanup_failure(path, "sync backup removal", sync()),
            Err(error) => log_cleanup_failure(path, "remove published backup", Err(error)),
        }
        return Err(error).context(BackupOperation("sync backup directory"));
    }
    Ok(())
}

/// Discard the upgrade snapshot once the local API is serving. A failed removal
/// leaves it in place for the next successful startup to retry. Delete through
/// the locked home's handle, in case another home has since taken its path.
/// `path` only names the home in logs.
pub fn discard_upgrade_backup(home: &Dir, path: &Path) {
    let snapshot = database_backup_path(path);
    let directory = database_parent(&snapshot);
    let backups = match open_dir(home, directory.file_name().expect("backup directory name")) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => {
            return log_cleanup_failure(directory, "open backup directory", Err(error));
        }
        Ok(backups) => backups,
    };
    for path in [&snapshot.with_file_name(STAGING), &snapshot] {
        match backups.remove_file(path.file_name().expect("backup filename")) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                log_cleanup_failure(path, "remove published backup", Err(error));
            }
            _ => {}
        }
    }
    // A deleted snapshot must not reappear after a power loss.
    #[cfg(unix)]
    log_cleanup_failure(
        directory,
        "sync backup removal",
        // Linux opens `backups` with O_PATH, which can't be synced.
        backups
            .open(".")
            .and_then(|directory| sync_opened(&directory.into_std())),
    );
}

pub(super) fn remove(path: &Path) -> bool {
    match fs::remove_file(path) {
        Ok(()) => {
            log_cleanup_failure(
                path,
                "sync backup removal",
                sync_directory(database_parent(path)),
            );
            true
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => true,
        Err(error) => {
            log_cleanup_failure(path, "remove published backup", Err(error));
            false
        }
    }
}

fn discard_temp(temp: TempPath) {
    let path = temp.to_path_buf();
    log_cleanup_failure(&path, "remove temporary backup", temp.close());
}

fn log_cleanup_failure(path: &Path, operation: &'static str, result: io::Result<()>) {
    if let Err(error) = result {
        tracing::warn!(
            error_code = "database_backup_cleanup_failed",
            operation,
            backup_path = %path.display(),
            io_kind = ?error.kind(),
            "Could not clean up database backup"
        );
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};

    renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)?;
    Ok(())
}

#[cfg(windows)]
fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

    // Get an extended-length absolute path for both names in the same directory.
    let from = from.canonicalize()?;
    let to = from.with_file_name(to.file_name().expect("backup path has a filename"));
    let wide_path = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    };
    let from = wide_path(&from);
    let to = wide_path(&to);
    // SAFETY: The buffers are NUL-terminated and live for the entire call. Zero flags
    // require a same-volume move and disallow replacing an existing destination.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn rename_noreplace(_from: &Path, _to: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

fn copy_database(source: &Connection, destination: &mut Connection) -> anyhow::Result<()> {
    let source_timeout: u64 = source.pragma_query_value(None, "busy_timeout", |row| row.get(0))?;
    // Own the lock waits in the retry loop. SQLite's busy handlers can wait five
    // seconds inside a single step on either connection.
    destination.busy_timeout(Duration::ZERO)?;
    source.busy_timeout(Duration::ZERO)?;
    let copied = retry_copy(source, destination);
    let restored = source.busy_timeout(Duration::from_millis(source_timeout));
    copied.and(restored.map_err(Into::into))
}

fn retry_copy(source: &Connection, destination: &mut Connection) -> anyhow::Result<()> {
    let deadline = Instant::now() + RETRY_TIMEOUT;
    loop {
        // One step keeps a single source read lock. A fresh handle also retries extended lock errors.
        let error = match Backup::new(source, destination).and_then(|backup| backup.step(-1)) {
            Ok(StepResult::Done) => return Ok(()),
            Ok(StepResult::Busy) => {
                rusqlite::Error::SqliteFailure(ffi::Error::new(ffi::SQLITE_BUSY), None)
            }
            Ok(StepResult::Locked) => {
                rusqlite::Error::SqliteFailure(ffi::Error::new(ffi::SQLITE_LOCKED), None)
            }
            Ok(status) => anyhow::bail!("unexpected SQLite online backup status: {status:?}"),
            Err(error) => error,
        };
        if !matches!(
            error.sqlite_error_code(),
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
        ) {
            return Err(error.into());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        thread::sleep(RETRY_DELAY.min(remaining));
        if Instant::now() >= deadline {
            return Err(error.into());
        }
    }
}

fn sync_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    return sync_opened(&File::open(path)?);
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

#[cfg(unix)]
fn sync_opened(directory: &File) -> io::Result<()> {
    match directory.sync_all() {
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
            ) =>
        {
            Ok(())
        }
        result => result,
    }
}
