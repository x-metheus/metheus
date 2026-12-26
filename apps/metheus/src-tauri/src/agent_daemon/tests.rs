use std::path::Path;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use metheus_daemon_instance::ManagedSessionIdentity;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener as AsyncTcpListener, TcpSocket};

use super::*;

struct StopOnDrop(LocalDaemon);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        if let Ok(Some(process)) = self.0.child.get_mut() {
            let _ = process.process.kill();
            let _ = process.process.wait();
        }
    }
}

impl From<Child> for LocalChild {
    fn from(process: Child) -> Self {
        Self {
            process,
            readiness: None,
        }
    }
}

fn launcher(profile: &Path, home: &Path) -> LocalDaemon {
    LocalDaemon::new(profile.into(), None, DaemonHome::at(home), None)
}

fn configure(home: &Path, port: u16) {
    fs::write(home.join("config.toml"), format!("listen_port = {port}\n")).unwrap();
}

fn reserve_loopback_port() -> TcpSocket {
    let socket = TcpSocket::new_v4().unwrap();
    socket.bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    socket
}

#[test]
fn an_unselected_or_disabled_local_launch_leaves_the_daemon_home_alone() {
    let profile = tempfile::tempdir().unwrap();
    let home = profile.path().join(".metheus");
    let daemon = launcher(profile.path(), &home);
    assert!(daemon
        .start_if_needed(LaunchIntent::Reconnect, LaunchMode::Normal)
        .unwrap()
        .is_none());
    assert!(!home.exists());

    fs::create_dir(&home).unwrap();
    let reserved = reserve_loopback_port();
    configure(&home, reserved.local_addr().unwrap().port());
    daemon
        .set_lifecycle_mode(LocalLifecycleMode::Manual, &TestRegistrar::default())
        .unwrap();
    assert!(daemon
        .start_if_needed(LaunchIntent::Pair, LaunchMode::Normal)
        .unwrap()
        .is_none());
    assert_eq!(fs::read_dir(home).unwrap().count(), 1);
}

#[test]
fn unpaired_startup_uses_the_default_origin_without_reading_local_config() {
    let profile = tempfile::tempdir().unwrap();
    let home = profile.path().join(".metheus");
    fs::create_dir(&home).unwrap();
    configure(&home, 19123);
    let daemon = launcher(profile.path(), &home);

    assert_eq!(daemon.origin(), LocalDaemon::default_origin());
    assert!(daemon
        .start_if_needed(LaunchIntent::Reconnect, LaunchMode::Retry)
        .unwrap()
        .is_none());
}

#[derive(Default)]
struct TestRegistrar {
    updates: std::cell::RefCell<Vec<LoginStartup>>,
    unavailable: std::cell::Cell<bool>,
}

impl AutostartRegistrar for TestRegistrar {
    type Error = std::io::Error;

    fn update(&self, startup: LoginStartup) -> Result<(), Self::Error> {
        self.updates.borrow_mut().push(startup);
        if self.unavailable.get() {
            return Err(std::io::Error::other("fixture login registration failure"));
        }
        Ok(())
    }
}

#[test]
fn retrying_a_login_update_preserves_the_selected_mode() {
    let profile = tempfile::tempdir().unwrap();
    let home = profile.path().join(".metheus");
    let daemon = launcher(profile.path(), &home);
    let registrar = TestRegistrar::default();
    registrar.unavailable.set(true);

    let error = daemon
        .set_lifecycle_mode(LocalLifecycleMode::Background, &registrar)
        .unwrap_err();
    assert_eq!(
        serde_json::to_value(error).unwrap()["code"],
        "shell_local_login_autostart_failed"
    );
    assert_eq!(
        launcher(profile.path(), &home).lifecycle_mode().unwrap(),
        LocalLifecycleMode::Background
    );

    registrar.unavailable.set(false);
    daemon
        .set_lifecycle_mode(LocalLifecycleMode::Background, &registrar)
        .unwrap();
    assert_eq!(*registrar.updates.borrow(), [LoginStartup::Enabled; 2]);
}

#[test]
fn a_failed_mode_write_leaves_login_registration_alone() {
    let profile = tempfile::tempdir().unwrap();
    let home = profile.path().join(".metheus");
    fs::create_dir(profile.path().join("lifecycle-mode.json")).unwrap();
    let daemon = launcher(profile.path(), &home);
    let registrar = TestRegistrar::default();

    let error = daemon
        .set_lifecycle_mode(LocalLifecycleMode::Background, &registrar)
        .unwrap_err();
    assert_eq!(
        serde_json::to_value(error).unwrap()["code"],
        "shell_local_autostart_failed"
    );
    assert!(registrar.updates.borrow().is_empty());
}

#[tokio::test]
async fn login_skips_daemon_home_unless_paired_local_and_explicitly_background() {
    let profile = tempfile::tempdir().unwrap();
    let home = profile.path().join(".metheus");
    fs::create_dir(&home).unwrap();
    fs::write(home.join("config.toml"), "listen_port = [").unwrap();
    let registrar = TestRegistrar::default();
    let paired = LocalDaemon::new(
        profile.path().into(),
        None,
        DaemonHome::at(&home),
        Some((Uuid::nil(), LocalDaemon::default_origin())),
    );
    assert_eq!(
        paired.lifecycle_mode().unwrap(),
        LocalLifecycleMode::Background
    );
    paired.start_at_login().await.unwrap();
    assert!(!profile.path().join(LIFECYCLE_MODE_FILE).exists());
    assert!(registrar.updates.borrow().is_empty());

    for mode in [LocalLifecycleMode::Manual, LocalLifecycleMode::AppBound] {
        paired.set_lifecycle_mode(mode, &registrar).unwrap();
        paired.start_at_login().await.unwrap();
    }
    assert_eq!(*registrar.updates.borrow(), [LoginStartup::Disabled; 2]);

    paired
        .set_lifecycle_mode(LocalLifecycleMode::Background, &registrar)
        .unwrap();
    let unpaired = launcher(profile.path(), &home);
    unpaired.start_at_login().await.unwrap();
    let error = paired.start_at_login().await.unwrap_err();
    assert_eq!(
        serde_json::to_value(error).unwrap()["code"],
        "shell_local_daemon_config_invalid"
    );

    registrar.unavailable.set(true);
    let error = paired
        .set_lifecycle_mode(LocalLifecycleMode::Manual, &registrar)
        .unwrap_err();
    assert_eq!(
        serde_json::to_value(error).unwrap()["code"],
        "shell_local_login_autostart_failed"
    );
    paired.start_at_login().await.unwrap();
}

#[test]
fn local_launch_rejects_an_invalid_listen_port() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = fixture.path().join("instance");
    let daemon = launcher(fixture.path(), &directory);
    fs::create_dir(&directory).unwrap();
    fs::write(directory.join("config.toml"), "listen_port = 'invalid'\n").unwrap();
    let error = daemon
        .start_if_needed(LaunchIntent::Pair, LaunchMode::Normal)
        .unwrap_err();
    assert_eq!(
        serde_json::to_value(error).unwrap()["code"],
        "shell_local_daemon_config_invalid"
    );
    assert!(daemon.child.lock().unwrap().is_none());
}

async fn accept_health_request(listener: &AsyncTcpListener) -> tokio::net::TcpStream {
    let (stream, _) = tokio::time::timeout(REQUEST_TIMEOUT * 2, listener.accept())
        .await
        .expect("expected health connection before deadline")
        .unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    tokio::time::timeout(REQUEST_TIMEOUT, reader.read_line(&mut line))
        .await
        .expect("health request line")
        .unwrap();
    assert_eq!(line.trim_end(), "GET /health HTTP/1.1");
    loop {
        line.clear();
        let read = tokio::time::timeout(REQUEST_TIMEOUT, reader.read_line(&mut line))
            .await
            .expect("health request header")
            .unwrap();
        assert_ne!(read, 0);
        if line == "\r\n" {
            break;
        }
        assert!(
            !line.to_ascii_lowercase().starts_with("authorization:"),
            "the health request carried authorization"
        );
        assert!(
            !line
                .to_ascii_lowercase()
                .starts_with(PROTOCOL_VERSION_HEADER),
            "the health request carried a protocol version header"
        );
    }
    reader.into_inner()
}

