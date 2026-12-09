//! Verified desktop update cache and its main WebView state.

use std::{
    fs::{self, File},
    future::Future,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use metheus_protocol::ShellProblem::{
    ShellUpdateCheckFailed, ShellUpdateDownloadFailed, ShellUpdateInstallFailed,
    ShellUpdateUnavailable,
};
use semver::Version;
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::{AppHandle, EventTarget, Manager, Runtime, State, Webview};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_updater::{Update, Updater, UpdaterExt};
use tauri_specta::Event;
use tokio::{
    sync::watch,
    time::{Instant, MissedTickBehavior},
};

use crate::{
    agent_daemon::{
        EffectiveLifecycleMode, LocalDaemon, LocalLifecycleMode, ManagedStopOutcome,
        ManagedUpdateStop,
    },
    daemon_proxy::require_main,
    install_record::{self, InstallLock, InstallRecord},
    shell_error::ShellError,
    RESTART_EXIT_CODE,
};

const MANIFEST: &str = "manifest.json";
const PACKAGE: &str = "package";
const STAGING_PREFIX: &str = ".download-";
const FIRST_CHECK_DELAY: Duration = Duration::from_secs(15);
const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(super) struct ReadyUpdate {
    version: String,
    /// Unsigned release metadata for compatibility messages.
    protocol_version: Option<u32>,
    /// Unsigned minimum Agent Daemon protocol accepted by this release.
    min_daemon_protocol: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum UpdateActivity {
    Idle,
    UpToDate,
    Checking,
    Downloading { version: String },
    Error { error: ShellError },
}

#[derive(Debug, Clone, Serialize, Type)]
pub(super) struct UpdateState {
    activity: UpdateActivity,
    /// A check or a failed replacement can coexist with a previously verified release.
    ready: Option<ReadyUpdate>,
    recovery: Option<InstallRecovery>,
}

#[derive(Debug, Clone, Serialize, Type)]
struct InstallRecovery {
    notice: InstallRecoveryNotice,
    error: Option<ShellError>,
    #[serde(skip)]
    record: InstallRecord,
    #[serde(skip)]
    revision: Option<uuid::Uuid>,
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
enum InstallRecoveryNotice {
    UpdateFailed { version: String },
    ManualDaemonStopped,
    UpdateFailedAndDaemonStopped { version: String },
    DaemonRecoveryFailed,
}

#[derive(Debug, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub(super) enum InstallRecoveryAction {
    Start,
    Dismiss,
}

fn scan_install_recovery(
    lock: &mut InstallLock,
    running_version: &str,
    mode: impl FnOnce() -> Result<EffectiveLifecycleMode, ShellError>,
    restart: impl FnOnce() -> Result<(), ShellError>,
) -> Result<Option<InstallRecovery>, ShellError> {
    let Some(record) = lock.read().map_err(install_failed)? else {
        return Ok(None);
    };
    let failed_version =
        (running_version == record.from_version).then(|| record.target_version.clone());
    let (manual_daemon_stopped, error) = if record.daemon_stopped {
        match mode() {
            Ok(EffectiveLifecycleMode::Configured(LocalLifecycleMode::Manual)) => (true, None),
            Ok(EffectiveLifecycleMode::Configured(LocalLifecycleMode::Background))
                if failed_version.is_none() =>
            {
                (false, restart().err())
            }
            Ok(_) => (false, None),
            Err(error) => (false, Some(error)),
        }
    } else {
        (false, None)
    };
    let notice = match (failed_version, manual_daemon_stopped) {
        (Some(version), false) => InstallRecoveryNotice::UpdateFailed { version },
        (None, true) => InstallRecoveryNotice::ManualDaemonStopped,
        (Some(version), true) => InstallRecoveryNotice::UpdateFailedAndDaemonStopped { version },
        (None, false) if error.is_some() => InstallRecoveryNotice::DaemonRecoveryFailed,
        (None, false) => {
            lock.clear().map_err(install_failed)?;
            return Ok(None);
        }
    };
    Ok(Some(InstallRecovery {
        notice,
        error,
        record,
        revision: lock.revision().map_err(install_failed)?,
    }))
}

impl InstallRecovery {
    fn resolve(
        &self,
        lock: &mut InstallLock,
        action: InstallRecoveryAction,
        spawn: impl FnOnce() -> Result<(), ShellError>,
    ) -> Result<(), ShellError> {
        if !lock
            .is_current(self.revision, &self.record)
            .map_err(install_failed)?
        {
            return Ok(());
        }
        if matches!(action, InstallRecoveryAction::Start) {
            if !matches!(
                self.notice,
                InstallRecoveryNotice::ManualDaemonStopped
                    | InstallRecoveryNotice::UpdateFailedAndDaemonStopped { .. }
            ) {
                return Err(install_failed("No stopped Agent Daemon to start"));
            }
            spawn()?;
        }
        lock.clear().map_err(install_failed)
    }
}

#[derive(Clone, Serialize, Type, Event)]
#[serde(transparent)]
pub(super) struct UpdateStateChanged(UpdateState);

/// Pins the exact manifest and verified bytes for an offline install.
#[must_use]
pub(super) struct VerifiedUpdate {
    pub(super) update: Update,
    pub(super) bytes: Vec<u8>,
}

impl VerifiedUpdate {
    fn ready(&self) -> ReadyUpdate {
        let read_protocol = |field: &str| {
            self.update.raw_json[field]
                .as_u64()
                .and_then(|version| version.try_into().ok())
        };
        ReadyUpdate {
            version: self.update.version.clone(),
            protocol_version: read_protocol("protocolVersion"),
            min_daemon_protocol: read_protocol("minDaemonProtocol"),
        }
    }

    fn store(&self, directory: &Path) -> io::Result<()> {
        fs::create_dir_all(directory)?;
        let staging = tempfile::Builder::new()
            .prefix(STAGING_PREFIX)
            .tempdir_in(directory)?;
        let mut package = File::create(staging.path().join(PACKAGE))?;
        package.write_all(&self.bytes)?;
        package.sync_all()?;
        drop(package);
        let manifest = File::create(staging.path().join(MANIFEST))?;
        serde_json::to_writer(&manifest, &self.update.raw_json)?;
        manifest.sync_all()?;
        drop(manifest);
        let destination = directory.join(&self.update.version);
        // Both files become visible together. Keep the previous version until this rename succeeds.
        fs::rename(staging.path(), &destination)?;
        match cached_versions(directory) {
            Ok(versions) => {
                for (_, path) in versions {
                    if path != destination {
                        discard(&path);
                    }
                }
            }
            Err(error) => tracing::warn!(%error, "Could not remove older cached updates"),
        }
        Ok(())
    }
}

enum CheckTrigger<'a> {
    Manual,
    Automatic(&'a mut watch::Receiver<bool>),
}

impl CheckTrigger<'_> {
    async fn request<T>(
        &mut self,
        request: impl Future<Output = Result<T, ShellError>>,
    ) -> Result<Option<T>, ShellError> {
        match self {
            Self::Manual => request.await.map(Some),
            Self::Automatic(preference) => tokio::select! {
                biased;
                // Check before polling each request. Cache operations finish under the lock.
                _ = preference.changed() => Ok(None),
                result = request => result.map(Some),
            },
        }
    }
}

enum CheckOutcome {
    UpToDate,
    Ready(ReadyUpdate),
    Cancelled,
}

#[derive(Default)]
enum InstallPhase {
    #[default]
    Idle,
    Installing,
    Restarting {
        _launch_lock: InstallLock,
    },
    Exiting,
}

#[derive(Default)]
struct InstallProgress(Mutex<InstallPhase>);

impl InstallProgress {
    fn begin(&self) -> Option<Installing<'_>> {
        let mut phase = self.0.lock().expect("install progress lock poisoned");
        if !matches!(*phase, InstallPhase::Idle) {
            return None;
        }
        *phase = InstallPhase::Installing;
        Some(Installing { progress: self })
    }

    fn blocks_close(&self) -> bool {
        let phase = self.0.lock().expect("install progress lock poisoned");
        matches!(
            *phase,
            InstallPhase::Installing | InstallPhase::Restarting { .. }
        )
    }

    fn request_exit(&self, code: Option<i32>) -> bool {
        let mut phase = self.0.lock().expect("install progress lock poisoned");
        match *phase {
            InstallPhase::Installing => false,
            // Keep the launch lock through the ordinary shutdown-on-exit handler.
            InstallPhase::Restarting { .. } => code == Some(RESTART_EXIT_CODE),
            InstallPhase::Idle | InstallPhase::Exiting => {
                *phase = InstallPhase::Exiting;
                true
            }
        }
    }
}

