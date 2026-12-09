//! Verify, stage, and swap a standalone release on the executable's filesystem.

use std::fs::{self, File};
use std::io;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use flate2::read::GzDecoder;
use minisign_verify::PublicKey;
use semver::Version;
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use super::{ARCHIVE_LIMIT, InstallError, archive_name, verify_archive};
use crate::logging;
use crate::recall_assets::MODEL_DIRECTORY;

const EXECUTABLE: &str = "metheus-agent-daemon";
const PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(10);
const PREFLIGHT_OUTPUT_LIMIT: u64 = 1024;

pub(super) struct Installer {
    pub(super) executable: PathBuf,
    pub(super) update_bundled_model: bool,
    pub(super) public_key: PublicKey,
    pub(super) target: &'static str,
}

impl Installer {
    pub(super) async fn install(
        self: Arc<Self>,
        cache: PathBuf,
        version: Version,
    ) -> Result<(), InstallError> {
        let staged = tokio::task::spawn_blocking({
            let installer = self.clone();
            let version = version.clone();
            move || installer.stage(&cache, &version)
        })
        .await
        .context("join update extraction task")
        .map_err(InstallError::Failed)??;
        preflight(&staged.path().join(EXECUTABLE), &version)
            .await
            .map_err(InstallError::Preflight)?;
        tokio::task::spawn_blocking(move || {
            let model = self
                .update_bundled_model
                .then(|| self.executable.with_file_name(MODEL_DIRECTORY));
            swap(&self.executable, model.as_deref(), staged)
        })
        .await
        .context("join update swap task")
        .and_then(|result| result)
        .map_err(InstallError::Failed)
    }

    fn stage(&self, cache: &Path, version: &Version) -> Result<TempDir, InstallError> {
        let archive = verify_archive(
            &self.public_key,
            cache,
            version,
            &archive_name(version, self.target),
        )
        .context("reverify the cached daemon archive")
        .map_err(|error| {
            if let Err(cleanup) = fs::remove_dir_all(cache)
                && cleanup.kind() != io::ErrorKind::NotFound
            {
                logging::failure(
                    "self_update_cache_cleanup_failed",
                    "Could not remove rejected Agent Daemon update files",
                    &cleanup.into(),
                );
            }
            InstallError::CacheRejected(error)
        })?;
        self.extract_to_staging(archive)
            .map_err(InstallError::Failed)
    }

    fn extract_to_staging(&self, archive: File) -> Result<TempDir> {
        let directory = self
            .executable
            .parent()
            .context("locate install directory")?;
        let mut staging = tempfile::Builder::new();
        staging.prefix(".metheus-update-");
        #[cfg(unix)]
        staging.permissions(fs::Permissions::from_mode(0o700));
        let staging = staging
            .tempdir_in(directory)
            .context("create staging directory beside daemon executable")?;
        extract(archive, staging.path()).context("extract verified daemon archive")?;
        Ok(staging)
    }
}

fn extract(archive: File, staging: &Path) -> Result<()> {
    let mut archive = tar::Archive::new(GzDecoder::new(archive));
    let mut remaining = ARCHIVE_LIMIT;
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?;
        let mut parts = path.components();
        let kind = entry.header().entry_type();
        let root = parts.next();
        let valid = (root == Some(Component::Normal(EXECUTABLE.as_ref()))
            && kind.is_file()
            && parts.clone().next().is_none())
            || (root == Some(Component::Normal(MODEL_DIRECTORY.as_ref()))
                && (kind.is_dir() || (kind.is_file() && parts.clone().next().is_some()))
                && parts.all(|part| matches!(part, Component::Normal(_))));
        ensure!(valid, "unexpected daemon archive entry {}", path.display());
        let destination = staging.join(path);
        if kind.is_dir() {
            fs::create_dir_all(destination)?;
        } else {
            remaining = remaining
                .checked_sub(entry.size())
                .context("extracted archive exceeds size limit")?;
            fs::create_dir_all(
                destination
                    .parent()
                    .context("locate archive entry parent")?,
            )?;
            let mut file = File::create_new(destination)?;
            ensure!(
                io::copy(&mut entry, &mut file)? == entry.size(),
                "truncated daemon archive entry"
            );
            #[cfg(unix)]
            file.set_permissions(fs::Permissions::from_mode(entry.header().mode()? & 0o777))?;
        }
    }
    ensure!(
        staging.join(EXECUTABLE).is_file(),
        "daemon archive is missing its executable"
    );
    Ok(())
}