async fn report_health(listener: &AsyncTcpListener, service: &str, id: Uuid) {
    let mut stream = accept_health_request(listener).await;
    let body = serde_json::json!({"service": service, "instanceId": id, "protocolVersion": PROTOCOL_VERSION});
    write_health(&mut stream, &body.to_string()).await;
}

async fn write_health(stream: &mut tokio::net::TcpStream, body: &str) {
    let response = format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await.unwrap();
}

async fn accept_authenticated_request(
    listener: &AsyncTcpListener,
    expected_request: &str,
    token: &str,
) -> tokio::net::TcpStream {
    tokio::time::timeout(REQUEST_TIMEOUT, async {
        let (stream, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert_eq!(line.trim_end(), expected_request);
        let mut presented = None;
        loop {
            line.clear();
            assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some((_, value)) = line
                .split_once(':')
                .filter(|(name, _)| name.eq_ignore_ascii_case(MANAGED_SHUTDOWN_TOKEN_HEADER))
            {
                presented = Some(value.trim().to_owned());
            }
        }
        assert_eq!(presented.as_deref(), Some(token));
        reader.into_inner()
    })
    .await
    .expect("the expected authenticated request must arrive before timeout")
}

async fn report_managed_session(
    listener: &AsyncTcpListener,
    token: &str,
    identity: Option<(Uuid, Uuid)>,
) {
    let mut stream =
        accept_authenticated_request(listener, "GET /internal/managed-session HTTP/1.1", token)
            .await;
    if let Some((id, boot)) = identity {
        let body = serde_json::json!({"instanceId": id, "bootId": boot, "pid": MANAGED_PID});
        write_health(&mut stream, &body.to_string()).await;
    } else {
        stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn reconnect_only_marks_the_active_managed_boot_as_managed() {
    let profile = tempfile::tempdir().unwrap();
    let home = profile.path().join("home");
    fs::create_dir(&home).unwrap();
    let id = Uuid::new_v4();
    fs::write(home.join("instance-id"), id.to_string()).unwrap();
    let listener = AsyncTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    fs::write(
        home.join("config.toml"),
        format!(
            "listen_port = {}\nfuture_daemon_setting = true\n",
            address.port()
        ),
    )
    .unwrap();
    assert_eq!(
        configured_address(&DaemonHome::at(&home).unwrap()).unwrap(),
        address
    );
    let daemon = LocalDaemon::new(
        profile.path().into(),
        None,
        DaemonHome::at(&home),
        Some((id, local_origin(address))),
    );
    let boot = Uuid::new_v4();
    let token = URL_SAFE_NO_PAD.encode([7; 32]);
    fs::write(
        profile.path().join(MANAGED_SESSION_FILE),
        serde_json::json!({"instanceId": id, "bootId": boot, "token": token, "address": address})
            .to_string(),
    )
    .unwrap();
    for (identity, managed) in [
        (Some((id, boot)), true),
        (None, false),
        (Some((id, Uuid::new_v4())), false),
        (Some((Uuid::new_v4(), boot)), false),
    ] {
        let (ready, ()) = tokio::join!(daemon.readiness(address, LaunchIntent::Reconnect), async {
            report_health(&listener, SERVICE, id).await;
            report_managed_session(&listener, &token, identity).await;
        });
        let ready = serde_json::to_value(ready.unwrap().unwrap()).unwrap();
        assert_eq!(ready["attached"], true);
        assert_eq!(ready["managed"], managed);
        assert_eq!(ready["protocolVersion"], PROTOCOL_VERSION);
    }
}

#[tokio::test]
async fn app_bound_exit_waits_for_the_adopted_daemon_to_finish_shutdown() {
    let profile = tempfile::tempdir().unwrap();
    let home = profile.path().join("home");
    fs::create_dir(&home).unwrap();
    let id = Uuid::new_v4();
    fs::write(home.join("instance-id"), id.to_string()).unwrap();
    let listener = AsyncTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    configure(&home, address.port());
    let daemon = LocalDaemon::new(
        profile.path().into(),
        None,
        DaemonHome::at(&home),
        Some((id, local_origin(address))),
    );
    let registrar = TestRegistrar::default();
    daemon
        .set_lifecycle_mode(LocalLifecycleMode::Background, &registrar)
        .unwrap();
    let boot = Uuid::new_v4();
    let token = URL_SAFE_NO_PAD.encode([9; 32]);
    let session = profile.path().join("managed-session.json");
    fs::write(
        &session,
        serde_json::json!({"instanceId": id, "bootId": boot, "token": token, "address": address})
            .to_string(),
    )
    .unwrap();
    daemon
        .set_lifecycle_mode(LocalLifecycleMode::AppBound, &registrar)
        .unwrap();

    // A standalone restart of the same Daemon Home may leave a stale session file.
    let (standalone_exit, ()) = tokio::join!(daemon.shutdown_on_exit(), async {
        report_health(&listener, SERVICE, id).await;
        report_managed_session(&listener, &token, None).await;
    });
    standalone_exit.unwrap();
    assert!(session.exists());

    assert_managed_shutdown(&daemon, &listener, &session, id, boot, &token).await;
}

#[tokio::test]
async fn app_bound_exit_stops_the_managed_daemon_before_pairing_is_saved() {
    let profile = tempfile::tempdir().unwrap();
    let home = profile.path().join("home");
    fs::create_dir(&home).unwrap();
    let id = Uuid::new_v4();
    fs::write(home.join("instance-id"), id.to_string()).unwrap();
    let listener = AsyncTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    configure(&home, listener.local_addr().unwrap().port());
    let daemon = LocalDaemon::new(profile.path().into(), None, DaemonHome::at(&home), None);
    daemon
        .set_lifecycle_mode(LocalLifecycleMode::AppBound, &TestRegistrar::default())
        .unwrap();
    let boot = Uuid::new_v4();
    let token = URL_SAFE_NO_PAD.encode([8; 32]);
    let address = listener.local_addr().unwrap();
    let session = profile.path().join(MANAGED_SESSION_FILE);
    fs::write(
        &session,
        serde_json::json!({"instanceId": id, "bootId": boot, "token": token, "address": address})
            .to_string(),
    )
    .unwrap();
    let step_one = async || {
        let (ready, ()) = tokio::join!(daemon.readiness(address, LaunchIntent::Pair), async {
            report_health(&listener, SERVICE, id).await;
            report_managed_session(&listener, &token, Some((id, boot))).await;
        });
        assert!(ready.unwrap().unwrap().managed);
    };
    let local = crate::Connection {
        base_url: local_origin(address),
        token: "fixture".into(),
        local_instance_id: Some(id),
        native_credential: None,
    };
    let remote = crate::saved_https_connection("https://remote.example", "fixture");
    for replacement in [Some(remote), None] {
        step_one().await;
        daemon.set_saved_instance(Some(&local)).await;
        daemon.set_saved_instance(replacement.as_ref()).await;
        daemon.shutdown_on_exit().await.unwrap();
        assert!(session.exists());
        assert!(
            tokio::time::timeout(Duration::from_millis(20), listener.accept())
                .await
                .is_err()
        );
    }
    step_one().await;
    assert!(daemon
        .exchange_pairing_code(&local_origin(address), "", None)
        .await
        .is_err());
    assert_managed_shutdown(&daemon, &listener, &session, id, boot, &token).await;
}

const MANAGED_PID: u32 = 2345;

struct ManagedStopFixture {
    profile: tempfile::TempDir,
    instance: Uuid,
    boot: Uuid,
    token: String,
}

impl ManagedStopFixture {
    fn new(address: SocketAddr) -> Self {
        let fixture = Self {
            profile: tempfile::tempdir().unwrap(),
            instance: Uuid::new_v4(),
            boot: Uuid::new_v4(),
            token: URL_SAFE_NO_PAD.encode([3; 32]),
        };
        let record = SessionFile {
            identity: ManagedSessionIdentity {
                instance_id: fixture.instance,
                boot_id: fixture.boot,
            },
            token: fixture.token.clone(),
            address,
        };
        fs::write(fixture.session(), serde_json::to_vec(&record).unwrap()).unwrap();
        fixture
    }

    fn session(&self) -> PathBuf {
        self.profile.path().join(MANAGED_SESSION_FILE)
    }

    async fn report_process(&self, listener: &AsyncTcpListener, pid: Option<serde_json::Value>) {
        report_health(listener, SERVICE, self.instance).await;
        let mut stream = accept_authenticated_request(
            listener,
            "GET /internal/managed-session HTTP/1.1",
            &self.token,
        )
        .await;
        let mut body = serde_json::json!({"instanceId": self.instance, "bootId": self.boot});
        if let Some(pid) = pid {
            body["pid"] = pid;
        }
        write_health(&mut stream, &body.to_string()).await;
    }

    async fn accept_shutdown(&self, listener: &AsyncTcpListener) -> tokio::net::TcpStream {
        accept_authenticated_request(listener, "POST /internal/shutdown HTTP/1.1", &self.token)
            .await
    }
}

#[cfg(desktop)]
#[tokio::test]
async fn stopping_the_confirmed_daemon_waits_for_process_exit_after_session_cleanup() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    let listener = AsyncTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let fixture = ManagedStopFixture::new(listener.local_addr().unwrap());
    let daemon = LocalDaemon::for_desktop(fixture.profile.path().into(), None, None);
    let exited = Arc::new(AtomicBool::new(false));
    let process_polled = Arc::new(tokio::sync::Notify::new());
    let prepare = daemon.prepare_update_stop_with(|pid| {
        assert_eq!(pid.get(), MANAGED_PID);
        let exited = Arc::clone(&exited);
        let process_polled = Arc::clone(&process_polled);
        let mut checked_before_shutdown = false;
        Ok(move || {
            if std::mem::replace(&mut checked_before_shutdown, true) {
                process_polled.notify_one();
            }
            Ok(exited.load(Ordering::Acquire))
        })
    });
    let result = tokio::time::timeout(REQUEST_TIMEOUT * 2, async {
        let (target, ()) = tokio::join!(
            prepare,
            fixture.report_process(&listener, Some(MANAGED_PID.into()))
        );
        let target = target
            .unwrap()
            .expect("authenticate the running daemon before confirmation");
        // The requested stop must use the confirmed boot even if its session file disappears.
        fs::remove_file(fixture.session()).unwrap();
        let (result, ()) = tokio::join!(
            async {
                let result = daemon.stop_confirmed_update_daemon(target).await;
                assert!(
                    exited.load(Ordering::Acquire),
                    "shutdown returned before the daemon process exited"
                );
                result
            },
            async {
                let mut stream = fixture.accept_shutdown(&listener).await;
                drop(listener);
                stream
                    .write_all(
                        b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await
                    .unwrap();
                process_polled.notified().await;
                exited.store(true, Ordering::Release);
            },
        );
        result
    })
    .await
    .expect("the stop should finish after the process exits");
    assert_eq!(result.unwrap(), ManagedStopOutcome::Stopped);
    assert!(daemon.home.get().is_none());
}

#[tokio::test]
async fn app_bound_exit_leaves_the_daemon_running_without_a_valid_pid() {
    let listener = AsyncTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    let fixture = ManagedStopFixture::new(address);
    let home = fixture.profile.path().join("home");
    fs::create_dir(&home).unwrap();
    fs::write(home.join("instance-id"), fixture.instance.to_string()).unwrap();
    configure(&home, address.port());
    let daemon = LocalDaemon::new(
        fixture.profile.path().into(),
        None,
        DaemonHome::at(&home),
        Some((fixture.instance, local_origin(address))),
    );
    daemon
        .set_lifecycle_mode(LocalLifecycleMode::AppBound, &TestRegistrar::default())
        .unwrap();

    for pid in [None, Some(serde_json::Value::Null), Some(0.into())] {
        let (result, ()) = tokio::join!(
            daemon.shutdown_on_exit(),
            fixture.report_process(&listener, pid)
        );
        result.unwrap();
        assert!(fixture.session().exists());
    }
    assert!(matches!(
        listener.into_std().unwrap().accept(),
        Err(error) if error.kind() == ErrorKind::WouldBlock
    ));
}

#[tokio::test]
async fn app_bound_exit_after_a_remote_switch_ignores_the_old_daemon_config() {
    let socket = reserve_loopback_port();
    let fixture = ManagedStopFixture::new(socket.local_addr().unwrap());
    let home = fixture.profile.path().join("home");
    fs::create_dir(&home).unwrap();
    fs::write(home.join("instance-id"), fixture.instance.to_string()).unwrap();
    fs::write(home.join("config.toml"), "unknown-setting = true").unwrap();
    let daemon = launcher(fixture.profile.path(), &home);
    daemon
        .set_lifecycle_mode(LocalLifecycleMode::AppBound, &TestRegistrar::default())
        .unwrap();
    let remote = crate::saved_https_connection("https://remote.example", "fixture");
    daemon.set_saved_instance(Some(&remote)).await;

    daemon.shutdown_on_exit().await.unwrap();
    assert!(fixture.session().exists());
}

#[tokio::test]
async fn updates_fail_closed_on_unreadable_or_invalid_sessions_without_probing_the_saved_connection(
) {
    let listener = AsyncTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    let fixture = ManagedStopFixture::new(address);
    let daemon = LocalDaemon::for_desktop(
        fixture.profile.path().into(),
        None,
        Some((fixture.instance, local_origin(address))),
    );
    let verify = async || {
        let check = |error: ShellError| {
            let problem = serde_json::to_value(error).unwrap();
            assert_eq!(problem["code"], "shell_update_daemon_stop_failed");
            assert!(!problem.to_string().contains(&fixture.token));
        };
        #[cfg(desktop)]
        check(
            daemon
                .prepare_update_stop()
                .await
                .err()
                .expect("invalid session must block update preparation"),
        );
        check(
            daemon
                .stop_managed_daemon(ManagedStopScope::Update)
                .await
                .unwrap_err(),
        );
    };
    let path = fixture.session();
    let mut record = serde_json::json!({"instanceId": fixture.instance, "bootId": fixture.boot, "token": fixture.token});
    fs::write(&path, record.to_string()).unwrap();
    verify().await;
    for invalid_address in ["127.0.0.1:0", "192.0.2.1:8765", fixture.token.as_str()] {
        record["address"] = invalid_address.into();
        fs::write(&path, record.to_string()).unwrap();
        verify().await;
    }
    record["address"] = address.to_string().into();
    fs::write(&path, format!("{}{}", record, " ".repeat(1024))).unwrap();
    verify().await;
    record["token"] = "invalid".into();
    fs::write(&path, record.to_string()).unwrap();
    verify().await;
    fs::write(&path, b"{").unwrap();
    verify().await;
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    verify().await;
    fs::remove_dir(&path).unwrap();
    #[cfg(desktop)]
    assert!(daemon.prepare_update_stop().await.unwrap().is_none());
    assert_eq!(
        daemon
            .stop_managed_daemon(ManagedStopScope::Update)
            .await
            .unwrap(),
        ManagedStopOutcome::NotManaged
    );
    assert!(
        matches!(listener.into_std().unwrap().accept(), Err(error) if error.kind() == ErrorKind::WouldBlock)
    );
}

#[cfg(desktop)]
#[tokio::test]
async fn a_session_metadata_error_blocks_update_preparation() {
    let profile = tempfile::tempdir().unwrap();
    let invalid_directory = profile.path().join("not-a-directory");
    fs::write(&invalid_directory, b"invalid").unwrap();
    let daemon = LocalDaemon::for_desktop(invalid_directory, None, None);
    let error = daemon
        .prepare_update_stop()
        .await
        .err()
        .expect("session path is unreadable");
    assert_eq!(
        serde_json::to_value(error).unwrap()["code"],
        "shell_update_daemon_stop_failed"
    );
}

#[tokio::test]
async fn a_managed_session_with_no_listener_is_stale() {
    let listener = AsyncTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let fixture = ManagedStopFixture::new(listener.local_addr().unwrap());
    let daemon = LocalDaemon::for_desktop(fixture.profile.path().into(), None, None);
    drop(listener);

    #[cfg(desktop)]
    assert!(daemon.prepare_update_stop().await.unwrap().is_none());
    assert_eq!(
        daemon
            .stop_managed_daemon(ManagedStopScope::Update)
            .await
            .unwrap(),
        ManagedStopOutcome::Stale,
    );
    assert!(fixture.session().exists());
}

#[tokio::test]
async fn an_update_stop_fails_when_health_times_out() {
    let listener = AsyncTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let fixture = ManagedStopFixture::new(listener.local_addr().unwrap());
    let daemon = LocalDaemon::for_desktop(fixture.profile.path().into(), None, None);
    let (finished, wait_for_stop) = tokio::sync::oneshot::channel();
    let (result, ()) = tokio::join!(
        async {
            let result = daemon.stop_managed_daemon(ManagedStopScope::Update).await;
            finished.send(()).unwrap();
            result
        },
        async {
            let _stream = accept_health_request(&listener).await;
            wait_for_stop.await.unwrap();
        },
    );
    let error = serde_json::to_value(result.unwrap_err()).unwrap();
    assert_eq!(error["code"], "shell_update_daemon_stop_failed");
}

#[tokio::test]
async fn an_update_stop_fails_when_the_matching_managed_session_cannot_be_verified() {
    for response in [
        None,
        Some(&b""[..]),
        Some(&b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"[..]),
    ] {
        let listener = AsyncTcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let fixture = ManagedStopFixture::new(listener.local_addr().unwrap());
        let daemon = LocalDaemon::for_desktop(fixture.profile.path().into(), None, None);
        let (finished, wait_for_stop) = tokio::sync::oneshot::channel();
        let (result, ()) = tokio::join!(
            async {
                let result = daemon.stop_managed_daemon(ManagedStopScope::Update).await;
                let _ = finished.send(());
                result
            },
            async {
                report_health(&listener, SERVICE, fixture.instance).await;
                let mut stream = accept_authenticated_request(
                    &listener, "GET /internal/managed-session HTTP/1.1", &fixture.token,
                ).await;
                match response {
                    Some(bytes) => stream.write_all(bytes).await.unwrap(),
                    None => wait_for_stop.await.unwrap(),
                }
            },
        );
        let error = serde_json::to_value(result.unwrap_err()).unwrap();
        assert_eq!(error["code"], "shell_update_daemon_stop_failed", "response {response:?}");
    }
}

#[cfg(desktop)]
#[tokio::test]
async fn update_preparation_cannot_treat_a_malformed_health_response_as_a_stale_session() {
    let listener = AsyncTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let fixture = ManagedStopFixture::new(listener.local_addr().unwrap());
    let daemon = LocalDaemon::for_desktop(fixture.profile.path().into(), None, None);
    let (result, ()) = tokio::join!(daemon.prepare_update_stop(), async {
        let mut stream = accept_health_request(&listener).await;
        write_health(&mut stream, "{").await;
    });
    let error = result
        .err()
        .expect("unknown health must block update preparation");
    assert_eq!(
        serde_json::to_value(error).unwrap()["code"],
        "shell_update_daemon_stop_failed"
    );
}

#[tokio::test]
async fn a_non_metheus_server_on_the_recorded_port_is_not_managed() {
    let listener = AsyncTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let fixture = ManagedStopFixture::new(listener.local_addr().unwrap());
    let daemon = LocalDaemon::for_desktop(fixture.profile.path().into(), None, None);
    let (result, ()) = tokio::join!(
        daemon.stop_managed_daemon(ManagedStopScope::Update),
        report_health(&listener, "other-service", fixture.instance),
    );
    assert_eq!(result.unwrap(), ManagedStopOutcome::NotManaged);
}

#[cfg(desktop)]
#[test]
fn restoring_an_update_reuses_a_running_daemons_home_lock() {
    let profile = tempfile::tempdir().unwrap();
    let home = || DaemonHome::at(profile.path().join("home"));
    let _running = home().unwrap().lock().unwrap();
    let daemon = LocalDaemon::new(profile.path().into(), None, home(), None);
    daemon.restore_after_update().unwrap();
    assert!(daemon.child.lock().unwrap().is_none());
}

#[tokio::test]
async fn a_standalone_daemon_with_the_same_home_is_never_stopped() {
    let listener = AsyncTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let fixture = ManagedStopFixture::new(listener.local_addr().unwrap());
    let daemon = LocalDaemon::for_desktop(fixture.profile.path().into(), None, None);
    #[cfg(desktop)]
    {
        let (target, ()) = tokio::join!(daemon.prepare_update_stop(), async {
            report_health(&listener, SERVICE, fixture.instance).await;
            report_managed_session(&listener, &fixture.token, None).await;
        });
        assert!(target.unwrap().is_none());
    }
    let (result, ()) = tokio::join!(
        daemon.stop_managed_daemon(ManagedStopScope::Update),
        async {
            report_health(&listener, SERVICE, fixture.instance).await;
            report_managed_session(&listener, &fixture.token, None).await;
        }
    );
    assert_eq!(result.unwrap(), ManagedStopOutcome::NotManaged);
    assert!(matches!(
        listener.into_std().unwrap().accept(),
        Err(error) if error.kind() == ErrorKind::WouldBlock
    ));
}

#[tokio::test]
async fn a_failed_shutdown_returns_a_coded_error() {
    let listener = AsyncTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let fixture = ManagedStopFixture::new(listener.local_addr().unwrap());
    let daemon = LocalDaemon::for_desktop(fixture.profile.path().into(), None, None);
    let (result, ()) = tokio::join!(
        daemon.stop_managed_daemon_with(ManagedStopScope::Update, |_| Ok(|| Ok(false))),
        async {
            fixture
                .report_process(&listener, Some(MANAGED_PID.into()))
                .await;
            let mut stream = fixture.accept_shutdown(&listener).await;
            stream
                .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
        },
    );
    let error = serde_json::to_value(result.unwrap_err()).unwrap();
    assert_eq!(error["code"], "shell_update_daemon_stop_failed");
    assert!(daemon.home.get().is_none());
}

#[tokio::test]
async fn an_update_cannot_stop_an_authenticated_daemon_without_a_valid_pid() {
    let listener = AsyncTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let fixture = ManagedStopFixture::new(listener.local_addr().unwrap());
    let daemon = LocalDaemon::for_desktop(fixture.profile.path().into(), None, None);
    for pid in [None, Some(serde_json::Value::Null), Some(0.into())] {
        let (result, ()) = tokio::join!(
            daemon.stop_managed_daemon_with(
                ManagedStopScope::Update,
                |_| -> std::io::Result<fn() -> std::io::Result<bool>> {
                    panic!("an unavailable PID must not open a process watcher")
                }
            ),
            fixture.report_process(&listener, pid.clone())
        );
        let error = serde_json::to_value(result.unwrap_err()).unwrap();
        assert_eq!(
            error["code"], "shell_update_daemon_stop_failed",
            "pid {pid:?}"
        );
        assert_eq!(
            error["output"], "Could not read the local Agent Daemon's managed session",
            "pid {pid:?}"
        );
    }
    assert!(matches!(
        listener.into_std().unwrap().accept(),
        Err(error) if error.kind() == ErrorKind::WouldBlock
    ));
}

#[tokio::test]
async fn lifecycle_info_distinguishes_corruption_from_the_default_mode() {
    let profile = tempfile::tempdir().unwrap();
    let daemon = LocalDaemon::for_desktop(profile.path().to_owned(), None, None);
    let initial = daemon.info().await;
    assert_eq!(initial.mode, Some(LocalLifecycleMode::Background));
    assert!(initial.problem.is_none());
    fs::write(profile.path().join(LIFECYCLE_MODE_FILE), b"invalid").unwrap();
    let broken = daemon.info().await;
    assert!(broken.mode.is_none());
    assert_eq!(
        serde_json::to_value(broken.problem.unwrap()).unwrap()["code"],
        "shell_local_autostart_failed"
    );
}

async fn assert_managed_shutdown(
    daemon: &LocalDaemon,
    listener: &AsyncTcpListener,
    session: &Path,
    id: Uuid,
    boot: Uuid,
    token: &str,
) {
    tokio::time::timeout(REQUEST_TIMEOUT * 2, async {
        let (result, ()) = tokio::join!(
            async {
                let outcome = daemon
                    .stop_managed_daemon_with(ManagedStopScope::AppExit, |pid| {
                        assert_eq!(pid.get(), MANAGED_PID);
                        Ok(|| Ok(!session.exists()))
                    })
                    .await?;
                assert_eq!(outcome, ManagedStopOutcome::Stopped);
                assert!(!session.exists());
                Ok::<_, ShellError>(())
            },
            async {
                report_health(listener, SERVICE, id).await;
                report_managed_session(listener, token, Some((id, boot))).await;
                let mut stream = accept_authenticated_request(
                    listener,
                    "POST /internal/shutdown HTTP/1.1",
                    token,
                )
                .await;
                stream
                    .write_all(
                        b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await
                    .unwrap();
                tokio::time::sleep(Duration::from_millis(75)).await;
                fs::remove_file(session).unwrap();
            }
        );
        result.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn an_http_pairing_link_outside_the_local_endpoint_ignores_local_configuration() {
    let home = tempfile::tempdir().unwrap();
    configure(home.path(), 0);
    let daemon = launcher(home.path(), home.path());
    for endpoint in ["[::1]:0", "127.0.0.1:0"] {
        let listener = AsyncTcpListener::bind(endpoint).await.unwrap();
        let link = crate::pairing_request(&format!(
            "metheus://pair?service=http://{}&code=fixture-code",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let (paired, ()) = tokio::time::timeout(REQUEST_TIMEOUT, async {
            tokio::join!(
                daemon.exchange_pairing_link(link, None),
                report_health(&listener, "other-service", Uuid::new_v4())
            )
        })
        .await
        .expect("probe the remote listener");
        let Err(error) = paired else {
            panic!("paired to another service")
        };
        assert_eq!(
            serde_json::to_value(error).unwrap()["code"],
            "shell_daemon_response_invalid"
        );
    }
}

#[tokio::test]
async fn remote_pairing_rejects_an_incompatible_daemon_before_exchanging_the_code() {
    tokio::time::timeout(REQUEST_TIMEOUT * 2, async {
        let listener = AsyncTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let base_url = local_origin(listener.local_addr().unwrap());
        let client = local_client().unwrap();
        let (paired, ()) = tokio::join!(
            exchange_remote_code(&client, base_url.clone(), "fixture-code"),
            async {
                let mut stream = accept_health_request(&listener).await;
                let body = serde_json::json!({"service": SERVICE, "instanceId": Uuid::new_v4(), "protocolVersion": 7});
                write_health(&mut stream, &body.to_string()).await;
            },
        );
        let Err(error) = paired else {
            panic!("remote pairing accepted a daemon with a different protocol version");
        };
        assert_eq!(
            serde_json::to_value(error).unwrap(),
            serde_json::json!({
                "code": "protocol_version_mismatch", "baseUrl": base_url, "protocolVersion": 7,
            }),
        );
        assert!(matches!(
            listener.into_std().unwrap().accept(),
            Err(error) if error.kind() == ErrorKind::WouldBlock
        ));
    })
    .await
    .expect("the loopback fixture should finish without a timeout");
}

#[tokio::test]
async fn remote_health_reports_the_daemon_home_identity_and_protocol() {
    let listener = AsyncTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let base_url = local_origin(listener.local_addr().unwrap());
    let client = local_client().unwrap();
    let instance_id = Uuid::new_v4();
    for protocol_version in [PROTOCOL_VERSION - 1, PROTOCOL_VERSION, PROTOCOL_VERSION + 1] {
        let (health, ()) = tokio::join!(
            probe_remote_health(&client, &base_url, REQUEST_TIMEOUT),
            async {
                let mut stream = accept_health_request(&listener).await;
                let body = serde_json::json!({
                    "service": SERVICE, "instanceId": instance_id, "protocolVersion": protocol_version,
                });
                write_health(&mut stream, &body.to_string()).await;
            },
        );
        let health = health.expect("read verified daemon health");
        assert_eq!(health.instance_id, instance_id);
        assert_eq!(health.protocol_version, protocol_version);
    }
}

#[tokio::test]
async fn pairing_distinguishes_a_rejected_code_from_an_invalid_daemon_response() {
    tokio::time::timeout(REQUEST_TIMEOUT * 2, async {
        let listener = AsyncTcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let origin = local_origin(listener.local_addr().unwrap());
        let rejection = serde_json::json!({
            "code": "pairing_code_rejected",
            "message": "the pairing code is invalid or expired",
            "field": "code",
        });
        let client = local_client().unwrap();
        for (status, body, expected) in [
            ("401 Unauthorized", rejection.to_string(), rejection),
            (
                "502 Bad Gateway",
                "<html>Proxy error</html>".to_owned(),
                serde_json::json!({
                    "code": "shell_daemon_response_invalid",
                    "message": "Invalid remote Agent Daemon pairing response",
                }),
            ),
        ] {
            let (paired, ()) = tokio::join!(
                exchange_remote_code(&client, origin.clone(), "fixture-code"),
                async {
                    report_health(&listener, SERVICE, Uuid::new_v4()).await;
                    let (stream, _) = listener.accept().await.unwrap();
                    let mut reader = BufReader::new(stream);
                    let mut line = String::new();
                    reader.read_line(&mut line).await.unwrap();
                    assert!(line.starts_with("POST /api/pairing/exchange "));
                    let response = format!(
                        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len(),
                    );
                    reader.get_mut().write_all(response.as_bytes()).await.unwrap();
                },
            );
            let Err(error) = paired else {
                panic!("remote pairing unexpectedly succeeded");
            };
            assert_eq!(serde_json::to_value(error).unwrap(), expected);
        }
    })
    .await
    .expect("the loopback fixture should finish without a timeout");
}

#[tokio::test]
async fn remote_pairing_identifies_the_address_of_another_service() {
    let listener = AsyncTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let base_url = local_origin(listener.local_addr().unwrap());
    let client = local_client().unwrap();
    let (paired, ()) = tokio::join!(
        exchange_remote_code(&client, base_url, "fixture-code"),
        report_health(&listener, "other-service", Uuid::new_v4()),
    );
    let Err(error) = paired else {
        panic!("remote pairing accepted the address of another service");
    };
    let body = serde_json::to_value(error).unwrap();
    assert_eq!(body["code"], "shell_daemon_response_invalid");
    assert_eq!(body["field"], "baseUrl");
}

#[test]
fn readiness_retries_when_the_health_body_stalls() {
    const WAIT_FOR_STDIN: &str = "METHEUS_TEST_DAEMON_WAIT_FOR_STDIN";
    if std::env::var_os(WAIT_FOR_STDIN).is_some() {
        std::io::copy(&mut std::io::stdin(), &mut std::io::sink()).unwrap();
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let daemon = StopOnDrop(launcher(home.path(), home.path()));
    *daemon.0.child.lock().unwrap() = Some(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "agent_daemon::tests::readiness_retries_when_the_health_body_stalls",
            ])
            .env(WAIT_FOR_STDIN, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap()
            .into(),
    );
    let id = Uuid::new_v4();
    fs::write(home.path().join("instance-id"), id.to_string()).unwrap();
    tauri::async_runtime::block_on(async {
        let listener = AsyncTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        configure(home.path(), address.port());
        let server = tokio::spawn(async move {
            let mut stalled = accept_health_request(&listener).await;
            stalled
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{")
                .await
                .unwrap();
            report_health(&listener, SERVICE, id).await;
        });
        let health = daemon
            .0
            .wait_for_daemon(address, LaunchIntent::Pair)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(health.instance_id, id);
        assert_eq!(health.protocol_version, PROTOCOL_VERSION);
        server.await.unwrap();
    });
}

#[test]
fn readiness_attaches_when_a_standalone_daemon_wins_the_lock() {
    const CONTENDED_HOME: &str = "METHEUS_TEST_DAEMON_CONTENDED_HOME";
    if let Some(home) = std::env::var_os(CONTENDED_HOME) {
        let error = DaemonHome::at(home).unwrap().lock().unwrap_err();
        assert_eq!(error.code(), "daemon_already_running");
        std::process::exit(1);
    }
    let home = tempfile::tempdir().unwrap();
    let daemon = launcher(home.path(), home.path());
    let mut standalone = DaemonHome::at(home.path()).unwrap().lock().unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "agent_daemon::tests::readiness_attaches_when_a_standalone_daemon_wins_the_lock",
        ])
        .env(CONTENDED_HOME, home.path())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(1));
    *daemon.child.lock().unwrap() = Some(child.into());
    tauri::async_runtime::block_on(async {
        let socket = reserve_loopback_port();
        let address = socket.local_addr().unwrap();
        configure(home.path(), address.port());
        let wait = daemon.readiness(address, LaunchIntent::Pair);
        tokio::pin!(wait);
        assert!(
            tokio::time::timeout(Duration::from_millis(150), &mut wait)
                .await
                .is_err(),
            "the desktop stopped waiting before the lock holder could listen"
        );
        let id = standalone.initialize(|| Ok("A".repeat(43))).unwrap().id;
        let listener = socket.listen(1).unwrap();
        let (result, ()) = tokio::join!(wait, report_health(&listener, SERVICE, id));
        assert_eq!(result.unwrap().unwrap().protocol_version, PROTOCOL_VERSION);
        assert!(!daemon.replace_outdated_child(address).unwrap());
    });
}

#[test]
fn readiness_reports_a_database_rebuild_before_retrying_startup() {
    const FIXTURE: &str = "METHEUS_TEST_REBUILD_REQUIRED";
    if std::env::var_os(FIXTURE).is_some() {
        std::process::exit(i32::from(
            metheus_daemon_instance::DATABASE_REBUILD_REQUIRED,
        ));
    }
    let home = tempfile::tempdir().unwrap();
    let daemon = launcher(home.path(), home.path());
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "agent_daemon::tests::readiness_reports_a_database_rebuild_before_retrying_startup",
        ])
        .env(FIXTURE, "1")
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    child.wait().unwrap();
    *daemon.child.lock().unwrap() = Some(child.into());
    tauri::async_runtime::block_on(async {
        let socket = reserve_loopback_port();
        let address = socket.local_addr().unwrap();
        let error = daemon
            .wait_for_daemon(address, LaunchIntent::Pair)
            .await
            .unwrap_err();
        assert_eq!(
            serde_json::to_value(error).unwrap()["code"],
            "shell_database_rebuild_required"
        );
        let id = Uuid::new_v4();
        fs::write(home.path().join("instance-id"), id.to_string()).unwrap();
        for version in [PROTOCOL_VERSION, PROTOCOL_VERSION + 1, PROTOCOL_VERSION - 1] {
            let listener = AsyncTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .unwrap();
            let address = listener.local_addr().unwrap();
            configure(home.path(), address.port());
            let (result, ()) = tokio::join!(
                daemon.launch_readiness(address, LaunchIntent::Pair, move || {
                    assert!(version < PROTOCOL_VERSION);
                    Ok(true)
                }),
                async move {
                    let mut stream = accept_health_request(&listener).await;
                    drop(listener);
                    let health = serde_json::json!({"service": SERVICE, "instanceId": id, "protocolVersion": version});
                    write_health(&mut stream, &health.to_string()).await;
                }
            );
            if version < PROTOCOL_VERSION {
                let error = serde_json::to_value(result.unwrap_err()).unwrap();
                assert_eq!(error["code"], "shell_database_rebuild_required");
            } else {
                assert_eq!(result.unwrap().unwrap().protocol_version, version);
            }
        }
    });
}

#[test]
fn readiness_reports_the_child_exit_if_no_daemon_becomes_ready() {
    let home = tempfile::tempdir().unwrap();
    let daemon = launcher(home.path(), home.path());
    let mut child = Command::new(std::env::current_exe().unwrap())
        .arg("--invalid-test-option")
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let exit = child.wait().unwrap();
    assert!(!exit.success());
    *daemon.child.lock().unwrap() = Some(child.into());
    tauri::async_runtime::block_on(async {
        let socket = reserve_loopback_port();
        let address = socket.local_addr().unwrap();
        let error = tokio::time::timeout(
            READINESS_TIMEOUT + REQUEST_TIMEOUT,
            daemon.wait_for_daemon(address, LaunchIntent::Pair),
        )
        .await
        .expect("readiness deadline elapsed")
        .unwrap_err();
        let body = serde_json::to_value(error).unwrap();
        assert_eq!(body["code"], "shell_local_daemon_start_failed");
        assert_eq!(body["output"], exit.to_string());
    });
}

#[test]
fn a_listener_with_a_mismatched_health_identity_receives_no_settings_token() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = fixture.path().join("instance");
    let daemon = launcher(fixture.path(), &directory);
    fs::create_dir(&directory).unwrap();
    let id = Uuid::new_v4();
    fs::write(directory.join("instance-id"), id.to_string()).unwrap();
    fs::write(
        directory.join("settings-token"),
        "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8",
    )
    .unwrap();
    tauri::async_runtime::block_on(async {
        let listener = AsyncTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        configure(&directory, address.port());
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                report_health(&listener, SERVICE, Uuid::nil()).await;
            }
            report_health(&listener, "unrelated-service", id).await;
            listener
        });
        let readiness = daemon
            .wait_for_daemon(address, LaunchIntent::Pair)
            .await
            .unwrap_err();
        let client = daemon
            .verified_client(id, &local_origin(address))
            .await
            .unwrap_err();
        for error in [readiness, client] {
            assert_eq!(
                serde_json::to_value(error).unwrap()["code"],
                "shell_local_daemon_unverified"
            );
        }
        for _ in 0..2 {
            let Err(error) = daemon.pairing_code("Metheus", None).await else {
                panic!("Pairing should fail")
            };
            assert_eq!(
                serde_json::to_value(error).unwrap()["code"],
                "shell_local_daemon_unverified"
            );
        }
        let listener = tokio::time::timeout(REQUEST_TIMEOUT * 2, server)
            .await
            .expect("mock health server finished")
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_err(),
            "the launcher sent a request after rejecting health"
        );
    });
}

#[test]
fn an_offline_replacement_is_detected_with_autostart_disabled() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path().join(".metheus");
    fs::create_dir(&home).unwrap();
    fs::write(home.join("instance-id"), Uuid::new_v4().to_string()).unwrap();
    let reserved = reserve_loopback_port();
    let port = reserved.local_addr().unwrap().port();
    configure(&home, port);
    let daemon = LocalDaemon::new(
        fixture.path().into(),
        None,
        DaemonHome::at(home),
        Some((Uuid::nil(), format!("http://127.0.0.1:{port}"))),
    );
    daemon
        .set_lifecycle_mode(LocalLifecycleMode::Manual, &TestRegistrar::default())
        .unwrap();

    let error = daemon
        .start_if_needed(LaunchIntent::Reconnect, LaunchMode::Normal)
        .unwrap_err();
    assert_eq!(
        serde_json::to_value(error).unwrap()["code"],
        "shell_local_daemon_changed"
    );
}