struct Installing<'a> {
    progress: &'a InstallProgress,
}

impl Installing<'_> {
    fn restart(self, launch_lock: InstallLock) {
        *self
            .progress
            .0
            .lock()
            .expect("install progress lock poisoned") = InstallPhase::Restarting {
            _launch_lock: launch_lock,
        };
    }
}

impl Drop for Installing<'_> {
    fn drop(&mut self) {
        let mut phase = self
            .progress
            .0
            .lock()
            .expect("install progress lock poisoned");
        if matches!(*phase, InstallPhase::Installing) {
            *phase = InstallPhase::Idle;
        }
    }
}

pub(super) struct AppUpdates {
    directory: Result<PathBuf, ShellError>,
    automatic_checks: watch::Sender<bool>,
    operation: tokio::sync::Mutex<()>,
    install: InstallProgress,
    state: Mutex<UpdateState>,
}

impl AppUpdates {
    fn new(directory: Result<PathBuf, ShellError>) -> Self {
        Self {
            directory,
            // Wait for the main WebView to restore its desktop-local preference.
            automatic_checks: watch::Sender::new(false),
            operation: tokio::sync::Mutex::new(()),
            install: InstallProgress::default(),
            state: Mutex::new(UpdateState {
                activity: UpdateActivity::Idle,
                ready: None,
                recovery: None,
            }),
        }
    }

