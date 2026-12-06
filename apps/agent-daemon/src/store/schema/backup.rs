//! Private, standalone SQLite snapshots made before forward migrations.

use std::fs::{self, DirBuilder};
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use chrono::{NaiveDateTime, Utc};
use rusqlite::backup::{Backup, StepResult};
use rusqlite::{Connection, ErrorCode, OpenFlags, ffi};
use tempfile::NamedTempFile;
use uuid::Uuid;

const PREFIX: &str = "metheus.sqlite3.v";
const TIMESTAMP_FORMAT: &str = "%Y%m%dT%H%M%S%.9fZ";
const RETRY_TIMEOUT: Duration = Duration::from_secs(1);
const RETRY_DELAY: Duration = Duration::from_millis(50);
const RETAINED_BACKUPS: usize = 3;

/// Publishes a synced snapshot beside an existing versioned database.
///
/// # Errors
/// Returns an error if SQLite cannot copy the database or the snapshot cannot be persisted.
pub(super) fn create(db: &Connection, database: &Path, version: i32) -> anyhow::Result<PathBuf> {
    let parent = database
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let directory = parent.join("backups");
    prepare_directory(&directory)?;
    let temp = NamedTempFile::new_in(&directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    let mut destination =
        Connection::open_with_flags(temp.path(), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    copy_database(db, &mut destination)?;
    destination.close().map_err(|(_, error)| error)?;
    temp.as_file().sync_all()?;

    let timestamp = Utc::now().format(TIMESTAMP_FORMAT);
    let suffix = Uuid::new_v4().simple();
    let path = directory.join(format!("{PREFIX}{version}-{timestamp}-{suffix}.bak"));
    // Close the temporary handle before publishing it without replacing an existing file.
    temp.into_temp_path()
        .persist_noclobber(&path)
        .map_err(|error| error.error)?;
    if let Err(error) = sync_directory(&directory).and_then(|()| sync_directory(parent)) {
        let _ = fs::remove_file(&path);
        return Err(error.into());
    }
    Ok(path)
}

fn prepare_directory(path: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(false);
    match builder.create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => {}
        Err(error) => return Err(error),
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn copy_database(source: &Connection, destination: &mut Connection) -> anyhow::Result<()> {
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
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero()
            || !matches!(
                error.sqlite_error_code(),
                Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
            )
        {
            return Err(error.into());
        }
        thread::sleep(RETRY_DELAY.min(remaining));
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
    NaiveDateTime::parse_from_str(timestamp, TIMESTAMP_FORMAT).ok()
}