#[test]
fn a_reinitialized_local_instance_prompts_the_desktop_to_pair_again() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = fixture.path().join("instance");
    fs::create_dir(&directory).unwrap();
    let saved = Uuid::new_v4();
    fs::write(directory.join("instance-id"), saved.to_string()).unwrap();
    fs::rename(&directory, fixture.path().join("old")).unwrap();
    fs::create_dir(&directory).unwrap();
    let replacement = Uuid::new_v4();
    fs::write(directory.join("instance-id"), replacement.to_string()).unwrap();
    tauri::async_runtime::block_on(async {
        let listener = AsyncTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        configure(&directory, address.port());
        let daemon = LocalDaemon::new(
            fixture.path().into(),
            None,
            DaemonHome::at(directory),
            Some((saved, local_origin(address))),
        );
        let server = tokio::spawn(async move {
            report_health(&listener, SERVICE, replacement).await;
            report_health(&listener, SERVICE, replacement).await;
        });
        let Err(error) = daemon.readiness(address, LaunchIntent::Reconnect).await else {
            panic!("the replacement instance was accepted as the saved instance")
        };
        assert_eq!(
            serde_json::to_value(error).unwrap()["code"],
            "shell_local_daemon_changed"
        );
        assert!(
            !daemon
                .readiness(address, LaunchIntent::Pair)
                .await
                .unwrap()
                .unwrap()
                .attached
        );
        tokio::time::timeout(REQUEST_TIMEOUT * 2, server)
            .await
            .expect("replacement health server finished")
            .unwrap();
    });
}