    pub(super) fn blocks_close(&self) -> bool {
        self.install.blocks_close()
    }

    pub(super) fn request_exit(&self, code: Option<i32>) -> bool {
        self.install.request_exit(code)
    }

    pub(super) fn state(&self) -> UpdateState {
        self.state
            .lock()
            .expect("update state lock poisoned")
            .clone()
    }

    fn change(&self, change: impl FnOnce(&mut UpdateState), notify: &mut impl FnMut(UpdateState)) {
        let snapshot = {
            let mut state = self.state.lock().expect("update state lock poisoned");
            change(&mut state);
            state.clone()
        };
        notify(snapshot);
    }

    /// Run a manual feed check and prepare its release in the cache.
    ///
    /// Errors are returned to the caller and published with the latest ready release, if any.
    pub(super) async fn check(
        &self,
        updater: tauri_plugin_updater::Result<Updater>,
        notify: impl FnMut(UpdateState),
    ) -> Result<(), ShellError> {
        self.run_check(updater, CheckTrigger::Manual, notify).await
    }

    async fn run_check(
        &self,
        updater: tauri_plugin_updater::Result<Updater>,
        trigger: CheckTrigger<'_>,
        mut notify: impl FnMut(UpdateState),
    ) -> Result<(), ShellError> {
        let _operation = self.operation.lock().await;
        let automatic = matches!(trigger, CheckTrigger::Automatic(_));
        if let CheckTrigger::Automatic(preference) = &trigger {
            // The preference can change while a manual check owns the operation lock.
            if !*preference.borrow() || preference.has_changed().unwrap_or(true) {
                return Ok(());
            }
        }
        let previous_activity = self.state().activity;
        self.change(
            |state| state.activity = UpdateActivity::Checking,
            &mut notify,
        );
        let result = self.check_and_cache(updater, trigger, &mut notify).await;
        self.change(
            |state| {
                state.activity = match &result {
                    Ok(CheckOutcome::UpToDate) => UpdateActivity::UpToDate,
                    Ok(CheckOutcome::Ready(ready)) => {
                        state.ready = Some(ready.clone());
                        UpdateActivity::Idle
                    }
                    Ok(CheckOutcome::Cancelled) => previous_activity,
                    Err(_) if automatic => previous_activity,
                    Err(error) => UpdateActivity::Error {
                        error: error.clone(),
                    },
                };
            },
            &mut notify,
        );
        result.map(drop)
    }

