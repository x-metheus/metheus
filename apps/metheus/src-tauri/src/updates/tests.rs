use std::{
    future::{poll_fn, Future},
    net::Ipv4Addr,
    pin::pin,
    task::Poll,
    time::Duration,
};

use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use tauri::{
    menu::{MenuEvent, MenuId},
    test::{mock_builder, mock_context, noop_assets, MockRuntime},
    Listener, WebviewUrl, WebviewWindowBuilder,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    sync::oneshot,
};

use super::*;

// Throwaway Ed25519 key and Minisign signature for the literal package below.
const PUBLIC_KEY: &str =
    "untrusted comment: test public key\nRWQyNjkwMDAwMBRBwOa0IHcvi+D96wfJLSEDg5iI4EEcagFzU7FWgvLB";
const PACKAGE_V2: &[u8] = b"Metheus 2.0.0 fixture";
const SIGNATURE_V2: &str = concat!(
    "untrusted comment: test signature\n",
    "RWQyNjkwMDAwMAmBHQYPtOmzvuOXaWHtTYJvl4WEX40+e42Z9Jf2JrDdrBGGCNZ4jStjCgW2dIEWJrj6/enrnyNx1N2OHNqF/gA=\n",
    "trusted comment: version:2.0.0\n",
    "9Hm1Hiw4YU1zAhk2SP/WTsz3iBRDbyoJZnbRnL+cDAsDy1en5Ftdoavyr6WEzD76JWD8ly6gRyMm0QBs4hjbBg=="
);

const PACKAGE_V3: &[u8] = b"Metheus 3.0.0 fixture";
const SIGNATURE_V3: &str = concat!(
    "untrusted comment: test signature\n",
    "RWQyNjkwMDAwMFQAgTE9F9gCyEZV0YEqCbhl8FYk9NP5fu3XgfLfNhHSfq48r7O4oKv7x1CoMSQ7mtpgYWZgUXoB0R3Bwg8TxAE=\n",
    "trusted comment: version:3.0.0\n",
    "ScypEkCXmHk8sQLvbwyrhGWWVO44lxzyZ1Px/xR3IaFE/PoncqeyMt7JEpY1C5Ob3iiCQ6MnTWEs+C09sZ+2BA=="
);

struct Feed(TcpListener);

impl Feed {
    async fn bind() -> Self {
        Self(TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap())
    }

    fn url(&self, path: &str) -> url::Url {
        format!("http://{}{path}", self.0.local_addr().unwrap())
            .parse()
            .unwrap()
    }

    fn updater(&self, offline: bool) -> Updater {
        self.updater_for("1.0.0", offline)
    }

    fn context(&self, current_version: &str) -> tauri::Context<MockRuntime> {
        let mut context = mock_context(noop_assets());
        context.package_info_mut().version = current_version.parse().unwrap();
        context.config_mut().plugins.0.insert(
            "updater".into(),
            json!({
                "pubkey": STANDARD.encode(PUBLIC_KEY),
                "dangerousInsecureTransportProtocol": true,
                "endpoints": [self.url("/latest.json")],
            }),
        );
        context
    }

    fn updater_builder(&self, current_version: &str) -> tauri_plugin_updater::UpdaterBuilder {
        let app = mock_builder()
            .plugin(tauri_plugin_updater::Builder::new().build())
            .build(self.context(current_version))
            .unwrap();
        app.updater_builder()
            .target("test-target")
            .executable_path("test-path/metheus")
            .no_proxy()
    }

    fn updater_for(&self, current_version: &str, offline: bool) -> Updater {
        self.updater_builder(current_version)
            .configure_client(move |client| {
                assert!(!offline, "offline restore must not make a network request");
                client.timeout(Duration::from_secs(3))
            })
            .build()
            .unwrap()
    }

    fn manifest(&self, version: &str, signature: &str) -> Value {
        json!({
            "version": version,
            "url": self.url("/package").as_str(),
            "signature": STANDARD.encode(signature),
            "protocolVersion": 7,
        })
    }

    async fn announce(&self, manifest: &Value) {
        self.reply("/latest.json", "200 OK", manifest.to_string().as_bytes())
            .await;
    }

    async fn cache_v2(&self, cache: &AppUpdates) {
        let (result, ()) = tokio::join!(cache.check(Ok(self.updater(false)), |_| {}), async {
            self.announce(&self.manifest("2.0.0", SIGNATURE_V2)).await;
            self.reply("/package", "200 OK", PACKAGE_V2).await;
        });
        result.unwrap();
    }