#[cfg(unix)]
#[test]
fn daemon_stderr_reaches_the_original_sink_after_the_launcher_exits() {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;

    const PROFILE: &str = "METHEUS_TEST_DAEMON_STDERR_PROFILE";
    if let Some(profile) = std::env::var_os(PROFILE) {
        let profile = PathBuf::from(profile);
        launcher(&profile, &profile.join(".metheus"))
            .start_if_needed(LaunchIntent::Pair, LaunchMode::Normal)
            .unwrap();
        return;
    }
    let profile = tempfile::tempdir().unwrap();
    let directory = profile.path().join(".metheus");
    fs::create_dir(&directory).unwrap();
    let reserved = reserve_loopback_port();
    configure(&directory, reserved.local_addr().unwrap().port());
    let fixture = profile.path().join("stderr-fixture");
    fs::write(
        &fixture,
        r#"#!/bin/sh
while [ ! -f "$METHEUS_TEST_DAEMON_STDERR_PROFILE/launcher-exited" ]; do
    [ -d "$METHEUS_TEST_DAEMON_STDERR_PROFILE" ] || exit 1
    sleep 0.02
done
printf 'daemon fallback after launcher exit\n' >&2
"#,
    )
    .unwrap();
    fs::set_permissions(&fixture, fs::Permissions::from_mode(0o700)).unwrap();
    let mut parent = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "agent_daemon::tests::daemon_stderr_reaches_the_original_sink_after_the_launcher_exits",
        ])
        .env(PROFILE, profile.path())
        .env("METHEUS_AGENT_DAEMON_BIN", fixture)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    assert!(parent.wait().unwrap().success());
    fs::write(profile.path().join("launcher-exited"), []).unwrap();
    let mut stderr = String::new();
    parent
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert_eq!(stderr, "daemon fallback after launcher exit\n");
}