    async fn check_and_cache(
        &self,
        updater: tauri_plugin_updater::Result<Updater>,
        mut trigger: CheckTrigger<'_>,
        notify: &mut impl FnMut(UpdateState),
    ) -> Result<CheckOutcome, ShellError> {
        let updater = Arc::new(updater.map_err(check_failed)?);
        // Re-verify the cache even when the feed is unavailable.
        let cached = self
            .read_cache(Arc::clone(&updater))
            .await
            .map(|cached| cached.map(|verified| verified.ready()));
        self.change(
            |state| state.ready = cached.as_ref().ok().cloned().flatten(),
            notify,
        );

        let release = trigger
            .request(async { updater.check().await.map_err(check_failed) })
            .await?;
        let mut update = match release {
            Some(Some(update)) => update,
            Some(None) => return Ok(CheckOutcome::UpToDate),
            None => return Ok(CheckOutcome::Cancelled),
        };
        if let Some(ready) = cached?.filter(|ready| ready.version == update.version) {
            return Ok(CheckOutcome::Ready(ready));
        }
        let directory = self.directory.clone()?;
        self.change(
            |state| {
                state.activity = UpdateActivity::Downloading {
                    version: update.version.clone(),
                }
            },
            notify,
        );

        // Use the same version-bound verification for the download and subsequent offline restore.
        let restored = updater
            .restore_update(update.raw_json.take())
            .map_err(download_failed)?;
        let update =
            restored.ok_or_else(|| download_failed("Release no longer qualifies as an update"))?;
        let Some(bytes) = trigger
            .request(async {
                update
                    .download(|_, _| {}, || {})
                    .await
                    .map_err(download_failed)
            })
            .await?
        else {
            return Ok(CheckOutcome::Cancelled);
        };
        let verified = VerifiedUpdate { update, bytes };
        let ready = verified.ready();
        tokio::task::spawn_blocking(move || verified.store(&directory))
            .await
            .expect("update cache writer panicked")
            .map_err(download_failed)?;
        Ok(CheckOutcome::Ready(ready))
    }

    /// Restore and re-verify a cached release without requesting the feed or package.
    ///
    /// Returns `None` for missing, outdated or invalid updates and removes invalid entries.
    pub(super) async fn restore(
        &self,
        updater: Updater,
        notify: impl FnMut(UpdateState),
    ) -> Result<Option<VerifiedUpdate>, ShellError> {
        let _operation = self.operation.lock().await;
        self.restore_and_publish(updater, notify).await
    }

    /// Pin the requested release offline and serialize its installation with cache replacement.
    pub(super) async fn install_cached<F>(
        &self,
        updater: Updater,
        version: &str,
        notify: impl FnMut(UpdateState),
        install: impl FnOnce(VerifiedUpdate) -> F,
    ) -> Result<(), ShellError>
    where
        F: Future<Output = Result<(), ShellError>>,
    {
        let _operation = self.operation.lock().await;
        let verified = self
            .restore_and_publish(updater, notify)
            .await?
            .filter(|verified| verified.update.version == version)
            .ok_or_else(|| {
                ShellError::new(
                    ShellUpdateUnavailable,
                    "The requested app update is not in the verified cache",
                )
            })?;
        install(verified).await
    }

    async fn restore_and_publish(
        &self,
        updater: Updater,
        mut notify: impl FnMut(UpdateState),
    ) -> Result<Option<VerifiedUpdate>, ShellError> {
        let result = self.read_cache(Arc::new(updater)).await;
        let ready = result
            .as_ref()
            .ok()
            .and_then(|cached| cached.as_ref().map(VerifiedUpdate::ready));
        self.change(|state| state.ready = ready, &mut notify);
        result
    }

