//! Standalone Agent Daemon update checks and verified archive cache.

mod install;

use std::cmp::Ordering;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use metheus_daemon_instance::LockedDaemonHome;
use minisign_verify::{PublicKey, Signature};
use semver::Version;
use serde::{Deserialize, Serialize};
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::sync::oneshot;
use tokio::time::{Instant, MissedTickBehavior};
use url::Url;

use self::install::Installer;
use crate::config::Config;
use crate::network::ServiceClient as Client;
use crate::shutdown::Shutdown;
use crate::{logging, network};

const FIRST_CHECK_DELAY: Duration = Duration::from_secs(15);
const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const MANIFEST_LIMIT: usize = 256 * 1024;
const SIGNATURE_LIMIT: usize = 16 * 1024;
// The archive includes the standalone executable and bundled Recall model.
const ARCHIVE_LIMIT: u64 = 1024 * 1024 * 1024;
const ARCHIVE: &str = "archive.tar.gz";
const SIGNATURE: &str = "archive.tar.gz.sig";
const STAGING_PREFIX: &str = ".download-";
const DEVELOPMENT_KEY: &str = "UNCONFIGURED-DEVELOPMENT-BUILD";
const DEFAULT_FEED: &str =
    "https://github.com/x-metheus/metheus/releases/download/app-latest/latest.json";

pub(crate) struct Startup<'a> {
    pub(crate) version: &'static str,
    pub(crate) enabled: bool,
    pub(crate) managed: bool,
    pub(crate) executable: Option<&'a Path>,
    pub(crate) update_bundled_model: bool,
    pub(crate) target: Option<&'static str>,
    pub(crate) feed: &'a str,
    pub(crate) public_key: &'a str,
}

impl<'a> Startup<'a> {
    pub(crate) fn release(
        config: &Config,
        launch: &'a crate::Launch,
        managed: Option<&str>,
    ) -> Self {
        // Match the targets for which the App release publishes a standalone archive.
        let target = match env!("METHEUS_DAEMON_TARGET") {
            target @ ("x86_64-unknown-linux-gnu"
            | "aarch64-apple-darwin"
            | "x86_64-apple-darwin") => Some(target),
            _ => None,
        };
        Self {
            version: crate::BUILD_VERSION,
            enabled: config.self_update,
            managed: managed.is_some(),
            executable: launch.executable.as_deref(),
            update_bundled_model: !crate::recall_assets::has_directory_override(),
            target,
            feed: option_env!("TAURI_UPDATER_ENDPOINT")
                .filter(|endpoint| !endpoint.is_empty())
                .unwrap_or(DEFAULT_FEED),
            public_key: option_env!("TAURI_UPDATER_PUBKEY").unwrap_or(DEVELOPMENT_KEY),
        }
    }
}

/// Snapshot shared by the updater and the frozen HTTP status route.
#[derive(Clone)]
pub(crate) struct Updates {
    version: &'static str,
    state: Arc<Mutex<UpdateState>>,
    installer: Option<Arc<Installer>>,
}

struct UpdateState {
    status: State,
    install_claimed: bool,
}

/// Why an install request could not be accepted.
#[derive(Debug)]
pub(crate) enum InstallError {
    NotReady,
    InProgress,
    Preflight(anyhow::Error),
    CacheRejected(anyhow::Error),
    Failed(anyhow::Error),
}

impl InstallError {
    fn log(&self) {
        match self {
            Self::Preflight(error) => logging::failure(
                "update_preflight_failed",
                "Agent Daemon update preflight failed",
                error,
            ),
            Self::CacheRejected(error) | Self::Failed(error) => logging::failure(
                "update_install_failed",
                "Agent Daemon update install failed",
                error,
            ),
            Self::NotReady | Self::InProgress => {}
        }
    }
}

#[derive(Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename = "DaemonUpdateStatus")]
pub(crate) struct Status {
    version: &'static str,
    state: State,
}

#[derive(Clone, Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename = "DaemonUpdateState", tag = "kind", rename_all = "snake_case")]
enum State {
    Idle,
    Downloading {
        #[cfg_attr(test, specta(type = String))]
        version: Version,
    },
    Ready {
        #[cfg_attr(test, specta(type = String))]
        version: Version,
        #[serde(skip)]
        cache: PathBuf,
    },
    Unavailable {
        reason: Unavailable,
    },
}