    async fn request(&self, path: &str) -> tokio::net::TcpStream {
        tokio::time::timeout(Duration::from_secs(3), async {
            let (mut socket, _) = self.0.accept().await.unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            assert_eq!(line, format!("GET {path} HTTP/1.1\r\n"));
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
            }
            socket
        })
        .await
        .expect("fake feed request")
    }

    async fn reply(&self, path: &str, status: &str, body: &[u8]) {
        let mut socket = self.request(path).await;
        let headers = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        socket.write_all(headers.as_bytes()).await.unwrap();
        socket.write_all(body).await.unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn automatic_checks_start_after_fifteen_seconds_and_repeat_every_six_hours() {
    let started = tokio::time::Instant::now();
    let (preference, enabled) = tokio::sync::watch::channel(false);
    let (checked, mut checks) = tokio::sync::mpsc::unbounded_channel();
    let schedule = tokio::spawn(run_schedule(started, enabled, move |_| {
        checked.send(started.elapsed()).unwrap();
        std::future::ready(())
    }));
    preference.send(true).unwrap();

    assert_eq!(
        tokio::time::timeout(Duration::from_secs(16), checks.recv())
            .await
            .unwrap(),
        Some(Duration::from_secs(15))
    );
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(6 * 3600 + 1), checks.recv())
            .await
            .unwrap(),
        Some(Duration::from_secs(6 * 3600 + 15))
    );

    preference.send(false).unwrap();
    tokio::time::sleep(Duration::from_secs(12 * 3600)).await;
    assert!(checks.try_recv().is_err());

    drop(preference);
    schedule.await.unwrap();
}

#[tokio::test]
async fn automatic_feed_and_download_failures_keep_the_ready_release_and_emit_no_error() {
    let profile = tempfile::tempdir().unwrap();
    let cache = AppUpdates::new(Ok(profile.path().join("updates")));
    let feed = Feed::bind().await;
    feed.cache_v2(&cache).await;
    let (_enabled, mut preference) = watch::channel(true);
    let manifest = feed.manifest("3.0.0", SIGNATURE_V3);

    for (feed_status, package_status) in [
        ("404 Not Found", None),
        ("200 OK", Some("500 Internal Server Error")),
        ("200 OK", Some("200 OK")),
    ] {
        let (result, ()) = tokio::join!(
            cache.run_check(
                Ok(feed.updater(false)),
                CheckTrigger::Automatic(&mut preference),
                |state| {
                    assert!(!matches!(state.activity, UpdateActivity::Error { .. }));
                }
            ),
            async {
                feed.reply("/latest.json", feed_status, manifest.to_string().as_bytes())
                    .await;
                if let Some(status) = package_status {
                    feed.reply("/package", status, PACKAGE_V3).await;
                }
            }
        );
        if package_status == Some("200 OK") {
            result.unwrap();
            assert_eq!(cache.state().ready.unwrap().version, "3.0.0");
        } else {
            assert!(result.is_err());
            assert_eq!(cache.state().ready.unwrap().version, "2.0.0");
        }
    }
}

#[tokio::test]
async fn switching_off_before_the_automatic_download_prevents_the_package_request() {
    let profile = tempfile::tempdir().unwrap();
    let cache = AppUpdates::new(Ok(profile.path().join("updates")));
    let feed = Feed::bind().await;
    let (enabled, mut preference) = watch::channel(true);
    let request_preference = preference.clone();
    let updater = feed
        .updater_builder("1.0.0")
        .configure_client(move |client| {
            assert!(
                *request_preference.borrow(),
                "an automatic request started while disabled"
            );
            client.timeout(Duration::from_secs(3))
        })
        .build();
    let manifest = feed.manifest("2.0.0", SIGNATURE_V2);

    let (result, ()) = tokio::join!(
        cache.run_check(updater, CheckTrigger::Automatic(&mut preference), |state| {
            if matches!(state.activity, UpdateActivity::Downloading { .. }) {
                enabled.send(false).unwrap();
            }
        }),
        feed.announce(&manifest),
    );
    result.unwrap();
    assert!(cache.state().ready.is_none());
    assert!(matches!(cache.state().activity, UpdateActivity::Idle));
}

#[tokio::test]
async fn switching_off_during_an_automatic_download_cancels_it_and_keeps_the_ready_package() {
    let profile = tempfile::tempdir().unwrap();
    let directory = profile.path().join("updates");
    let cache = AppUpdates::new(Ok(directory.clone()));
    let feed = Feed::bind().await;
    feed.cache_v2(&cache).await;
    let (enabled, mut preference) = watch::channel(true);
    let (cancelled, stopped) = oneshot::channel();
    let ((), ()) = tokio::join!(
        async {
            cache
                .run_check(
                    Ok(feed.updater(false)),
                    CheckTrigger::Automatic(&mut preference),
                    |_| {},
                )
                .await
                .unwrap();
            cancelled.send(()).unwrap();
        },
        async {
            feed.announce(&feed.manifest("3.0.0", SIGNATURE_V3)).await;
            let _unfinished_download = feed.request("/package").await;
            enabled.send(false).unwrap();
            tokio::time::timeout(Duration::from_secs(1), stopped)
                .await
                .unwrap()
                .unwrap();
        }
    );
    assert_eq!(cache.state().ready.unwrap().version, "2.0.0");
    assert!(matches!(cache.state().activity, UpdateActivity::Idle));
    assert_eq!(
        std::fs::read(directory.join("2.0.0/package")).unwrap(),
        PACKAGE_V2
    );
    assert!(!directory.join("3.0.0").exists());
}