    async fn read_cache(
        &self,
        updater: Arc<Updater>,
    ) -> Result<Option<VerifiedUpdate>, ShellError> {
        let directory = self.directory.clone()?;
        tokio::task::spawn_blocking(move || restore_cache(&directory, &updater))
            .await
            .expect("update cache reader panicked")
            .map_err(download_failed)
    }
}

fn restore_cache(directory: &Path, updater: &Updater) -> io::Result<Option<VerifiedUpdate>> {
    let mut versions = cached_versions(directory)?;
    // A process exit between renaming and pruning may leave more than one complete version.
    // Prefer the newest one that still verifies.
    while let Some((version, path)) = versions.pop() {
        match restore_version(updater, &version, &path) {
            Ok(Some(verified)) => {
                for (_, older) in versions {
                    discard(&older);
                }
                return Ok(Some(verified));
            }
            Ok(None) => {}
            Err(error) => tracing::warn!(%error, %version, "Discarding an invalid cached update"),
        }
        discard(&path);
    }
    Ok(None)
}

fn restore_version(
    updater: &Updater,
    version: &Version,
    directory: &Path,
) -> io::Result<Option<VerifiedUpdate>> {
    let manifest = serde_json::from_reader(open_cache_file(&directory.join(MANIFEST))?)?;
    let Some(update) = updater.restore_update(manifest).map_err(io::Error::other)? else {
        return Ok(None);
    };
    if update.version != version.to_string() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Manifest does not match its cache directory",
        ));
    }
    let mut bytes = Vec::new();
    open_cache_file(&directory.join(PACKAGE))?.read_to_end(&mut bytes)?;
    update.verify(&bytes).map_err(io::Error::other)?;
    Ok(Some(VerifiedUpdate { update, bytes }))
}

fn open_cache_file(path: &Path) -> io::Result<File> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Cached update entry is not a regular file",
        ));
    }
    File::open(path)
}

fn cached_versions(directory: &Path) -> io::Result<Vec<(Version, PathBuf)>> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut versions = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with(STAGING_PREFIX) {
            discard(&entry.path());
        } else if let Ok(version) = Version::parse(name) {
            if entry.file_type()?.is_dir() {
                versions.push((version, entry.path()));
            } else {
                discard(&entry.path());
            }
        }
    }
    versions.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
    Ok(versions)
}

fn discard(path: &Path) {
    let result = fs::symlink_metadata(path).and_then(|metadata| {
        if metadata.is_dir() {
            fs::remove_dir_all(path)
        } else {
            fs::remove_file(path)
        }
    });
    if let Err(error) = result {
        if error.kind() != io::ErrorKind::NotFound {
            tracing::warn!(%error, "Could not remove a cached update entry");
        }
    }
}

fn check_failed(error: tauri_plugin_updater::Error) -> ShellError {
    ShellError::new(ShellUpdateCheckFailed, "Could not check for app updates").detail(error)
}

fn download_failed(error: impl std::fmt::Display) -> ShellError {
    ShellError::new(
        ShellUpdateDownloadFailed,
        "Could not download or cache the app update",
    )
    .detail(error)
}

fn install_failed(error: impl std::fmt::Display) -> ShellError {
    ShellError::new(
        ShellUpdateInstallFailed,
        "Could not verify and install the app update",
    )
    .detail(error)
}

fn updater<R: Runtime>(app: &AppHandle<R>) -> tauri_plugin_updater::Result<Updater> {
    let timeout = Duration::from_secs(30);
    app.updater_builder()
        .configure_client(move |client| client.connect_timeout(timeout).read_timeout(timeout))
        .build()
}

fn publish<R: Runtime>(app: &AppHandle<R>, state: UpdateState) {
    let _ = UpdateStateChanged(state).emit_to(app, EventTarget::webview("main"));
}