#[derive(Clone, Copy, Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename = "DaemonUpdateUnavailable")]
enum Unavailable {
    #[serde(rename = "self_update_disabled")]
    Disabled,
    #[serde(rename = "self_update_unsupported_platform")]
    UnsupportedPlatform,
    #[serde(rename = "self_update_managed")]
    Managed,
    #[serde(rename = "self_update_not_writable")]
    NotWritable,
    #[serde(rename = "self_update_unconfigured")]
    Unconfigured,
}

impl Updates {
    /// Evaluates availability once. Only an available daemon gets a checker.
    pub(crate) fn prepare(startup: Startup<'_>) -> (Self, Option<Checker>) {
        let (status, installer) = match startup.installer() {
            Ok(installer) => (State::Idle, Some(Arc::new(installer))),
            Err(reason) => (State::Unavailable { reason }, None),
        };
        let updates = Self {
            version: startup.version,
            state: Arc::new(Mutex::new(UpdateState {
                status,
                install_claimed: false,
            })),
            installer: installer.clone(),
        };
        let checker = installer.map(|installer| Checker {
            updates: updates.clone(),
            feed: startup.feed.to_owned(),
            installer,
        });
        (updates, checker)
    }

    pub(crate) fn enabled(&self) -> bool {
        !matches!(
            self.status().state,
            State::Unavailable {
                reason: Unavailable::Disabled
            }
        )
    }

    /// Remote clients can inspect the running version but cannot install updates.
    pub(crate) fn remote_status(&self) -> Status {
        Status {
            version: self.version,
            state: State::Unavailable {
                reason: Unavailable::Disabled,
            },
        }
    }

    pub(crate) fn status(&self) -> Status {
        Status {
            version: self.version,
            state: self
                .state
                .lock()
                .expect("update state lock poisoned")
                .status
                .clone(),
        }
    }

    /// Starts a daemon-owned install and waits for its result. The requester can stop waiting at any time.
    pub(crate) async fn install(
        &self,
        requested: &str,
        shutdown: Shutdown,
        response_finished: oneshot::Receiver<()>,
    ) -> Result<(), InstallError> {
        let (mut claim, cache, version) = self.claim(requested)?;
        let installer = self
            .installer
            .clone()
            .expect("ready updates have an installer");
        let (complete, completion) = oneshot::channel();
        tokio::spawn(async move {
            let result = installer.install(cache, version).await;
            let installed = result.is_ok();
            if installed {
                claim.keep_through_restart();
            } else if matches!(&result, Err(InstallError::CacheRejected(_))) {
                claim.invalidate_cache();
            }
            drop(claim);
            if let Err(error) = &result {
                error.log();
            }
            let _ = complete.send(result);
            if installed {
                // The handler drops its sender when it returns 202 or the requester goes away.
                let _ = response_finished.await;
                shutdown.request_restart();
            }
        });
        completion
            .await
            .context("install task stopped before reporting its result")
            .map_err(|error| {
                let failure = InstallError::Failed(error);
                failure.log();
                failure
            })?
    }

    fn claim(&self, requested: &str) -> Result<(InstallClaim, PathBuf, Version), InstallError> {
        let mut state = self.state.lock().expect("update state lock poisoned");
        if state.install_claimed {
            return Err(InstallError::InProgress);
        }
        let (version, cache) = match &state.status {
            State::Ready { version, cache } if requested == version.to_string() => {
                (version.clone(), cache.clone())
            }
            _ => return Err(InstallError::NotReady),
        };
        state.install_claimed = true;
        Ok((InstallClaim(Some(self.state.clone())), cache, version))
    }

    fn begin_download(&self, version: Version) -> Option<PendingDownload> {
        let mut state = self.state.lock().expect("update state lock poisoned");
        if state.install_claimed {
            return None;
        }
        let restore = match &state.status {
            State::Ready { version: ready, .. } if ready == &version => return None,
            State::Ready { version: ready, .. }
                if ready.cmp_precedence(&version) == Ordering::Less =>
            {
                state.status.clone()
            }
            _ => State::Idle,
        };
        state.status = State::Downloading { version };
        Some(PendingDownload {
            state: self.state.clone(),
            restore,
        })
    }
}

struct InstallClaim(Option<Arc<Mutex<UpdateState>>>);

impl InstallClaim {
    fn keep_through_restart(&mut self) {
        self.0 = None;
    }

    fn invalidate_cache(&self) {
        self.0
            .as_ref()
            .expect("install holds cache claim")
            .lock()
            .expect("update state lock poisoned")
            .status = State::Idle;
    }
}