#[tokio::test]
async fn macos_check_for_updates_menu_opens_about_and_runs_a_manual_check() {
    use crate::application_menu::{route_menu_event, AboutRequested};

    let profile = tempfile::tempdir().unwrap();
    let feed = Feed::bind().await;
    let app = mock_builder()
        .plugin(
            tauri_plugin_updater::Builder::new()
                .target("test-target")
                .build(),
        )
        .manage(AppUpdates::new(Ok(profile.path().join("updates"))))
        .build(feed.context("1.0.0"))
        .unwrap();
    tauri_specta::Builder::<MockRuntime>::new()
        .events(tauri_specta::collect_events![
            AboutRequested,
            UpdateStateChanged
        ])
        .mount_events(&app);
    let window = WebviewWindowBuilder::new(&app, "main", WebviewUrl::default())
        .build()
        .unwrap();
    let (about, mut about_requested) = tokio::sync::mpsc::unbounded_channel();
    let (update, mut update_events) = tokio::sync::mpsc::unbounded_channel();
    window
        .as_ref()
        .listen("about-requested", move |_| about.send(()).unwrap());
    window
        .as_ref()
        .listen("update-state-changed", move |event| {
            update
                .send(serde_json::from_str::<Value>(event.payload()).unwrap())
                .unwrap();
        });

    route_menu_event(
        app.handle(),
        MenuEvent {
            id: MenuId::new("check-for-updates"),
        },
    );
    about_requested
        .try_recv()
        .expect("Check for Updates opens About");
    feed.reply("/latest.json", "404 Not Found", b"").await;
    tokio::time::timeout(Duration::from_secs(1), async {
        while let Some(state) = update_events.recv().await {
            if state["activity"]["kind"] == "error" {
                assert_eq!(
                    state["activity"]["error"]["code"],
                    "shell_update_check_failed"
                );
                return;
            }
        }
        panic!("Expected the menu check's manual error");
    })
    .await
    .expect("menu started a check with automatic checks off");
}

#[tokio::test]
async fn a_manual_check_downloads_and_restores_the_signed_release_offline() {
    let profile = tempfile::tempdir().unwrap();
    let directory = profile.path().join("updates");
    let cache = AppUpdates::new(Ok(directory.clone()));
    let feed = Feed::bind().await;
    let mut manifest = feed.manifest("2.0.0", SIGNATURE_V2);
    manifest["minDaemonProtocol"] = json!(6);
    let mut states = Vec::new();
    let (result, ()) = tokio::join!(
        cache.check(Ok(feed.updater(false)), |state| states.push(state)),
        async {
            feed.reply("/latest.json", "200 OK", manifest.to_string().as_bytes())
                .await;
            feed.reply("/package", "200 OK", PACKAGE_V2).await;
        }
    );
    result.unwrap();
    assert!(matches!(states[0].activity, UpdateActivity::Checking));
    assert!(states.iter().any(|state| matches!(
        &state.activity, UpdateActivity::Downloading { version } if version == "2.0.0"
    )));
    let expected_ready = json!({"version": "2.0.0", "protocolVersion": 7, "minDaemonProtocol": 6});
    assert_eq!(
        serde_json::to_value(cache.state().ready).unwrap(),
        expected_ready
    );
    let persisted: Value =
        serde_json::from_slice(&std::fs::read(directory.join("2.0.0/manifest.json")).unwrap())
            .unwrap();
    assert_eq!(persisted, manifest);

    let restarted = AppUpdates::new(Ok(directory));
    let verified = restarted
        .restore(feed.updater(true), |_| {})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(verified.update.version, "2.0.0");
    assert_eq!(verified.bytes, PACKAGE_V2);
    assert_eq!(
        serde_json::to_value(restarted.state().ready).unwrap(),
        expected_ready
    );
}

#[tokio::test]
async fn installs_the_requested_verified_package_without_contacting_the_feed() {
    let profile = tempfile::tempdir().unwrap();
    let directory = profile.path().join("updates");
    let feed = Feed::bind().await;
    feed.cache_v2(&AppUpdates::new(Ok(directory.clone()))).await;

    let restarted = AppUpdates::new(Ok(directory));
    restarted
        .install_cached(
            feed.updater(true),
            "2.0.0",
            |state| {
                assert_eq!(
                    serde_json::to_value(state.ready).unwrap(),
                    json!({"version": "2.0.0", "protocolVersion": 7, "minDaemonProtocol": null})
                );
            },
            async |verified| {
                assert_eq!(verified.update.version, "2.0.0");
                assert_eq!(
                    verified.update.raw_json,
                    feed.manifest("2.0.0", SIGNATURE_V2)
                );
                assert_eq!(verified.bytes, PACKAGE_V2);
                Ok(())
            },
        )
        .await
        .unwrap();
}

struct MockInstallDaemon<'a> {
    directory: &'a Path,
    mode: Option<LocalLifecycleMode>,
    outcome: Result<ManagedStopOutcome, ShellError>,
    restarted: std::cell::Cell<bool>,
}

fn update_record() -> InstallRecord {
    InstallRecord {
        from_version: "1.0.0".into(),
        target_version: "2.0.0".into(),
        daemon_stopped: false,
    }
}