async fn preflight(executable: &Path, version: &Version) -> Result<()> {
    let mut child = Command::new(executable)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("run the staged executable with --version")?;
    let stdout = child.stdout.take().context("open preflight output pipe")?;
    tokio::time::timeout(PREFLIGHT_TIMEOUT, async {
        let mut output = Vec::new();
        stdout
            .take(PREFLIGHT_OUTPUT_LIMIT)
            .read_to_end(&mut output)
            .await?;
        ensure!(
            output.len() < PREFLIGHT_OUTPUT_LIMIT as usize,
            "preflight output exceeds size limit"
        );
        let status = child.wait().await?;
        ensure!(status.success(), "preflight exited with {status}");
        ensure!(
            std::str::from_utf8(&output)?.trim() == version.to_string(),
            "preflight did not report {version}"
        );
        Ok(())
    })
    .await
    .context("preflight timed out")?
}

fn swap(executable: &Path, model: Option<&Path>, staging: TempDir) -> Result<()> {
    let executable_old = backup_path(executable);
    let model_old = model.map(backup_path);
    let staged_executable = staging.path().join(EXECUTABLE);
    let staged_model = staging.path().join(MODEL_DIRECTORY);
    let model_swap = match model.zip(model_old.as_deref()) {
        Some((model, backup)) if is_directory(model)? => {
            ensure!(
                backup != executable,
                "daemon executable occupies the Recall model backup path"
            );
            ensure!(
                staged_model.is_dir(),
                "daemon archive is missing its bundled Recall model"
            );
            Some((model, backup))
        }
        _ => None,
    };

    // The staging directory keeps prior backups on the same filesystem until the swap commits.
    let prior_executable = staging.path().join("previous-executable.old");
    let prior_model = staging.path().join("previous-model.old");
    let mut renames = Vec::new();
    ensure!(
        !is_directory(&executable_old)?,
        "daemon executable backup is a directory"
    );
    if exists(&executable_old)? {
        renames.push((executable_old.as_path(), prior_executable.as_path()));
    }
    if let Some(backup) = model_old
        .as_deref()
        .filter(|backup| *backup != executable && *backup != executable_old)
        && exists(backup)?
    {
        renames.push((backup, prior_model.as_path()));
    }
    renames.push((executable, executable_old.as_path()));
    renames.extend(model_swap);
    renames.push((staged_executable.as_path(), executable));
    renames.extend(model_swap.map(|(model, _)| (staged_model.as_path(), model)));
    for (index, &(source, destination)) in renames.iter().enumerate() {
        if let Err(error) = rename(source, destination) {
            let mut restored = true;
            for &(source, destination) in renames[..index].iter().rev() {
                if let Err(error) = rename(destination, source) {
                    restored = false;
                    logging::failure(
                        "update_install_failed",
                        "Could not restore previous Agent Daemon file",
                        &error,
                    );
                }
            }
            if !restored {
                let retained = staging.keep();
                return Err(error)
                    .with_context(|| format!("update staging retained at {}", retained.display()));
            }
            return Err(error);
        }
    }
    Ok(())
}

fn backup_path(path: &Path) -> PathBuf {
    let mut backup = path.as_os_str().to_owned();
    backup.push(".old");
    backup.into()
}

fn is_directory(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn rename(source: &Path, destination: &Path) -> Result<()> {
    fs::rename(source, destination)
        .with_context(|| format!("rename {} to {}", source.display(), destination.display()))
}