#[cfg(unix)]
#[test]
fn native_launcher_recovers_from_stale_local_daemons() {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    const OUTDATED_VERSION: u32 = PROTOCOL_VERSION - 1;
    const PROFILE: &str = "METHEUS_TEST_STALE_DAEMON_PROFILE";
    const RUNNER: &str = "METHEUS_TEST_STALE_DAEMON_RUNNER";
    const FIXTURE: &str = "METHEUS_TEST_STALE_DAEMON_FIXTURE";
    const TEST: &str = "agent_daemon::tests::native_launcher_recovers_from_stale_local_daemons";

    let Some(profile) = std::env::var_os(PROFILE).map(PathBuf::from) else {
        let profile = tempfile::tempdir().unwrap();
        let runner = std::env::current_exe().unwrap();
        let app = profile.path().join("native-launcher");
        if fs::hard_link(&runner, &app).is_err() {
            fs::copy(&runner, &app).unwrap();
        }
        for (binary, fixture) in [("outdated-daemon", "outdated"), (DAEMON_BINARY, "bundled")] {
            let executable = profile.path().join(binary);
            fs::write(
                &executable,
                format!("#!/bin/sh\n{FIXTURE}={fixture} exec \"${RUNNER}\" --exact {TEST} 3>&1 1>/dev/null\n"),
            )
            .unwrap();
            fs::set_permissions(executable, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let status = Command::new(app)
            .args(["--exact", TEST])
            .env(PROFILE, profile.path())
            .env(RUNNER, runner)
            .env(
                "METHEUS_AGENT_DAEMON_BIN",
                profile.path().join("outdated-daemon"),
            )
            .status()
            .unwrap();
        assert!(
            status.success(),
            "isolated native launcher test failed: {status}"
        );
        return;
    };

    let home = profile.join(".metheus");
    if let Some(fixture) = std::env::var_os(FIXTURE) {
        tauri::async_runtime::block_on(async {
            let home = DaemonHome::at(home).unwrap();
            let address = configured_address(&home).unwrap();
            let id = home.instance_id().unwrap();
            let _lock = home
                .lock()
                .expect("only one daemon may hold the Daemon Home lock");
            let listener = AsyncTcpListener::bind(address).await.unwrap();
            let session_path =
                PathBuf::from(std::env::var_os("METHEUS_MANAGED_SESSION_PATH").unwrap());
            assert!(session_path.starts_with(&profile));
            let token = std::env::var("METHEUS_MANAGED_SHUTDOWN_TOKEN").unwrap();
            assert_eq!(URL_SAFE_NO_PAD.decode(token).unwrap().len(), 32);
            fs::write(
                session_path.with_extension(fixture.to_string_lossy().as_ref()),
                std::env::var("METHEUS_MANAGED_SHUTDOWN_TOKEN").unwrap(),
            )
            .unwrap();
            // Keep the launcher readiness stream free of libtest's output.
            let mut readiness = File::options().write(true).open("/dev/fd/3").unwrap();
            writeln!(
                readiness,
                "LISTENING http://{}",
                listener.local_addr().unwrap()
            )
            .unwrap();
            let version = if fixture == "bundled" {
                PROTOCOL_VERSION
            } else {
                OUTDATED_VERSION
            };
            let body = serde_json::json!({
                "service": SERVICE,
                "instanceId": id,
                "protocolVersion": version,
            })
            .to_string();
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let mut request = BufReader::new(stream);
                let mut line = String::new();
                if request.read_line(&mut line).await.unwrap() == 0 {
                    continue; // The launcher also probes whether the port is open.
                }
                assert_eq!(line.trim_end(), "GET /health HTTP/1.1");
                while line != "\r\n" {
                    line.clear();
                    assert_ne!(request.read_line(&mut line).await.unwrap(), 0);
                }
                write_health(&mut request.into_inner(), &body).await;
            }
        });
        return;
    }

    fs::create_dir(&home).unwrap();
    let id = Uuid::new_v4();
    fs::write(home.join("instance-id"), id.to_string()).unwrap();
    let reserved = reserve_loopback_port();
    let address = reserved.local_addr().unwrap();
    configure(&home, address.port());
    let paired_launcher = |name: &str| {
        StopOnDrop(LocalDaemon::new(
            profile.join(name),
            None,
            DaemonHome::at(&home),
            Some((id, local_origin(address))),
        ))
    };
    let intent = LaunchIntent::Reconnect;
    let check = async |daemon: &LocalDaemon, mode, expected_version| {
        assert_eq!(daemon.start_if_needed(intent, mode).unwrap(), Some(address));
        let ready = daemon.readiness(address, intent).await.unwrap().unwrap();
        assert!(ready.attached);
        assert_eq!(ready.protocol_version, expected_version);
    };
    tauri::async_runtime::block_on(async {
        drop(reserved);
        let owner = paired_launcher("owner");
        check(&owner.0, LaunchMode::Normal, OUTDATED_VERSION).await;
        let at_login = paired_launcher("login");
        let registrar = TestRegistrar::default();
        at_login
            .0
            .set_lifecycle_mode(LocalLifecycleMode::Background, &registrar)
            .unwrap();
        let error = at_login.0.start_at_login().await.unwrap_err();
        assert_eq!(
            serde_json::to_value(error).unwrap()["code"],
            "protocol_version_mismatch"
        );
        assert!(owner.0.replace_outdated_child(address).unwrap());
        let ready = owner.0.readiness(address, intent).await.unwrap().unwrap();
        assert!(ready.attached);
        assert_eq!(ready.protocol_version, PROTOCOL_VERSION);
        let owner_profile = profile.join("owner");
        let original = fs::read_to_string(owner_profile.join("managed-session.outdated")).unwrap();
        let replacement =
            fs::read_to_string(owner_profile.join("managed-session.bundled")).unwrap();
        assert_ne!(original, replacement);
        drop(owner);

        let standalone = paired_launcher("previous-app");
        check(&standalone.0, LaunchMode::Normal, OUTDATED_VERSION).await;

        let app = paired_launcher("current-app");
        app.0
            .set_lifecycle_mode(LocalLifecycleMode::Manual, &registrar)
            .unwrap();
        check(&app.0, LaunchMode::Normal, OUTDATED_VERSION).await;
        assert!(!app.0.replace_outdated_child(address).unwrap());
        check(&app.0, LaunchMode::Retry, OUTDATED_VERSION).await;
        drop(standalone);

        for mode in [LaunchMode::Normal, LaunchMode::Recover, LaunchMode::Retry] {
            assert!(app.0.start_if_needed(intent, mode).unwrap().is_none());
        }
        app.0
            .set_lifecycle_mode(LocalLifecycleMode::AppBound, &registrar)
            .unwrap();
        check(&app.0, LaunchMode::Retry, PROTOCOL_VERSION).await;
        drop(app);

        at_login.0.start_at_login().await.unwrap();
        assert!(at_login.0.child.lock().unwrap().is_some());
        assert!(profile.join("login/managed-session.bundled").is_file());
    });
}

#[test]
#[ignore = "set METHEUS_AGENT_DAEMON_BIN to a locally built daemon"]
fn native_launcher_starts_and_attaches_to_the_selected_instance() {
    const PROFILE: &str = "METHEUS_TEST_NATIVE_LAUNCHER_PROFILE";
    let Some(profile) = std::env::var_os(PROFILE).map(PathBuf::from) else {
        let profile = tempfile::tempdir().unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "agent_daemon::tests::native_launcher_starts_and_attaches_to_the_selected_instance",
            ])
            .env(PROFILE, profile.path())
            .env("HOME", profile.path())
            .env("USERPROFILE", profile.path())
            .status()
            .unwrap();
        assert!(
            status.success(),
            "isolated native launcher test failed: {status}"
        );
        return;
    };
    let directory = profile.join(".metheus");
    fs::create_dir(&directory).unwrap();
    let owner = StopOnDrop(LocalDaemon::new(
        profile.join("owner"),
        None,
        DaemonHome::default_home(),
        None,
    ));
    let reserved = reserve_loopback_port();
    let port = reserved.local_addr().unwrap().port();
    let workspace = profile.join("shared-workspace");
    fs::create_dir(&workspace).unwrap();
    fs::write(
        directory.join("config.toml"),
        format!(
            "listen_port = {port}\nworkspace = {}\nhost_tools_enabled = true\n",
            serde_json::to_string(&workspace).unwrap()
        ),
    )
    .unwrap();
    tauri::async_runtime::block_on(async {
        drop(reserved);
        let address = owner
            .0
            .start_if_needed(LaunchIntent::Pair, LaunchMode::Normal)
            .unwrap()
            .unwrap();
        let id = owner
            .0
            .wait_for_daemon(address, LaunchIntent::Pair)
            .await
            .unwrap()
            .unwrap()
            .instance_id;
        assert_eq!(address.port(), port);
        assert_eq!(
            fs::read_to_string(directory.join("instance-id")).unwrap(),
            id.to_string()
        );
        let settings_token = fs::read_to_string(directory.join("settings-token")).unwrap();
        assert!(directory.join("metheus.sqlite3").is_file());
        assert!(fs::read_to_string(directory.join("logs/agent-daemon.log"))
            .unwrap()
            .contains("Agent Daemon ready"));

        let attached = launcher(&profile.join("attached"), &directory);
        attached
            .set_lifecycle_mode(LocalLifecycleMode::Manual, &TestRegistrar::default())
            .unwrap();
        assert_eq!(
            attached
                .start_if_needed(LaunchIntent::Pair, LaunchMode::Normal)
                .unwrap(),
            Some(address)
        );
        assert_eq!(
            attached
                .wait_for_daemon(address, LaunchIntent::Pair)
                .await
                .unwrap()
                .unwrap()
                .instance_id,
            id
        );
        assert!(attached.child.lock().unwrap().is_none());
        let origin = format!("http://{address}");
        attached.verified_client(id, &origin).await.unwrap();
        assert!(attached
            .verified_client(Uuid::nil(), &origin)
            .await
            .is_err());

        let pairing = attached.pairing_code("Metheus", None).await.unwrap();
        assert_eq!(pairing.local_instance_id, Some(id));
        let paired = attached
            .exchange_pairing_code(
                &pairing.service_url,
                &pairing.code,
                pairing.local_instance_id,
            )
            .await
            .unwrap();
        assert_eq!(paired.local_instance_id, Some(id));
        assert!(paired.native_credential.is_none());
        let client = attached.verified_client(id, &origin).await.unwrap();
        let devices: serde_json::Value = request_json(
            client
                .get(format!("{origin}/api/devices/paired"))
                .bearer_auth(settings_token),
            ShellError::new(
                ShellDaemonResponseInvalid,
                "the daemon refused to list paired devices",
            ),
        )
        .await
        .unwrap();
        assert_eq!(
            devices["devices"][0]["name"],
            format!("Metheus ({})", std::env::consts::OS)
        );
        let permissions: serde_json::Value = request_json(
            client
                .get(format!("{origin}/settings/bot-permissions"))
                .bearer_auth(&paired.token)
                .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION.to_string()),
            ShellError::new(
                ShellDaemonResponseInvalid,
                "the daemon refused to read bot permissions",
            ),
        )
        .await
        .unwrap();
        assert_eq!(permissions["mode"], "automatic_review");
        let catalog: Vec<serde_json::Value> = request_json(
            client
                .get(format!("{origin}/settings/mcp"))
                .bearer_auth(&paired.token)
                .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION.to_string()),
            ShellError::new(
                ShellDaemonResponseInvalid,
                "the daemon refused to read the MCP catalog",
            ),
        )
        .await
        .unwrap();
        assert!(catalog
            .iter()
            .any(|app| app["official"]["setupProblem"]["code"] == "mcp_oauth_unconfigured"));

        let mut child = owner.0.child.lock().unwrap().take().unwrap().process;
        child.kill().unwrap();
        child.wait().unwrap();
        *owner.0.child.lock().unwrap() = Some(
            LocalDaemon::command(daemon_binary(LaunchMode::Normal).unwrap())
                .current_dir(&profile)
                .spawn()
                .unwrap()
                .into(),
        );
        assert_eq!(
            owner
                .0
                .wait_for_daemon(address, LaunchIntent::Pair)
                .await
                .unwrap()
                .unwrap()
                .instance_id,
            id
        );
        let code = owner
            .0
            .pairing_code("Standalone desktop", None)
            .await
            .unwrap()
            .code;
        let manually_paired = attached
            .exchange_pairing_code(&origin, &code, None)
            .await
            .unwrap();
        assert_eq!(manually_paired.local_instance_id, Some(id));
        assert!(attached.child.lock().unwrap().is_none());

        let client = attached.verified_client(id, &origin).await.unwrap();
        tokio::time::timeout(REQUEST_TIMEOUT, async {
            let mut response = client
                .get(format!("{origin}/api/desktop-tools"))
                .bearer_auth(&manually_paired.token)
                .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION.to_string())
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), reqwest::StatusCode::OK);
            let mut event = Vec::new();
            while !event.contains(&b'\n') {
                let chunk = response.chunk().await.unwrap().unwrap();
                event.extend_from_slice(&chunk);
            }
            assert!(event.starts_with(b"event: ready\n"));
        })
        .await
        .unwrap();
    });
}