#[test]
fn a_failed_handoff_reports_the_version_to_retry_and_retains_the_record() {
    let profile = tempfile::tempdir().unwrap();
    let directory = profile.path();
    // A record written before recovery existed has no revision in the launch lock.
    fs::write(
        directory.join("update-install.json"),
        br#"{"fromVersion":"1.0.0","targetVersion":"2.0.0","daemonStopped":false}"#,
    )
    .unwrap();
    let mut lock = install_record::try_lock(directory).unwrap().unwrap();

    let recovery = scan_install_recovery(
        &mut lock,
        "1.0.0",
        || panic!("no daemon stopped"),
        || panic!("no daemon stopped"),
    )
    .unwrap()
    .unwrap();

    assert!(matches!(
        recovery.notice,
        InstallRecoveryNotice::UpdateFailed { ref version } if version == "2.0.0"
    ));
    assert_eq!(read_install_record(directory)["targetVersion"], "2.0.0");
}

#[test]
fn an_unreadable_mode_keeps_the_coded_error_and_failed_update_retry() {
    let profile = tempfile::tempdir().unwrap();
    let mut lock = install_record::try_lock(profile.path()).unwrap().unwrap();
    lock.write(&InstallRecord {
        daemon_stopped: true,
        ..update_record()
    })
    .unwrap();

    let recovery = scan_install_recovery(
        &mut lock,
        "1.0.0",
        || {
            Err(crate::agent_daemon::lifecycle_failed(
                "fixture lifecycle read failure",
            ))
        },
        || panic!("recovery cannot choose a lifecycle action"),
    )
    .unwrap()
    .unwrap();

    assert!(matches!(
        recovery.notice,
        InstallRecoveryNotice::UpdateFailed { ref version } if version == "2.0.0"
    ));
    assert_eq!(
        serde_json::to_value(&recovery.error).unwrap()["code"],
        "shell_local_autostart_failed"
    );
    assert!(lock.read().unwrap().is_some());
}

#[test]
fn an_applied_update_with_an_unreadable_mode_keeps_the_coded_error_until_dismissed() {
    let profile = tempfile::tempdir().unwrap();
    let mut lock = install_record::try_lock(profile.path()).unwrap().unwrap();
    lock.write(&InstallRecord {
        daemon_stopped: true,
        ..update_record()
    })
    .unwrap();

    let recovery = scan_install_recovery(
        &mut lock,
        "2.0.0",
        || {
            Err(crate::agent_daemon::lifecycle_failed(
                "fixture lifecycle read failure",
            ))
        },
        || panic!("recovery cannot choose a lifecycle action"),
    )
    .unwrap()
    .unwrap();
    assert!(matches!(
        recovery.notice,
        InstallRecoveryNotice::DaemonRecoveryFailed
    ));
    assert_eq!(
        serde_json::to_value(&recovery.error).unwrap()["code"],
        "shell_local_autostart_failed"
    );
    assert!(lock.read().unwrap().is_some());
    recovery
        .resolve(&mut lock, InstallRecoveryAction::Dismiss, || {
            panic!("dismiss must not spawn")
        })
        .unwrap();
    assert!(lock.read().unwrap().is_none());
}

#[test]
fn an_applied_background_update_restarts_before_clearing_the_record() {
    for restart_result in [
        Ok(()),
        Err(crate::agent_daemon::launch_failed(
            "fixture restart failure",
        )),
    ] {
        let profile = tempfile::tempdir().unwrap();
        let directory = profile.path();
        let mut lock = install_record::try_lock(directory).unwrap().unwrap();
        lock.write(&InstallRecord {
            daemon_stopped: true,
            ..update_record()
        })
        .unwrap();
        let restarted = std::cell::Cell::new(false);
        let restart_failed = restart_result.is_err();
        let recovery = scan_install_recovery(
            &mut lock,
            "2.0.0",
            || {
                Ok(EffectiveLifecycleMode::Configured(
                    LocalLifecycleMode::Background,
                ))
            },
            || {
                assert_eq!(read_install_record(directory)["daemonStopped"], true);
                restarted.set(true);
                restart_result
            },
        )
        .unwrap();
        assert!(restarted.get());
        assert_eq!(lock.read().unwrap().is_some(), restart_failed);
        if restart_failed {
            let recovery = recovery.expect("restart failure should retain a notice");
            assert!(matches!(
                recovery.notice,
                InstallRecoveryNotice::DaemonRecoveryFailed
            ));
            assert_eq!(
                serde_json::to_value(&recovery.error).unwrap()["code"],
                "shell_local_daemon_start_failed"
            );
        } else {
            assert!(recovery.is_none());
        }
    }
}

#[test]
fn an_applied_update_without_a_pending_notice_clears_the_record() {
    for (mode, daemon_stopped) in [
        (LocalLifecycleMode::Background, false),
        (LocalLifecycleMode::AppBound, true),
        (LocalLifecycleMode::Manual, false),
    ] {
        let profile = tempfile::tempdir().unwrap();
        let directory = profile.path();
        let mut lock = install_record::try_lock(directory).unwrap().unwrap();
        lock.write(&InstallRecord {
            daemon_stopped,
            ..update_record()
        })
        .unwrap();

        assert!(scan_install_recovery(
            &mut lock,
            "2.0.0",
            || Ok(EffectiveLifecycleMode::Configured(mode)),
            || panic!("only a stopped background daemon is automatically restored"),
        )
        .unwrap()
        .is_none());
        assert!(!directory.join("update-install.json").exists());
        drop(lock);
        assert!(
            install_record::try_lock_at_login(directory, std::time::SystemTime::now())
                .unwrap()
                .is_some()
        );
    }
}