async fn run_schedule<F: Future<Output = ()>>(
    started: Instant,
    mut preference: watch::Receiver<bool>,
    mut check: impl FnMut(watch::Receiver<bool>) -> F,
) {
    let mut ticks = tokio::time::interval_at(started + FIRST_CHECK_DELAY, CHECK_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    while preference.wait_for(|enabled| *enabled).await.is_ok() {
        tokio::select! {
            biased;
            change = preference.changed() => {
                if change.is_err() {
                    return;
                }
            }
            _ = ticks.tick() => check(preference.clone()).await,
        }
    }
}

async fn initialize_recovery<R: Runtime>(app: &AppHandle<R>) -> Result<bool, ShellError> {
    let worker = app.clone();
    let scan = tokio::task::spawn_blocking(move || {
        let directory = worker.path().app_local_data_dir().map_err(install_failed)?;
        let Some(mut lock) = install_record::try_lock(&directory).map_err(install_failed)? else {
            return Ok(None);
        };
        let daemon = worker.state::<LocalDaemon>();
        let recovery = scan_install_recovery(
            &mut lock,
            &worker.package_info().version.to_string(),
            || daemon.effective_lifecycle_mode(),
            || daemon.restore_after_update(),
        )?;
        Ok::<_, ShellError>(Some((lock, recovery)))
    })
    .await
    .map_err(install_failed)??;
    let Some((_lock, recovery)) = scan else {
        return Ok(false);
    };
    app.state::<AppUpdates>()
        .change(|state| state.recovery = recovery, &mut |state| {
            publish(app, state)
        });
    Ok(true)
}

pub(super) fn initialize<R: Runtime>(app: &AppHandle<R>) {
    let started = Instant::now();
    let directory = app
        .path()
        .app_cache_dir()
        .map(|directory| directory.join("updates"))
        .map_err(download_failed);
    let updates = AppUpdates::new(directory);
    let preference = updates.automatic_checks.subscribe();
    app.manage(updates);
    let recovery_app = app.clone();
    tauri::async_runtime::spawn(async move {
        let updates = recovery_app.state::<AppUpdates>();
        while !updates.blocks_close() {
            match initialize_recovery(&recovery_app).await {
                Ok(true) => break,
                Ok(false) => {
                    // A concurrent sign-in launch can hold the lock until its daemon is ready.
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(error) => {
                    tracing::warn!(?error, "Could not recover the previous app update");
                    break;
                }
            }
        }
    });
    let scheduler_app = app.clone();
    tauri::async_runtime::spawn(async move {
        run_schedule(started, preference, move |mut preference| {
            let app = scheduler_app.clone();
            async move {
                let result = app
                    .state::<AppUpdates>()
                    .run_check(
                        updater(&app),
                        CheckTrigger::Automatic(&mut preference),
                        |state| {
                            publish(&app, state);
                        },
                    )
                    .await;
                if let Err(error) = result {
                    tracing::warn!(?error, "Automatic app update check failed");
                }
            }
        })
        .await;
    });
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let result = async {
            app.state::<AppUpdates>()
                .restore(updater(&app).map_err(check_failed)?, |state| {
                    publish(&app, state)
                })
                .await
                .map(drop)
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(%error, "Could not restore the cached app update");
        }
    });
}

#[derive(Debug, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub(super) enum AutomaticUpdateChecks {
    Enabled,
    Disabled,
}

#[tauri::command]
#[specta::specta]
pub(super) fn set_automatic_update_checks<R: Runtime>(
    webview: Webview<R>,
    updates: State<'_, AppUpdates>,
    preference: AutomaticUpdateChecks,
) -> Result<(), ShellError> {
    require_main(&webview)?;
    let enabled = matches!(preference, AutomaticUpdateChecks::Enabled);
    updates.automatic_checks.send_if_modified(|current| {
        let changed = *current != enabled;
        *current = enabled;
        changed
    });
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub(super) fn app_update_state<R: Runtime>(
    webview: Webview<R>,
    updates: State<'_, AppUpdates>,
) -> Result<UpdateState, ShellError> {
    require_main(&webview)?;
    Ok(updates.state())
}

#[tauri::command]
#[specta::specta]
pub(super) async fn check_for_app_update<R: Runtime>(
    webview: Webview<R>,
    app: AppHandle<R>,
) -> Result<(), ShellError> {
    require_main(&webview)?;
    check_manually(&app).await
}

pub(super) async fn check_manually<R: Runtime>(app: &AppHandle<R>) -> Result<(), ShellError> {
    app.state::<AppUpdates>()
        .check(updater(app), |state| publish(app, state))
        .await
}

#[derive(Debug, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(super) struct InstallConfirmationLabels {
    title: String,
    message: String,
    manual_message: String,
    cancel: String,
}

