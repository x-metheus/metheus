use super::Result;
use nix::{
    errno::Errno,
    sys::signal::kill,
    unistd::{Pid, gethostname},
};
use serde_json::{Value, json};
use std::{
    env, fs, io,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};
use uuid::Uuid;

fn directory(parent: &Path, name: &str) -> Result<PathBuf> {
    let path = parent.join(name);
    match fs::DirBuilder::new().mode(0o700).create(&path) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path.symlink_metadata()?.is_dir() => {
        }
        Err(e) => return Err(e.into()),
    }
    Ok(path)
}

// Chromium's SingletonLock is a dangling symlink to hostname-pid. A missing
// process on this host says nothing about a profile locked on another host.
pub(super) fn unlock(profile: &Path) -> Result<()> {
    let lock = profile.join("SingletonLock");
    let target = match lock.read_link() {
        Ok(target) => target,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let (host, pid) = target
        .to_str()
        .and_then(|s| s.rsplit_once('-'))
        .ok_or("invalid lock")?;
    let pid = pid.parse::<i32>()?;
    if gethostname()? != host
        || pid <= 0
        || kill(Pid::from_raw(pid), None) != Err(Errno::ESRCH)
        || lock.read_link()? != target
    {
        return Err("profile locked".into());
    }
    fs::remove_file(lock)?;
    Ok(())
}

pub(in crate::linux) fn clean_stale() {
    let Some(home) = env::var_os("METHEUS_DAEMON_HOME") else {
        return;
    };
    let root = Path::new(&home).join("chromium");
    if !root.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return;
    }
    let Ok(profiles) = fs::read_dir(root) else {
        return;
    };
    for entry in profiles.flatten() {
        if entry.file_type().is_ok_and(|t| t.is_dir())
            && entry
                .file_name()
                .to_str()
                .is_some_and(|name| Uuid::parse_str(name).is_ok())
        {
            let _ = unlock(&entry.path());
        }
    }
}

pub(super) fn prepare(bot: Uuid) -> Result<(PathBuf, fs::File)> {
    let home = fs::canonicalize(env::var_os("METHEUS_DAEMON_HOME").ok_or("missing home")?)?;
    let workspace = fs::canonicalize(env::var_os("METHEUS_WORKSPACE").ok_or("missing workspace")?)?;
    let name = bot.to_string();
    let root = home.join("chromium");
    if root.starts_with(&workspace) || workspace.starts_with(&root) {
        return Err("profile overlaps workspace".into());
    }
    let profile = directory(&directory(&home, "chromium")?, &name)?;
    unlock(&profile)?;
    let downloads = directory(&directory(&workspace, "Downloads")?, &name)?;
    let default = directory(&profile, "Default")?;
    let path = default.join("Preferences");
    let mut prefs = match fs::File::open(&path) {
        Ok(file) => serde_json::from_reader(file)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(e.into()),
    };
    if !prefs.is_object() || !(prefs["download"].is_null() || prefs["download"].is_object()) {
        return Err("invalid Chromium preferences".into());
    }
    prefs["download"]["default_directory"] = serde_json::to_value(&downloads)?;
    prefs["download"]["prompt_for_download"] = Value::Bool(false);
    let file = tempfile::NamedTempFile::new_in(default)?;
    serde_json::to_writer(&file, &prefs)?;
    file.persist(path)?;
    Ok((profile, fs::File::open(downloads)?))
}