#[test]
fn a_manual_daemon_stays_stopped_until_start_and_a_failed_spawn_keeps_the_notice() {
    let profile = tempfile::tempdir().unwrap();
    let directory = profile.path();
    let mut lock = install_record::try_lock(directory).unwrap().unwrap();
    let recovery = scan_stopped_manual_record(&mut lock, "2.0.0");
    assert!(matches!(
        recovery.notice,
        InstallRecoveryNotice::ManualDaemonStopped
    ));
    assert!(directory.join("update-install.json").exists());

    assert!(recovery
        .resolve(&mut lock, InstallRecoveryAction::Start, || {
            Err(install_failed("fixture daemon launch failure"))
        })
        .is_err());
    assert!(directory.join("update-install.json").exists());

    let started = std::cell::Cell::new(false);
    recovery
        .resolve(&mut lock, InstallRecoveryAction::Start, || {
            started.set(true);
            Ok(())
        })
        .unwrap();
    assert!(started.get());
    assert!(!directory.join("update-install.json").exists());
}

#[test]
fn dismissing_the_manual_notice_clears_both_notices_without_starting_the_daemon() {
    let profile = tempfile::tempdir().unwrap();
    let directory = profile.path();
    let mut lock = install_record::try_lock(directory).unwrap().unwrap();
    let recovery = scan_stopped_manual_record(&mut lock, "1.0.0");
    assert!(matches!(
        recovery.notice,
        InstallRecoveryNotice::UpdateFailedAndDaemonStopped { ref version } if version == "2.0.0"
    ));

    recovery
        .resolve(&mut lock, InstallRecoveryAction::Dismiss, || {
            panic!("dismissing must leave the daemon stopped")
        })
        .unwrap();
    assert!(!directory.join("update-install.json").exists());
}

#[test]
fn stale_recovery_actions_leave_even_an_identical_new_install_record_alone() {
    let profile = tempfile::tempdir().unwrap();
    let directory = profile.path();
    let recovery = {
        let mut lock = install_record::try_lock(directory).unwrap().unwrap();
        scan_stopped_manual_record(&mut lock, "2.0.0")
    };
    {
        let mut lock = install_record::try_lock(directory).unwrap().unwrap();
        lock.write(&InstallRecord {
            daemon_stopped: true,
            ..update_record()
        })
        .unwrap();
    }
    let mut lock = install_record::try_lock(directory).unwrap().unwrap();
    for action in [InstallRecoveryAction::Start, InstallRecoveryAction::Dismiss] {
        recovery
            .resolve(&mut lock, action, || {
                panic!("a stale action must not start the daemon")
            })
            .unwrap();
        assert!(directory.join("update-install.json").exists());
    }
}

fn scan_stopped_manual_record(lock: &mut InstallLock, running_version: &str) -> InstallRecovery {
    lock.write(&InstallRecord {
        daemon_stopped: true,
        ..update_record()
    })
    .unwrap();
    scan_install_recovery(
        lock,
        running_version,
        || {
            Ok(EffectiveLifecycleMode::Configured(
                LocalLifecycleMode::Manual,
            ))
        },
        || panic!("the user must start a manual daemon"),
    )
    .unwrap()
    .unwrap()
}

fn read_install_record(directory: &Path) -> Value {
    serde_json::from_reader(File::open(directory.join("update-install.json")).unwrap()).unwrap()
}

impl DaemonForInstall for MockInstallDaemon<'_> {
    type Target = LocalLifecycleMode;

    async fn prepare(
        &self,
    ) -> Result<Option<(EffectiveLifecycleMode, LocalLifecycleMode)>, ShellError> {
        Ok(self
            .mode
            .map(|mode| (EffectiveLifecycleMode::Configured(mode), mode)))
    }

    async fn stop(&self, target: LocalLifecycleMode) -> Result<ManagedStopOutcome, ShellError> {
        assert_eq!(self.mode, Some(target));
        assert_eq!(
            read_install_record(self.directory),
            json!({
                "fromVersion": "1.0.0", "targetVersion": "2.0.0", "daemonStopped": false,
            })
        );
        let desktop = LocalDaemon::for_desktop(
            self.directory.join(crate::agent_daemon::PROFILE_DIRECTORY),
            None,
            None,
        );
        assert!(desktop.lock_interactive_launch().unwrap().is_none());
        assert!(
            install_record::try_lock_at_login(self.directory, std::time::SystemTime::now())
                .unwrap()
                .is_none()
        );
        self.outcome.clone()
    }

    fn restart(&self) -> Result<(), ShellError> {
        assert_eq!(read_install_record(self.directory)["daemonStopped"], true);
        assert!(!self.restarted.replace(true));
        Ok(())
    }
}