impl Drop for InstallClaim {
    fn drop(&mut self) {
        if let Some(state) = &self.0 {
            state
                .lock()
                .expect("update state lock poisoned")
                .install_claimed = false;
        }
    }
}

/// Holds the downloading state until publication (including cleanup) has finished.
struct PendingDownload {
    state: Arc<Mutex<UpdateState>>,
    restore: State,
}

impl PendingDownload {
    fn finish(mut self, status: State) {
        self.restore = status;
    }
}

impl Drop for PendingDownload {
    fn drop(&mut self) {
        self.state
            .lock()
            .expect("update state lock poisoned")
            .status = std::mem::replace(&mut self.restore, State::Idle);
    }
}

impl Startup<'_> {
    fn installer(&self) -> Result<Installer, Unavailable> {
        if !self.enabled {
            return Err(Unavailable::Disabled);
        }
        if self.managed {
            return Err(Unavailable::Managed);
        }
        let target = self.target.ok_or(Unavailable::UnsupportedPlatform)?;
        let executable = self.executable.ok_or(Unavailable::NotWritable)?;
        let directory = executable.parent().ok_or(Unavailable::NotWritable)?;
        // Try a real creation with the daemon's effective permissions and filesystem mount.
        tempfile::Builder::new()
            .prefix(".metheus-update-")
            .tempfile_in(directory)
            .and_then(tempfile::NamedTempFile::close)
            .map_err(|_| Unavailable::NotWritable)?;
        let public_key = decode_envelope(self.public_key, PublicKey::decode)
            .map_err(|_| Unavailable::Unconfigured)?;
        Ok(Installer {
            executable: executable.to_owned(),
            update_bundled_model: self.update_bundled_model,
            public_key,
            target,
        })
    }
}

/// The single background worker that checks the feed and publishes verified releases.
pub(crate) struct Checker {
    updates: Updates,
    feed: String,
    installer: Arc<Installer>,
}

fn update_client() -> reqwest::Result<Client> {
    network::public_service_client(network::Redirects::Download(DOWNLOAD_TIMEOUT), |builder| {
        builder
            .connect_timeout(network::CONNECT_TIMEOUT)
            .read_timeout(network::REQUEST_TIMEOUT)
    })
}

impl Checker {
    pub(crate) async fn run(mut self, home: Arc<LockedDaemonHome>, started_at: Instant) {
        let mut ticks = tokio::time::interval_at(started_at + FIRST_CHECK_DELAY, CHECK_INTERVAL);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            ticks.tick().await;
            match update_client() {
                Ok(client) => self.check_once(home.clone(), &client).await,
                Err(error) => logging::failure(
                    "self_update_check_failed",
                    "Could not initialize Agent Daemon update client",
                    &error.into(),
                ),
            }
        }
    }

    pub(crate) async fn check_once(&mut self, home: Arc<LockedDaemonHome>, client: &Client) {
        if let Err(error) = self.check(home, client).await {
            logging::failure(
                "self_update_check_failed",
                "Agent Daemon update check failed",
                &error,
            );
        }
    }

    async fn check(&self, home: Arc<LockedDaemonHome>, client: &Client) -> Result<()> {
        if self
            .updates
            .state
            .lock()
            .expect("update state lock poisoned")
            .install_claimed
        {
            return Ok(());
        }
        let feed = Url::parse(&self.feed).context("parse release feed URL")?;
        let mut response = get(client, feed.clone())
            .await
            .context("fetch release feed")?;
        let release: Release = serde_json::from_slice(
            &network::read_bounded(&mut response, MANIFEST_LIMIT)
                .await
                .context("read release feed")?,
        )
        .context("decode release feed")?;
        let version = Version::parse(&release.version).context("parse release version")?;
        let running =
            Version::parse(self.updates.version).context("parse running build version")?;
        if version.cmp_precedence(&running) != Ordering::Greater {
            let mut state = self
                .updates
                .state
                .lock()
                .expect("update state lock poisoned");
            if !state.install_claimed {
                state.status = State::Idle;
            }
            return Ok(());
        }

        // Withdraw a superseded offer before touching disk. A claimed cache cannot be replaced.
        let Some(mut pending) = self.updates.begin_download(version.clone()) else {
            return Ok(());
        };
        let installer = self.installer.clone();
        let target_version = version.clone();
        let find_on_disk = matches!(pending.restore, State::Idle);
        let (cache, previous) = tokio::task::spawn_blocking(move || {
            let cache = home.cache_dir()?.join("daemon-update");
            fs::create_dir_all(&cache)?;
            let previous = if find_on_disk {
                find_cached(
                    &cache,
                    &installer.public_key,
                    installer.target,
                    &running,
                    &target_version,
                )?
            } else {
                None
            };
            Ok::<_, anyhow::Error>((cache, previous))
        })
        .await
        .context("read update cache task")?
        .context("open verified update cache")?;
        if let Some(previous) = previous {
            let current_target = version == previous;
            pending.restore = State::Ready {
                cache: cache.join(previous.to_string()),
                version: previous,
            };
            if current_target {
                return tokio::task::spawn_blocking(move || {
                    prune(&cache, &version);
                    drop(pending);
                })
                .await
                .context("prune verified update cache");
            }
        }

        let filename = archive_name(&version, self.installer.target);
        let staging = download(client, &feed, &cache, &version, &filename).await?;
        let installer = self.installer.clone();
        tokio::task::spawn_blocking(move || {
            verify_archive(&installer.public_key, staging.path(), &version, &filename)
                .context("verify daemon archive")?;
            publish(staging, &cache, &version).context("publish verified daemon archive")?;
            pending.finish(State::Ready {
                cache: cache.join(version.to_string()),
                version,
            });
            Ok(())
        })
        .await?
    }
}

