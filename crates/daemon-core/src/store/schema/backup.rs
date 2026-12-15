//! Private, standalone SQLite snapshots made before forward migrations.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Context;
use chrono::{NaiveDateTime, Utc};
use rusqlite::backup::{Backup, StepResult};
use rusqlite::{Connection, ErrorCode, OpenFlags, ffi};
use tempfile::{Builder, TempPath};
use uuid::{Uuid, Variant, Version};

use crate::instance::{prepare_database_backups, tighten_database_backup_permissions};

const PREFIX: &str = "metheus.sqlite3.v";
const TIMESTAMP_FORMAT: &str = "%Y%m%dT%H%M%S%.9fZ";
const RETRY_TIMEOUT: Duration = Duration::from_secs(1);
const RETRY_DELAY: Duration = Duration::from_millis(50);
const RETAINED_BACKUPS: usize = 3;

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

/// Publishes a synced snapshot beside an existing versioned database.
///
/// # Errors
/// Returns an error if SQLite cannot copy the database or the snapshot cannot be persisted.
pub(super) fn create(db: &Connection, database: &Path, version: i32) -> anyhow::Result<PathBuf> {
    let parent = database_parent(database);
    let directory =
        prepare_database_backups(parent).context(BackupOperation("prepare backup directory"))?;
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
    let (file, temp) = Builder::new()
        .make_in(&directory, |path| options.open(path))
        .context(BackupOperation("create temporary backup"))?
        .into_parts();
    let snapshot = write_snapshot(db, &file, &temp);
    drop(file);
    if let Err(error) = snapshot {
        discard_temp(temp);
        return Err(error);
    }

    let timestamp = Utc::now().format(TIMESTAMP_FORMAT);
    let suffix = Uuid::new_v4().simple();
    let path = directory.join(format!("{PREFIX}{version}-{timestamp}-{suffix}.bak"));
    publish(temp, &path, || sync_directory(&directory))?;
    Ok(path)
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
    destination
        .pragma_update(None, "secure_delete", true)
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
            "Could not clean up failed database backup"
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
    match fs::File::open(path)?.sync_all() {
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
            ) => {}
        result => return result,
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Retains the three newest automatic snapshots, ordered by the UTC timestamp in their names.
///
/// # Errors
/// Returns an error if a backup directory entry cannot be read or an old snapshot cannot be removed.
pub(super) fn prune(directory: &Path) -> io::Result<()> {
    let mut snapshots = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(timestamp) = name.to_str().and_then(backup_timestamp)
            && entry.file_type()?.is_file()
        {
            snapshots.push((timestamp, name));
        }
    }
    snapshots.sort_unstable_by(|a, b| b.cmp(a));
    for (_, name) in snapshots.into_iter().skip(RETAINED_BACKUPS) {
        fs::remove_file(directory.join(name))?;
    }
    Ok(())
}

fn backup_timestamp(name: &str) -> Option<NaiveDateTime> {
    let (version, rest) = name
        .strip_prefix(PREFIX)?
        .strip_suffix(".bak")?
        .split_once('-')?;
    let (timestamp, suffix) = rest.split_once('-')?;
    if version.starts_with('0')
        || !version.bytes().all(|byte| byte.is_ascii_digit())
        || version.parse::<i32>().ok()? <= 0
        || timestamp.len() != 26
        || suffix.len() != 32
        || !suffix
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    let suffix = Uuid::try_parse(suffix).ok()?;
    if suffix.get_version() != Some(Version::Random) || suffix.get_variant() != Variant::RFC4122 {
        return None;
    }
    let parsed = NaiveDateTime::parse_from_str(timestamp, TIMESTAMP_FORMAT).ok()?;
    (parsed.format(TIMESTAMP_FORMAT).to_string() == timestamp).then_some(parsed)
}