async fn check_install_lifecycle(mode: LocalLifecycleMode) {
    let profile = tempfile::tempdir().unwrap();
    let directory = profile.path();
    let progress = InstallProgress::default();
    let daemon = MockInstallDaemon {
        directory,
        mode: Some(mode),
        outcome: Ok(ManagedStopOutcome::Stopped),
        restarted: std::cell::Cell::new(false),
    };
    let confirm = async |actual| {
        assert_eq!(actual, EffectiveLifecycleMode::Configured(mode));
        assert!(!directory.join("update-install.json").exists());
        true
    };

    let outcome = install_with_daemon(
        &mut lock_for_update(directory).unwrap(),
        update_record(),
        &progress,
        None,
        &daemon,
        async |_| false,
        async || panic!("dismissed confirmation must not install"),
    )
    .await;
    assert!(matches!(outcome.result, Ok(InstallAction::Cancelled)));
    assert!(!directory.join("update-install.json").exists());

    let stop_failure = MockInstallDaemon {
        outcome: Err(ShellError::new(
            metheus_protocol::ShellProblem::ShellUpdateDaemonStopFailed,
            "fixture stop failure",
        )),
        ..daemon
    };
    let outcome = install_with_daemon(
        &mut lock_for_update(directory).unwrap(),
        update_record(),
        &progress,
        None,
        &stop_failure,
        confirm,
        async || panic!("failed daemon stop must not install"),
    )
    .await;
    let error = outcome.result.err().expect("expected a stop failure");
    assert_eq!(
        serde_json::to_value(error).unwrap()["code"],
        "shell_update_daemon_stop_failed"
    );
    assert!(!directory.join("update-install.json").exists());
    assert!(!stop_failure.restarted.get());

    let daemon = MockInstallDaemon {
        outcome: Ok(ManagedStopOutcome::Stopped),
        ..stop_failure
    };
    let outcome = install_with_daemon(
        &mut lock_for_update(directory).unwrap(),
        update_record(),
        &progress,
        None,
        &daemon,
        confirm,
        async || {
            assert_eq!(read_install_record(directory)["daemonStopped"], true);
            assert!(!daemon.restarted.get());
            Err(install_failed("fixture install failure"))
        },
    )
    .await;
    let error = outcome.result.err().expect("expected an install failure");
    assert_eq!(
        serde_json::to_value(error).unwrap()["code"],
        "shell_update_install_failed"
    );
    assert!(daemon.restarted.get());
    assert!(!directory.join("update-install.json").exists());
    assert!(
        install_record::try_lock_at_login(directory, std::time::SystemTime::now())
            .unwrap()
            .is_some()
    );

    let daemon = MockInstallDaemon {
        directory,
        mode: None,
        outcome: Ok(ManagedStopOutcome::NotManaged),
        restarted: std::cell::Cell::new(false),
    };
    let mut lock = lock_for_update(directory).unwrap();
    let outcome = install_with_daemon(
        &mut lock,
        update_record(),
        &progress,
        None,
        &daemon,
        async |_| panic!("no confirmation without a running Managed Agent Daemon"),
        async || {
            assert_eq!(read_install_record(directory)["daemonStopped"], false);
            Ok(())
        },
    )
    .await;
    let InstallAction::Restart(installing) = outcome.result.unwrap() else {
        panic!("successful install should restart the desktop");
    };
    installing.restart(lock);
    assert!(!daemon.restarted.get());
    assert!(install_record::try_lock(directory).unwrap().is_none());
    assert!(progress.request_exit(Some(RESTART_EXIT_CODE)));
}

#[tokio::test]
async fn a_retry_preserves_the_manual_notice_if_the_installer_fails_again() {
    let profile = tempfile::tempdir().unwrap();
    let directory = profile.path();
    let mut lock = lock_for_update(directory).unwrap();
    let recovery = Some(scan_stopped_manual_record(&mut lock, "1.0.0"));
    let daemon = MockInstallDaemon {
        directory,
        mode: None,
        outcome: Ok(ManagedStopOutcome::NotManaged),
        restarted: std::cell::Cell::new(false),
    };
    let progress = InstallProgress::default();
    let InstallWithDaemonOutcome { result, recovery } = install_with_daemon(
        &mut lock,
        update_record(),
        &progress,
        recovery,
        &daemon,
        async |_| panic!("the daemon is already stopped"),
        async || {
            assert_eq!(read_install_record(directory)["daemonStopped"], true);
            Err(install_failed("fixture retry failure"))
        },
    )
    .await;
    let error = result.err().expect("expected an install failure on retry");
    assert_eq!(
        serde_json::to_value(error).unwrap()["code"],
        "shell_update_install_failed"
    );
    assert!(!daemon.restarted.get());
    recovery
        .unwrap()
        .resolve(&mut lock, InstallRecoveryAction::Dismiss, || {
            panic!("dismissing must leave the daemon stopped")
        })
        .unwrap();
    assert!(!directory.join("update-install.json").exists());
}

#[tokio::test]
async fn background_install_recovers_the_daemon_if_installation_fails() {
    check_install_lifecycle(LocalLifecycleMode::Background).await;
}

#[tokio::test]
async fn app_bound_install_recovers_the_daemon_if_installation_fails() {
    check_install_lifecycle(LocalLifecycleMode::AppBound).await;
}