async fn download(
    client: &Client,
    feed: &Url,
    cache: &Path,
    version: &Version,
    filename: &str,
) -> Result<TempDir> {
    let url = feed.join(&format!("../app-v{version}/{filename}"))?;
    let signature_url = url.join(&format!("{filename}.sig"))?;
    let cache = cache.to_owned();
    let staging = tokio::task::spawn_blocking(move || {
        tempfile::Builder::new()
            .prefix(STAGING_PREFIX)
            .tempdir_in(cache)
    })
    .await??;
    download_archive(client, url, &staging.path().join(ARCHIVE))
        .await
        .context("download daemon archive")?;
    let mut response = get(client, signature_url)
        .await
        .context("fetch daemon archive signature")?;
    let signature = network::read_bounded(&mut response, SIGNATURE_LIMIT)
        .await
        .context("read daemon archive signature")?;
    let mut file = tokio::fs::File::create(staging.path().join(SIGNATURE)).await?;
    file.write_all(&signature).await?;
    file.sync_all().await?;
    Ok(staging)
}

#[derive(Deserialize)]
struct Release {
    version: String,
}

async fn get(client: &Client, url: Url) -> Result<reqwest::Response> {
    Ok(client.get(url).send().await?.error_for_status()?)
}

#[tokio::test]
async fn update_download_rechecks_proxy_exclusions_after_a_redirect() {
    use axum::{
        Router,
        http::Uri,
        response::{IntoResponse, Redirect},
    };
    use tokio::net::TcpListener;

    const CHILD: &str = "METHEUS_TEST_UPDATE_PROXY";
    if std::env::var_os(CHILD).is_some() {
        let response = get(
            &update_client().unwrap(),
            Url::parse("http://updates.invalid/feed").unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(response.text().await.unwrap(), "release");
        return;
    }

    // Install the proxy only in the child. One listener acts as the proxy
    // (absolute URI) and as the excluded origin (path only).
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().fallback(move |uri: Uri| async move {
        match uri.to_string().as_str() {
            "http://updates.invalid/feed" => {
                Redirect::temporary(&format!("http://{addr}/release")).into_response()
            }
            "/release" => "release".into_response(),
            _ => axum::http::StatusCode::BAD_REQUEST.into_response(),
        }
    });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", std::thread::current().name().unwrap()])
        .env(CHILD, "1")
        .env_remove("REQUEST_METHOD")
        .env_remove("http_proxy")
        .env_remove("no_proxy")
        .env("HTTP_PROXY", format!("http://{addr}"))
        .env("NO_PROXY", "127.0.0.1")
        .kill_on_drop(true);
    let status = tokio::time::timeout(Duration::from_secs(10), child.status())
        .await
        .unwrap()
        .unwrap();
    server.abort();
    assert!(status.success());
}

async fn download_archive(client: &Client, url: Url, destination: &Path) -> Result<()> {
    let mut response = get(client, url).await?;
    ensure!(
        response
            .content_length()
            .is_none_or(|length| length <= ARCHIVE_LIMIT),
        "release archive exceeds size limit"
    );
    let mut file = tokio::fs::File::create(destination).await?;
    let mut remaining = ARCHIVE_LIMIT;
    while let Some(chunk) = response.chunk().await? {
        remaining = remaining
            .checked_sub(chunk.len() as u64)
            .context("release archive exceeds size limit")?;
        file.write_all(&chunk).await?;
    }
    file.sync_all().await?;
    Ok(())
}

fn archive_name(version: &Version, target: &str) -> String {
    format!("metheus-agent-daemon_{version}_{target}.tar.gz")
}

fn decode_envelope<T>(
    text: &str,
    decode: impl FnOnce(&str) -> Result<T, minisign_verify::Error>,
) -> Result<T> {
    let decoded = STANDARD.decode(text.trim())?;
    Ok(decode(std::str::from_utf8(&decoded)?)?)
}

fn verify_archive(
    key: &PublicKey,
    directory: &Path,
    version: &Version,
    filename: &str,
) -> Result<File> {
    let mut envelope = String::new();
    File::open(directory.join(SIGNATURE))?
        .take(SIGNATURE_LIMIT as u64 + 1)
        .read_to_string(&mut envelope)?;
    ensure!(
        envelope.len() <= SIGNATURE_LIMIT,
        "release signature exceeds size limit"
    );
    let signature = decode_envelope(&envelope, Signature::decode)?;
    let mut verifier = key.verify_stream(&signature)?;
    let file = File::open(directory.join(ARCHIVE))?;
    ensure!(
        file.metadata()?.len() <= ARCHIVE_LIMIT,
        "release archive exceeds size limit"
    );
    let mut archive = BufReader::new(file);
    loop {
        let bytes = archive.fill_buf()?;
        if bytes.is_empty() {
            break;
        }
        verifier.update(bytes);
        let consumed = bytes.len();
        archive.consume(consumed);
    }
    verifier.finalize()?;
    // The feed is unsigned. Only the signed comment can bind bytes to this release and target.
    let mut fields = signature.trusted_comment().split('\t');
    let timestamp = fields
        .next()
        .and_then(|field| field.strip_prefix("timestamp:"));
    let file = fields.next().and_then(|field| field.strip_prefix("file:"));
    let signed_version = fields
        .next()
        .and_then(|field| field.strip_prefix("version:"));
    ensure!(
        timestamp.is_some()
            && file == Some(filename)
            && signed_version == Some(version.to_string().as_str()),
        "signature is for a different release archive"
    );
    let mut file = archive.into_inner();
    file.rewind()?;
    Ok(file)
}

fn cached_versions(cache: &Path) -> io::Result<Vec<Version>> {
    let mut versions = Vec::new();
    for entry in fs::read_dir(cache)? {
        let entry = entry?;
        if entry.file_type()?.is_dir()
            && let Ok(version) = entry.file_name().to_string_lossy().parse::<Version>()
        {
            versions.push(version);
        }
    }
    versions.sort_unstable_by(|left, right| right.cmp_precedence(left));
    Ok(versions)
}

fn find_cached(
    cache: &Path,
    key: &PublicKey,
    target: &str,
    running: &Version,
    feed_version: &Version,
) -> Result<Option<Version>> {
    for version in cached_versions(cache)? {
        if version.cmp_precedence(running) != Ordering::Greater {
            break;
        }
        if &version != feed_version && version.cmp_precedence(feed_version) != Ordering::Less {
            continue;
        }
        let directory = cache.join(version.to_string());
        match verify_archive(key, &directory, &version, &archive_name(&version, target)) {
            Ok(_) => return Ok(Some(version)),
            Err(error) => logging::failure(
                "self_update_cache_invalid",
                "Cached Agent Daemon archive failed verification",
                &error,
            ),
        }
    }
    Ok(None)
}

fn publish(staging: TempDir, cache: &Path, version: &Version) -> Result<()> {
    let destination = cache.join(version.to_string());
    // A duplicate directory can only reach publication if its previous verification failed.
    match fs::remove_dir_all(&destination) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    // The archive and signature become visible as a pair. Prune older releases after the rename.
    fs::rename(staging.path(), &destination)?;
    prune(cache, version);
    Ok(())
}

fn prune(cache: &Path, keep: &Version) {
    if let Err(error) = remove_other_versions(cache, keep) {
        logging::failure(
            "self_update_cache_cleanup_failed",
            "Could not remove older Agent Daemon update files",
            &error.into(),
        );
    }
}

fn remove_other_versions(cache: &Path, keep: &Version) -> io::Result<()> {
    for entry in fs::read_dir(cache)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if entry.file_type()?.is_dir()
            && (name.starts_with(STAGING_PREFIX)
                || name
                    .parse::<Version>()
                    .is_ok_and(|version| version != *keep))
        {
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}