impl InstallConfirmationLabels {
    async fn confirm<R: Runtime>(self, app: &AppHandle<R>, mode: EffectiveLifecycleMode) -> bool {
        let message = if mode == EffectiveLifecycleMode::Configured(LocalLifecycleMode::Manual) {
            format!("{}\n\n{}", self.message, self.manual_message)
        } else {
            self.message
        };
        let mut dialog = app
            .dialog()
            .message(message)
            .title(&self.title)
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::OkCancelCustom(
                self.title,
                self.cancel,
            ));
        if let Some(window) = app.get_webview_window("main") {
            dialog = dialog.parent(&window);
        }
        let (send, receive) = tokio::sync::oneshot::channel();
        dialog.show(move |confirmed| {
            let _ = send.send(confirmed);
        });
        receive.await.unwrap_or(false)
    }
}

/// Install the requested release from the verified cache and restart Metheus.
#[tauri::command]
#[specta::specta]
pub(super) async fn install_update<R: Runtime>(
    webview: Webview<R>,
    app: AppHandle<R>,
    updates: State<'_, AppUpdates>,
    version: String,
    confirmation: InstallConfirmationLabels,
) -> Result<(), ShellError> {
    require_main(&webview)?;
    updates
        .install_cached(
            updater(&app).map_err(install_failed)?,
            &version,
            |state| publish(&app, state),
            |verified| async {
                let directory = app.path().app_local_data_dir().map_err(install_failed)?;
                let mut lock = tokio::task::spawn_blocking(move || lock_for_update(&directory))
                    .await
                    .map_err(install_failed)??;
                let from_version = app.package_info().version.to_string();
                let target_version = verified.update.version.clone();
                let record = InstallRecord {
                    from_version,
                    target_version,
                    daemon_stopped: false,
                };
                let daemon = app.state::<LocalDaemon>();
                let InstallWithDaemonOutcome { result, recovery } = install_with_daemon(
                    &mut lock,
                    record,
                    &updates.install,
                    updates.state().recovery,
                    &*daemon,
                    |mode| confirmation.confirm(&app, mode),
                    || install_verified(verified),
                )
                .await;
                updates.change(|state| state.recovery = recovery, &mut |state| {
                    publish(&app, state)
                });
                if let InstallAction::Restart(installing) = result? {
                    installing.restart(lock);
                    app.exit(RESTART_EXIT_CODE);
                }
                Ok(())
            },
        )
        .await
}

#[tauri::command]
#[specta::specta]
pub(super) async fn resolve_install_recovery<R: Runtime>(
    webview: Webview<R>,
    app: AppHandle<R>,
    updates: State<'_, AppUpdates>,
    action: InstallRecoveryAction,
) -> Result<(), ShellError> {
    require_main(&webview)?;
    let Some(recovery) = updates.state().recovery else {
        return Ok(());
    };
    let directory = app.path().app_local_data_dir().map_err(install_failed)?;
    let worker = app.clone();
    let (_lock, resolved) = tokio::task::spawn_blocking(move || {
        let mut lock = lock_for_update(&directory)?;
        let updates = worker.state::<AppUpdates>();
        let Some(_resolving) = updates.install.begin() else {
            return Err(install_failed("The desktop is exiting"));
        };
        recovery.resolve(&mut lock, action, || {
            worker.state::<LocalDaemon>().restore_after_update()
        })?;
        Ok::<_, ShellError>((lock, recovery))
    })
    .await
    .map_err(install_failed)??;
    updates.change(
        |state| {
            if state.recovery.as_ref().is_some_and(|current| {
                current.revision == resolved.revision && current.record == resolved.record
            }) {
                state.recovery = None;
            }
        },
        &mut |state| publish(&app, state),
    );
    Ok(())
}