#[tokio::test]
async fn manual_install_recovers_the_daemon_if_installation_fails() {
    check_install_lifecycle(LocalLifecycleMode::Manual).await;
}

#[tokio::test]
async fn an_installer_that_never_returns_leaves_the_windows_handoff_record() {
    use std::time::SystemTime;

    let profile = tempfile::tempdir().unwrap();
    let directory = profile.path();
    let daemon = MockInstallDaemon {
        directory,
        mode: Some(LocalLifecycleMode::Manual),
        outcome: Ok(ManagedStopOutcome::Stopped),
        restarted: std::cell::Cell::new(false),
    };
    let installer_entered = std::cell::Cell::new(false);
    {
        let progress = InstallProgress::default();
        let mut lock = lock_for_update(directory).unwrap();
        let mut handoff = pin!(install_with_daemon(
            &mut lock,
            update_record(),
            &progress,
            None,
            &daemon,
            async |_| true,
            async || {
                installer_entered.set(true);
                std::future::pending().await
            }
        ));
        poll_fn(|cx| {
            assert!(handoff.as_mut().poll(cx).is_pending());
            assert!(installer_entered.get());
            assert!(progress.blocks_close());
            assert!(!progress.request_exit(None));
            Poll::Ready(())
        })
        .await;
    }
    // Simulate process exit closing the lock but skipping all post-install code.
    assert_eq!(
        read_install_record(directory),
        json!({
            "fromVersion": "1.0.0", "targetVersion": "2.0.0", "daemonStopped": true,
        })
    );
    assert!(!daemon.restarted.get());
    let now = SystemTime::now();
    assert!(install_record::try_lock_at_login(directory, now)
        .unwrap()
        .is_none());
    assert!(
        install_record::try_lock_at_login(directory, now + Duration::from_secs(15 * 60 + 1))
            .unwrap()
            .is_some()
    );
    let desktop = LocalDaemon::for_desktop(
        directory.join(crate::agent_daemon::PROFILE_DIRECTORY),
        None,
        None,
    );
    let mut lock = desktop.lock_interactive_launch().unwrap().unwrap();
    let recovery = scan_install_recovery(
        &mut lock,
        "1.0.0",
        || {
            Ok(EffectiveLifecycleMode::Configured(
                LocalLifecycleMode::Manual,
            ))
        },
        || panic!("the user must start a manual daemon"),
    )
    .unwrap()
    .unwrap();
    assert!(matches!(
        recovery.notice,
        InstallRecoveryNotice::UpdateFailedAndDaemonStopped { ref version } if version == "2.0.0"
    ));
}

#[tokio::test]
async fn rejects_a_different_or_corrupted_cached_release_before_install() {
    let profile = tempfile::tempdir().unwrap();
    let directory = profile.path().join("updates");
    let cache = AppUpdates::new(Ok(directory.clone()));
    let feed = Feed::bind().await;
    feed.cache_v2(&cache).await;

    let error = cache
        .install_cached(
            feed.updater(true),
            "1.9.0",
            |_| {},
            async |_| panic!("must not substitute the cached version"),
        )
        .await
        .unwrap_err();
    assert_eq!(
        serde_json::to_value(error).unwrap()["code"],
        "shell_update_unavailable"
    );
    assert_eq!(cache.state().ready.unwrap().version, "2.0.0");

    std::fs::write(directory.join("2.0.0/package"), b"corrupt").unwrap();
    let mut last_state = None;
    let error = cache
        .install_cached(
            feed.updater(true),
            "2.0.0",
            |state| last_state = Some(state),
            async |_| panic!("must not install a corrupted package"),
        )
        .await
        .unwrap_err();
    assert_eq!(
        serde_json::to_value(error).unwrap()["code"],
        "shell_update_unavailable"
    );
    assert!(last_state.unwrap().ready.is_none());
}

#[tokio::test]
async fn concurrent_checks_wait_and_reuse_the_verified_package() {
    let profile = tempfile::tempdir().unwrap();
    let cache = AppUpdates::new(Ok(profile.path().join("updates")));
    let feed = Feed::bind().await;
    let manifest = feed.manifest("2.0.0", SIGNATURE_V2);
    let (downloading, first_started) = oneshot::channel();
    let (finish_download, finish) = oneshot::channel();
    let mut downloading = Some(downloading);

    let (first, second, ()) = tokio::join!(
        cache.check(Ok(feed.updater(false)), move |state| {
            if matches!(state.activity, UpdateActivity::Downloading { .. }) {
                downloading.take().unwrap().send(()).unwrap();
            }
        }),
        async {
            first_started.await.unwrap();
            let mut second = pin!(cache.check(Ok(feed.updater(false)), |_| {}));
            poll_fn(|cx| {
                assert!(second.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
            assert!(matches!(
                cache.state().activity,
                UpdateActivity::Downloading { .. }
            ));
            finish_download.send(()).unwrap();
            second.await
        },
        async {
            feed.announce(&manifest).await;
            finish.await.unwrap();
            feed.reply("/package", "200 OK", PACKAGE_V2).await;
            feed.announce(&manifest).await;
        }
    );
    first.unwrap();
    second.unwrap();
    assert_eq!(cache.state().ready.unwrap().version, "2.0.0");
}

#[tokio::test]
async fn a_replacement_keeps_the_old_package_until_the_new_package_verifies() {
    let profile = tempfile::tempdir().unwrap();
    let directory = profile.path().join("updates");
    let cache = AppUpdates::new(Ok(directory.clone()));
    let feed = Feed::bind().await;
    feed.cache_v2(&cache).await;
    let manifest = feed.manifest("3.0.0", SIGNATURE_V3);
    let old = directory.join("2.0.0");
    let new = directory.join("3.0.0");

    for package in [b"corrupt".as_slice(), PACKAGE_V3] {
        let (result, ()) = tokio::join!(cache.check(Ok(feed.updater(false)), |_| {}), async {
            feed.announce(&manifest).await;
            assert_eq!(std::fs::read(old.join("package")).unwrap(), PACKAGE_V2);
            assert!(!new.exists());
            feed.reply("/package", "200 OK", package).await;
        });
        if package == PACKAGE_V3 {
            result.unwrap();
        } else {
            assert_eq!(
                serde_json::to_value(result.unwrap_err()).unwrap()["code"],
                "shell_update_download_failed"
            );
            assert_eq!(cache.state().ready.unwrap().version, "2.0.0");
            assert_eq!(std::fs::read(old.join("package")).unwrap(), PACKAGE_V2);
            assert!(!new.exists());
        }
    }
    assert_eq!(std::fs::read(new.join("package")).unwrap(), PACKAGE_V3);
    assert_eq!(cache.state().ready.unwrap().version, "3.0.0");
    assert!(!old.exists());
    assert_eq!(std::fs::read_dir(directory).unwrap().count(), 1);
}

#[tokio::test]
async fn offline_restore_removes_a_corrupted_package() {
    let profile = tempfile::tempdir().unwrap();
    let directory = profile.path().join("updates");
    let cache = AppUpdates::new(Ok(directory.clone()));
    let feed = Feed::bind().await;
    feed.cache_v2(&cache).await;
    std::fs::write(directory.join("2.0.0/package"), b"corrupt").unwrap();

    assert!(cache
        .restore(feed.updater(true), |_| {})
        .await
        .unwrap()
        .is_none());
    assert!(cache.state().ready.is_none());
    assert!(matches!(cache.state().activity, UpdateActivity::Idle));
    assert!(!directory.join("2.0.0").exists());
}

#[tokio::test]
async fn a_failed_feed_check_still_discards_a_corrupted_ready_package() {
    let profile = tempfile::tempdir().unwrap();
    let directory = profile.path().join("updates");
    let cache = AppUpdates::new(Ok(directory.clone()));
    let feed = Feed::bind().await;
    feed.cache_v2(&cache).await;
    std::fs::write(directory.join("2.0.0/package"), b"corrupt").unwrap();

    let (result, ()) = tokio::join!(
        cache.check(Ok(feed.updater(false)), |_| {}),
        feed.reply("/latest.json", "404 Not Found", b"")
    );
    assert_eq!(
        serde_json::to_value(result.unwrap_err()).unwrap()["code"],
        "shell_update_check_failed"
    );
    assert!(cache.state().ready.is_none());
    assert!(!directory.join("2.0.0").exists());
}

#[tokio::test]
async fn offline_restore_removes_the_current_version_after_an_upgrade() {
    let profile = tempfile::tempdir().unwrap();
    let directory = profile.path().join("updates");
    let cache = AppUpdates::new(Ok(directory.clone()));
    let feed = Feed::bind().await;
    feed.cache_v2(&cache).await;

    let upgraded = AppUpdates::new(Ok(directory.clone()));
    let result = upgraded
        .restore(feed.updater_for("2.0.0", true), |_| {})
        .await;
    assert!(result.unwrap().is_none());
    assert!(!directory.join("2.0.0").exists());
}

#[tokio::test]
async fn feed_and_download_http_failures_have_distinct_codes() {
    let profile = tempfile::tempdir().unwrap();
    let cache = AppUpdates::new(Ok(profile.path().join("updates")));
    let feed = Feed::bind().await;
    let (check, ()) = tokio::join!(
        cache.check(Ok(feed.updater(false)), |_| {}),
        feed.reply("/latest.json", "404 Not Found", b"")
    );
    assert_eq!(
        serde_json::to_value(check.unwrap_err()).unwrap()["code"],
        "shell_update_check_failed"
    );

    let (download, ()) = tokio::join!(cache.check(Ok(feed.updater(false)), |_| {}), async {
        feed.announce(&feed.manifest("2.0.0", SIGNATURE_V2)).await;
        feed.reply("/package", "500 Internal Server Error", b"")
            .await;
    });
    let error = serde_json::to_value(download.unwrap_err()).unwrap();
    assert_eq!(error["code"], "shell_update_download_failed");
    let state = serde_json::to_value(cache.state()).unwrap();
    assert_eq!(
        state["activity"],
        json!({ "kind": "error", "error": error })
    );
    assert!(state["ready"].is_null());
}