fn lock_for_update(directory: &Path) -> Result<InstallLock, ShellError> {
    install_record::try_lock(directory)
        .map_err(install_failed)?
        .ok_or_else(|| install_failed("Another daemon launch or update is in progress"))
}

trait DaemonForInstall {
    type Target;

    async fn prepare(&self) -> Result<Option<(EffectiveLifecycleMode, Self::Target)>, ShellError>;
    async fn stop(&self, target: Self::Target) -> Result<ManagedStopOutcome, ShellError>;
    fn restart(&self) -> Result<(), ShellError>;
}

impl DaemonForInstall for LocalDaemon {
    type Target = ManagedUpdateStop;

    async fn prepare(&self) -> Result<Option<(EffectiveLifecycleMode, Self::Target)>, ShellError> {
        Ok(self
            .prepare_update_stop()
            .await?
            .map(|target| (target.mode, target)))
    }

    async fn stop(&self, target: Self::Target) -> Result<ManagedStopOutcome, ShellError> {
        self.stop_confirmed_update_daemon(target).await
    }

    fn restart(&self) -> Result<(), ShellError> {
        self.restore_after_update()
    }
}

enum InstallAction<'a> {
    Cancelled,
    Restart(Installing<'a>),
}

struct InstallWithDaemonOutcome<'a> {
    result: Result<InstallAction<'a>, ShellError>,
    recovery: Option<InstallRecovery>,
}

async fn install_with_daemon<'a>(
    lock: &mut InstallLock,
    mut record: InstallRecord,
    progress: &'a InstallProgress,
    mut recovery: Option<InstallRecovery>,
    daemon: &impl DaemonForInstall,
    confirm: impl AsyncFnOnce(EffectiveLifecycleMode) -> bool,
    install: impl AsyncFnOnce() -> Result<(), ShellError>,
) -> InstallWithDaemonOutcome<'a> {
    let result = async {
        if let Some(previous) = &recovery {
            if !lock
                .is_current(previous.revision, &previous.record)
                .map_err(install_failed)?
            {
                recovery = None;
            }
        }
        let target = if let Some((mode, target)) = daemon.prepare().await? {
            if !confirm(mode).await {
                return Ok(InstallAction::Cancelled);
            }
            Some(target)
        } else {
            None
        };
        // Once the desktop starts exiting, its app-bound shutdown owns the daemon.
        let Some(installing) = progress.begin() else {
            return Ok(InstallAction::Cancelled);
        };
        lock.write(&record).map_err(install_failed)?;
        let mut stopped_this_install = false;
        let result = async {
            if let Some(target) = target {
                stopped_this_install = daemon.stop(target).await? == ManagedStopOutcome::Stopped;
            }
            // A retry may find the daemon still stopped from the previous attempt.
            record.daemon_stopped = stopped_this_install
                || recovery
                    .as_ref()
                    .is_some_and(|pending| pending.record.daemon_stopped);
            if record.daemon_stopped {
                lock.write(&record).map_err(install_failed)?;
            }
            install().await
        }
        .await;
        if let Err(error) = result {
            if stopped_this_install {
                if let Err(error) = daemon.restart() {
                    tracing::warn!(
                        ?error,
                        "Could not restart the Agent Daemon after the failed update"
                    );
                }
            }
            let repaired = match &mut recovery {
                Some(previous) => lock.write(&previous.record).map(|revision| {
                    previous.revision = Some(revision);
                }),
                None => lock.clear(),
            };
            if let Err(error) = repaired {
                tracing::warn!(%error, "Could not replace the failed update install record");
            }
            return Err(error);
        }
        recovery = None;
        Ok(InstallAction::Restart(installing))
    }
    .await;
    InstallWithDaemonOutcome { result, recovery }
}

async fn install_verified(
    VerifiedUpdate { update, bytes }: VerifiedUpdate,
) -> Result<(), ShellError> {
    // On Windows the updater exits the process after handing off to the installer.
    tokio::task::spawn_blocking(move || update.install(bytes).map_err(install_failed))
        .await
        .map_err(install_failed)?
}

#[cfg(test)]
mod tests;
