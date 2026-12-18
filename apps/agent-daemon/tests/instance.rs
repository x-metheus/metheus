use std::fs;
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use metheus_daemon_core::store::schema::CURRENT_SCHEMA_VERSION;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout, timeout_at};

#[path = "support/https.rs"]
mod https;
#[path = "instance/pair_device.rs"]
mod pair_device;

const DEADLINE: Duration = Duration::from_secs(10);
const METHEUS_APP_ID: i32 = 0x4D54_4833;
const MANAGED_TOKEN_ENV: &str = "METHEUS_MANAGED_SHUTDOWN_TOKEN";
const MANAGED_PATH_ENV: &str = "METHEUS_MANAGED_SESSION_PATH";

struct ChildGuard(Child);

impl ChildGuard {
    fn kill(&mut self) -> io::Result<()> {
        let _ = self.0.kill();
        self.0.wait().map(drop)
    }

    #[cfg(unix)]
    fn signal(&self, signal: i32) {
        let pid = i32::try_from(self.0.id()).unwrap();
        // SAFETY: The unreaped child still owns this PID.
        let result = unsafe { libc::kill(pid, signal) };
        assert_eq!(result, 0, "sending signal: {}", io::Error::last_os_error());
    }

    #[cfg(unix)]
    async fn terminate(&mut self) {
        self.signal(libc::SIGTERM);
        let status = wait_for_exit(self, Instant::now() + DEADLINE).await;
        assert!(status.success(), "daemon exited with {status}");
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn daemon(profile: &Path) -> Command {
    configure_daemon_command(
        Command::new(env!("CARGO_BIN_EXE_metheus-agent-daemon")),
        profile,
    )
}

fn configure_daemon_command(mut command: Command, profile: &Path) -> Command {
    command
        .current_dir(profile)
        .env("HOME", profile)
        .env("USERPROFILE", profile)
        .env("RUST_LOG", "metheus_agent_daemon=info")
        .env_remove("OPENAI_API_KEY")
        .env_remove("OPENAI_BASE_URL")
        .env_remove("ANTHROPIC_BASE_URL")
        .env_remove("METHEUS_HOST_TOOLS")
        .env_remove("METHEUS_AGENT_RECALL_DOWNLOAD")
        .env_remove("METHEUS_AGENT_RECALL_BUNDLE_DIR")
        .env_remove("METHEUS_AGENT_RECALL_MODEL_DIR")
        .env_remove(MANAGED_TOKEN_ENV)
        .env_remove(MANAGED_PATH_ENV)
        .stdin(Stdio::null());
    command
}

fn managed_daemon(profile: &Path, path: &Path, token: &str) -> Command {
    let mut command = daemon(profile);
    command
        .env(MANAGED_PATH_ENV, path)
        .env(MANAGED_TOKEN_ENV, token);
    command
}

fn configured_home(profile: &Path) -> PathBuf {
    let home = profile.join(".metheus");
    fs::create_dir(&home).unwrap();
    fs::write(home.join("config.toml"), "listen_port = 0\n").unwrap();
    home
}

async fn listening(command: Command) -> (ChildGuard, String) {
    let (child, endpoint, _) = listening_with_output(command).await;
    (child, endpoint)
}

async fn listening_with_output(
    mut command: Command,
) -> (ChildGuard, String, BufReader<std::process::ChildStdout>) {
    let mut child = ChildGuard(command.stdout(Stdio::piped()).spawn().unwrap());
    let (endpoint, stdout) = read_listener(BufReader::new(child.0.stdout.take().unwrap())).await;
    (child, endpoint, stdout)
}

async fn read_listener(
    mut stdout: BufReader<std::process::ChildStdout>,
) -> (String, BufReader<std::process::ChildStdout>) {
    let (line, stdout) = timeout(
        DEADLINE,
        tokio::task::spawn_blocking(move || {
            let mut line = String::new();
            stdout.read_line(&mut line)?;
            Ok::<_, io::Error>((line, stdout))
        }),
    )
    .await
    .expect("daemon startup deadline")
    .unwrap()
    .unwrap();
    let endpoint = line
        .trim_end()
        .strip_prefix("LISTENING ")
        .expect("daemon listener endpoint");
    assert!(endpoint.starts_with("http://127.0.0.1:"));
    (endpoint.to_owned(), stdout)
}

#[tokio::test]
async fn version_exits_without_creating_or_locking_a_daemon_home() {
    let profile = tempfile::tempdir().unwrap();
    let version = option_env!("METHEUS_DAEMON_BUILD_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"));
    let command = || {
        let mut command = tokio::process::Command::from(daemon(profile.path()));
        command.arg("--version").kill_on_drop(true);
        command
    };
    let pristine = timeout(DEADLINE, command().output())
        .await
        .unwrap()
        .unwrap();
    assert!(pristine.status.success(), "{:?}", pristine.stderr);
    assert_eq!(pristine.stdout, format!("{version}\n").as_bytes());
    assert!(!profile.path().join(".metheus").exists());

    let home = configured_home(profile.path());
    let _lock = metheus_daemon_instance::DaemonHome::at(&home)
        .unwrap()
        .lock()
        .unwrap();
    let locked = timeout(DEADLINE, command().output())
        .await
        .unwrap()
        .unwrap();
    assert!(locked.status.success(), "{:?}", locked.stderr);
    assert_eq!(locked.stdout, pristine.stdout);
}

#[tokio::test]
async fn notices_print_without_opening_a_daemon_home() {
    let profile = tempfile::tempdir().unwrap();
    let mut command = tokio::process::Command::from(daemon(profile.path()));
    command.arg("--notices").kill_on_drop(true);
    let output = timeout(DEADLINE, command.output()).await.unwrap().unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    assert!(!profile.path().join(".metheus").exists());
    if let Some(path) = option_env!("METHEUS_DAEMON_NOTICES") {
        assert_eq!(output.stdout, fs::read(path).unwrap());
    } else {
        assert!(
            String::from_utf8(output.stdout)
                .unwrap()
                .contains("development build")
        );
    }
}

// Build an archive containing a daemon compiled with METHEUS_DAEMON_BUILD_VERSION=2.0.0.
// Sign metheus-agent-daemon_2.0.0_<target>.tar.gz using `tauri signer sign --app-version 2.0.0`.
// Set METHEUS_TEST_DAEMON_UPDATE_ARCHIVE to its path and build the test with the matching
// TAURI_UPDATER_PUBKEY and TAURI_UPDATER_ENDPOINT=http://127.0.0.1:<port>/app-latest/latest.json.
// Run this test with `cargo test --locked -p metheus-agent-daemon --test instance standalone_update_execs -- --ignored`.
#[cfg(unix)]
#[tokio::test]
#[ignore = "requires a locally signed target binary and compile-time updater configuration"]
async fn standalone_update_execs_in_place_and_reopens_its_daemon_home_and_listener() {
    use metheus_daemon_instance::DaemonHome;
    use tokio::io::{AsyncBufReadExt, BufReader as AsyncBufReader};
    use tokio::net::TcpListener;

    let target = "2.0.0";
    let archive_path =
        PathBuf::from(std::env::var_os("METHEUS_TEST_DAEMON_UPDATE_ARCHIVE").unwrap());
    let filename = archive_path.file_name().unwrap().to_str().unwrap();
    let archive = fs::read(&archive_path).unwrap();
    let signature = fs::read(archive_path.with_file_name(format!("{filename}.sig"))).unwrap();
    let Some(feed) = option_env!("TAURI_UPDATER_ENDPOINT") else {
        panic!("compile the test with TAURI_UPDATER_ENDPOINT set to the local release feed");
    };
    let feed = reqwest::Url::parse(feed).unwrap();
    assert_eq!(feed.scheme(), "http");
    assert_eq!(feed.host_str(), Some("127.0.0.1"));
    let listener = TcpListener::bind(("127.0.0.1", feed.port().unwrap()))
        .await
        .unwrap();
    let release = json!({"version": target}).to_string();
    let archive_route = format!("/app-v{target}/{filename}");
    let announce = async {
        for (path, body) in [
            (feed.path(), release.as_bytes()),
            (&archive_route, archive.as_slice()),
            (&format!("{archive_route}.sig"), signature.as_slice()),
        ] {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = AsyncBufReader::new(socket);
            let mut line = String::new();
            socket.read_line(&mut line).await.unwrap();
            assert_eq!(line, format!("GET {path} HTTP/1.1\r\n"));
            loop {
                line.clear();
                assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
            }
            let mut socket = socket.into_inner();
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            socket.write_all(body).await.unwrap();
        }
    };

    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
    // Reserve a specific port so the restarted daemon must bind the same listener address.
    drop(occupied_daemon_port(&home));
    let executable = profile.path().join("standalone-daemon");
    fs::copy(env!("CARGO_BIN_EXE_metheus-agent-daemon"), &executable).unwrap();
    let mut command = configure_daemon_command(Command::new(&executable), profile.path());
    command.env("NO_PROXY", "127.0.0.1");
    let (mut child, endpoint, stdout) = listening_with_output(command).await;
    let pid = child.0.id();
    let locked = || assert!(DaemonHome::at(&home).unwrap().lock().is_err());
    locked();
    let client = Client::builder()
        .no_proxy()
        .timeout(DEADLINE)
        .build()
        .unwrap();
    let operator = fs::read_to_string(home.join("settings-token")).unwrap();
    let code: Value = client
        .post(format!("{endpoint}/api/pairing/codes"))
        .bearer_auth(operator)
        .json(&json!({"name": "Update test desktop"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let device: Value = client
        .post(format!("{endpoint}/api/pairing/exchange"))
        .json(&json!({"code": code["code"]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let bearer = device["token"].as_str().unwrap();
    let status = || {
        client
            .get(format!("{endpoint}/update"))
            .timeout(Duration::from_secs(1))
            .bearer_auth(bearer)
            .send()
    };
    let wait_for_status = |expected: Value| {
        let status = &status;
        async move {
            timeout(DEADLINE, async {
                loop {
                    if let Ok(response) = status().await
                        && response.status().is_success()
                        && response.json::<Value>().await.unwrap() == expected
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            })
            .await
            .unwrap();
        }
    };
    let running = option_env!("METHEUS_DAEMON_BUILD_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"));
    assert_eq!(
        status()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap(),
        json!({"version": running, "state": {"kind": "idle"}})
    );
    // The production checker waits 15 seconds before its first feed request.
    timeout(Duration::from_secs(30), announce).await.unwrap();
    wait_for_status(json!({"version": running, "state": {"kind": "ready", "version": target}}))
        .await;
    let accepted = client
        .post(format!("{endpoint}/update/install"))
        .bearer_auth(bearer)
        .json(&json!({"version": target}))
        .send()
        .await
        .unwrap();
    assert_eq!(accepted.status(), StatusCode::ACCEPTED);
    assert_eq!(
        accepted.json::<Value>().await.unwrap(),
        json!({"version": target})
    );
    let (rebound, _stdout) = read_listener(stdout).await;
    assert_eq!(rebound, endpoint);
    wait_for_status(json!({"version": target, "state": {"kind": "idle"}})).await;
    // The new image can serve only after it acquires the same exclusive lock and binds the port.
    assert_eq!(child.0.id(), pid);
    assert!(child.0.try_wait().unwrap().is_none());
    locked();
    assert!(profile.path().join("standalone-daemon.old").is_file());
    child.terminate().await;
    assert!(DaemonHome::at(&home).unwrap().lock().is_ok());
}

async fn startup_failure(command: Command) -> std::process::Output {
    let mut command = tokio::process::Command::from(command);
    let output = timeout(DEADLINE, command.kill_on_drop(true).output())
        .await
        .expect("daemon should exit before listening")
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    output
}

async fn failed(command: Command, diagnostic: &str) {
    let output = startup_failure(command).await;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(diagnostic), "{stderr}");
}

fn occupied_daemon_port(home: &Path) -> std::net::TcpListener {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    fs::write(home.join("config.toml"), format!("listen_port = {port}\n")).unwrap();
    listener
}

fn database_with_marker(path: &Path, application_id: i32, version: i32) -> rusqlite::Connection {
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch("CREATE TABLE saved (value TEXT); INSERT INTO saved VALUES ('preserved');")
        .unwrap();
    db.pragma_update(None, "application_id", application_id)
        .unwrap();
    db.pragma_update(None, "user_version", version).unwrap();
    db
}

fn database_marker(db: &rusqlite::Connection) -> (i32, i32) {
    (
        db.pragma_query_value(None, "application_id", |row| row.get(0))
            .unwrap(),
        db.pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap(),
    )
}

fn schema_definitions(db: &rusqlite::Connection) -> Vec<(String, Option<String>)> {
    db.prepare("SELECT name, sql FROM sqlite_schema ORDER BY name")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[derive(Debug, PartialEq)]
struct DatabaseContents {
    marker: (i32, i32),
    schema: Vec<(String, Option<String>)>,
    rows: Vec<String>,
}

fn database_contents(path: &Path) -> DatabaseContents {
    let db = rusqlite::Connection::open(path).unwrap();
    DatabaseContents {
        marker: database_marker(&db),
        schema: schema_definitions(&db),
        rows: db
            .prepare("SELECT value FROM saved ORDER BY rowid")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap(),
    }
}

fn commit_newer_version(db: &mut rusqlite::Connection) {
    let tx = db.transaction().unwrap();
    tx.execute_batch("CREATE TABLE saved (value TEXT); INSERT INTO saved VALUES ('WAL row');")
        .unwrap();
    tx.pragma_update(None, "user_version", CURRENT_SCHEMA_VERSION + 1)
        .unwrap();
    tx.commit().unwrap();
}

fn assert_downgrade_diagnostic(logs: &str) {
    let refusal = logs
        .lines()
        .find(|line| line.contains("database_schema_too_new"))
        .unwrap_or_else(|| panic!("missing downgrade refusal: {logs}"));
    assert!(
        refusal.contains(&format!("found_version={}", CURRENT_SCHEMA_VERSION + 1)),
        "{refusal}"
    );
    assert!(
        refusal.contains(&format!("supported_version={CURRENT_SCHEMA_VERSION}")),
        "{refusal}"
    );
}

#[tokio::test]
async fn newer_database_is_refused_before_binding_an_occupied_port() {
    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
    let database = home.join("metheus.sqlite3");
    let (mut initial, _) = listening(daemon(profile.path())).await;
    initial.kill().unwrap();
    let mut db = rusqlite::Connection::open(&database).unwrap();
    db.pragma_update(None, "journal_mode", "WAL").unwrap();
    commit_newer_version(&mut db);
    drop(db);
    assert!(!home.join("metheus.sqlite3-wal").exists());
    let before = database_contents(&database);
    let _listener = occupied_daemon_port(&home);

    let output = startup_failure(daemon(profile.path())).await;
    assert_downgrade_diagnostic(&String::from_utf8_lossy(&output.stderr));
    assert_eq!(database_contents(&database), before);
    assert!(!home.join("backups").exists());

    let mut command = daemon(profile.path());
    command.arg("--file-logs");
    let output = startup_failure(command).await;
    assert!(output.stderr.is_empty());
    let logs = fs::read_to_string(home.join("logs/agent-daemon.log")).unwrap();
    assert_downgrade_diagnostic(&logs);
    assert_eq!(database_contents(&database), before);
    assert!(!home.join("backups").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn backup_permissions_are_tightened_after_schema_validation() {
    use std::os::unix::fs::PermissionsExt;

    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
    let database = home.join("metheus.sqlite3");
    let (mut initial, _) = listening(daemon(profile.path())).await;
    initial.kill().unwrap();

    let backups = home.join("backups");
    let snapshot = backups.join("manual.sqlite3");
    fs::create_dir(&backups).unwrap();
    fs::write(&snapshot, b"operator snapshot").unwrap();
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    fs::set_permissions(&backups, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&snapshot, fs::Permissions::from_mode(0o644)).unwrap();

    let mut db = rusqlite::Connection::open(&database).unwrap();
    commit_newer_version(&mut db);
    drop(db);
    let before = database_contents(&database);
    let output = startup_failure(daemon(profile.path())).await;
    assert_downgrade_diagnostic(&String::from_utf8_lossy(&output.stderr));
    assert_eq!(database_contents(&database), before);
    assert_eq!(mode(&backups), 0o755);
    assert_eq!(mode(&snapshot), 0o644);

    let db = rusqlite::Connection::open(&database).unwrap();
    db.pragma_update(None, "user_version", CURRENT_SCHEMA_VERSION)
        .unwrap();
    drop(db);
    let (mut restarted, _) = listening(daemon(profile.path())).await;
    assert_eq!(mode(&backups), 0o700);
    assert_eq!(mode(&snapshot), 0o600);
    assert_eq!(fs::read(&snapshot).unwrap(), b"operator snapshot");
    restarted.kill().unwrap();
}

#[tokio::test]
async fn newer_version_committed_in_a_crash_left_wal_is_refused() {
    for arg in [None, Some("--file-logs")] {
        assert_crash_left_wal_refused(arg).await;
    }
}

async fn assert_crash_left_wal_refused(arg: Option<&str>) {
    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
    let database = home.join("metheus.sqlite3");
    let (mut initial, _) = listening(daemon(profile.path())).await;
    initial.kill().unwrap();

    let db = rusqlite::Connection::open(&database).unwrap();
    db.pragma_update(None, "journal_mode", "WAL").unwrap();
    drop(db);
    let (mut running, _) = listening(daemon(profile.path())).await;
    let mut writer = rusqlite::Connection::open(&database).unwrap();
    writer.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    commit_newer_version(&mut writer);
    let before = database_contents(&database);
    assert_eq!(before.marker, (METHEUS_APP_ID, CURRENT_SCHEMA_VERSION + 1));
    drop(writer);
    // The daemon keeps the WAL open until it is killed. The upgrade was never checkpointed.
    running.kill().unwrap();
    let main_file = fs::read(&database).unwrap();
    assert_eq!(
        &main_file[60..64],
        &CURRENT_SCHEMA_VERSION.to_be_bytes(),
        "main file user_version"
    );
    assert!(
        fs::metadata(home.join("metheus.sqlite3-wal"))
            .unwrap()
            .len()
            > 32
    );

    let _listener = occupied_daemon_port(&home);
    let mut command = daemon(profile.path());
    command.args(arg);
    let output = startup_failure(command).await;
    if arg.is_some() {
        assert!(output.stderr.is_empty());
        let logs = fs::read_to_string(home.join("logs/agent-daemon.log")).unwrap();
        assert_downgrade_diagnostic(&logs);
    } else {
        assert_downgrade_diagnostic(&String::from_utf8_lossy(&output.stderr));
    }
    assert_eq!(database_contents(&database), before);
    assert!(!home.join("backups").exists());
}

#[tokio::test]
async fn upgrade_backup_survives_startup_failure_until_the_local_api_is_serving() {
    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
    let database = home.join("metheus.sqlite3");
    fs::File::create(&database).unwrap();
    drop(metheus_daemon_core::store::schema::open(&database).unwrap());
    // A prior upgrade committed but the daemon never reached readiness.
    let backups = home.join("backups");
    fs::create_dir(&backups).unwrap();
    let snapshot = backups.join("metheus.sqlite3.pre-upgrade.bak");
    let staging = backups.join(".metheus.sqlite3.pre-upgrade.tmp");
    fs::write(&staging, b"interrupted snapshot").unwrap();
    let manual = backups.join("manual.sqlite3");
    let old = backups
        .join("metheus.sqlite3.v1-20000101T000000.000000000Z-00000000000040008000000000000000.bak");
    let knowledge_snapshot = backups.join("knowledge.db.pre-upgrade.bak");
    let knowledge_staging = backups.join(".knowledge.db.pre-upgrade.tmp");
    fs::write(&knowledge_snapshot, b"original library").unwrap();
    fs::write(&knowledge_staging, b"interrupted library snapshot").unwrap();
    fs::write(&snapshot, b"original database").unwrap();
    fs::write(&manual, b"operator copy").unwrap();
    fs::write(&old, b"old automatic copy").unwrap();

    // Managed session publication fails after binding the local port.
    let token = metheus_daemon_instance::generate_token().unwrap();
    let missing = profile.path().join("missing/session");
    let output = startup_failure(managed_daemon(profile.path(), &missing, &token)).await;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("managed_session_write_failed"), "{stderr}");
    assert!(
        stderr.contains(&format!("backup_path={}", snapshot.display())),
        "{stderr}"
    );
    assert_eq!(fs::read(&snapshot).unwrap(), b"original database");
    assert!(
        stderr.contains(&format!("backup_path={}", knowledge_snapshot.display())),
        "{stderr}"
    );
    assert_eq!(fs::read(&knowledge_snapshot).unwrap(), b"original library");

    let (mut child, endpoint) = listening(daemon(profile.path())).await;
    let client = Client::builder()
        .no_proxy()
        .timeout(DEADLINE)
        .build()
        .unwrap();
    assert_eq!(
        instance_id(&client, &endpoint).await,
        fs::read_to_string(home.join("instance-id")).unwrap()
    );
    assert!(!snapshot.exists());
    assert!(!staging.exists());
    assert!(!knowledge_snapshot.exists());
    assert!(!knowledge_staging.exists());
    assert_eq!(fs::read(&manual).unwrap(), b"operator copy");
    assert_eq!(fs::read(&old).unwrap(), b"old automatic copy");
    child.kill().unwrap();
}

#[tokio::test]
async fn failed_backup_removal_warns_and_is_retried_on_the_next_managed_start() {
    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
    let snapshot = home.join("backups/metheus.sqlite3.pre-upgrade.bak");
    // A directory at the reserved name makes remove_file fail even as root.
    fs::create_dir_all(&snapshot).unwrap();
    let token = metheus_daemon_instance::generate_token().unwrap();
    let session = profile.path().join("session");
    let mut command = managed_daemon(profile.path(), &session, &token);
    command.arg("--file-logs");
    let (mut child, _) = listening(command).await;
    assert!(snapshot.is_dir());
    let logs = fs::read_to_string(home.join("logs/agent-daemon.log")).unwrap();
    assert!(
        logs.lines().any(|line| line.contains("WARN")
            && line.contains("database_backup_cleanup_failed")
            && line.contains(&snapshot.display().to_string())),
        "{logs}"
    );
    child.kill().unwrap();

    fs::remove_dir(&snapshot).unwrap();
    fs::write(&snapshot, b"snapshot").unwrap();
    let (mut restarted, _) = listening(managed_daemon(profile.path(), &session, &token)).await;
    assert!(!snapshot.exists());
    restarted.kill().unwrap();
}

#[tokio::test]
async fn occupied_port_leaves_running_conversation_work_for_the_next_start() {
    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
    let database = home.join("metheus.sqlite3");
    let occupied = occupied_daemon_port(&home);
    failed(daemon(profile.path()), "http_bind_failed").await;

    let db = rusqlite::Connection::open(&database).unwrap();
    // The first bind failure still initialized the schema on this fresh Daemon Home.
    assert_eq!(
        database_marker(&db),
        (METHEUS_APP_ID, CURRENT_SCHEMA_VERSION)
    );
    db.execute_batch(
        "INSERT INTO bots (id, name) VALUES (zeroblob(16), 'Bot');
         INSERT INTO messages (id, bot_id, role, text, created_at) VALUES (1, zeroblob(16), 0, 'Started work', 1704110400000);
         INSERT INTO conversation_timeline (bot_id, kind, message_id, settled)
         VALUES (zeroblob(16), 'message', 1, 0);
         INSERT INTO conversation_work (message_id, status) VALUES (1, 'running');",
    )
    .unwrap();
    let work = || {
        db.query_row(
            "SELECT status, (SELECT COUNT(*) FROM conversation_events)
             FROM conversation_work WHERE message_id = 1",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i32>(1)?)),
        )
        .unwrap()
    };
    let before = work();
    failed(daemon(profile.path()), "http_bind_failed").await;
    assert_eq!(work(), before);

    drop(occupied);
    fs::write(home.join("config.toml"), "listen_port = 0\n").unwrap();
    let (mut started, _) = listening(daemon(profile.path())).await;
    let (status, events) = work();
    assert_eq!(status, "interrupted");
    assert!(
        events > before.1,
        "recovery must publish a Conversation event"
    );
    started.kill().unwrap();
}

#[tokio::test]
async fn invalid_database_markers_and_versions_are_refused_before_binding() {
    for (application_id, version) in [
        (0, 1),
        (0, 0),
        (METHEUS_APP_ID, 0),
        (METHEUS_APP_ID, -1),
        (1234, 2),
        (0x4D54_4853, 1),
        (0x4D54_4853, 20),
        (0x4D54_4832, 1),
        (0x4D54_4832, 2),
        (0x4D54_4832, 3),
    ] {
        let profile = tempfile::tempdir().unwrap();
        let home = configured_home(profile.path());
        let _listener = occupied_daemon_port(&home);
        let database = home.join("metheus.sqlite3");
        drop(database_with_marker(&database, application_id, version));
        let before = database_contents(&database);
        assert_eq!(before.marker, (application_id, version));

        let output = startup_failure(daemon(profile.path())).await;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("database_schema_unversioned"),
            "application_id={application_id} user_version={version}: {stderr}"
        );
        assert_eq!(database_contents(&database), before);
        assert!(!home.join("backups").exists());
    }
}

#[tokio::test]
async fn incompatible_knowledge_database_prevents_binding_and_preserves_both_snapshots() {
    for (marker, version, code) in [
        (METHEUS_APP_ID, 1, "database_schema_unversioned"),
        (0x4D54_4B31, 0, "database_schema_unversioned"),
        (0x4D54_4B31, i32::MAX, "database_schema_too_new"),
    ] {
        let profile = tempfile::tempdir().unwrap();
        let home = configured_home(profile.path());
        let _occupied = occupied_daemon_port(&home);
        let path = home.join("knowledge.db");
        let db = database_with_marker(&path, marker, version);
        db.pragma_update(None, "journal_mode", "WAL").unwrap();
        db.set_db_config(
            rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
            true,
        )
        .unwrap();
        db.execute_batch("CREATE TABLE preserved(value)").unwrap();
        drop(db);
        let wal = home.join("knowledge.db-wal");
        let before = (fs::read(&path).unwrap(), fs::read(&wal).unwrap());
        let snapshots = [
            home.join("backups/metheus.sqlite3.pre-upgrade.bak"),
            home.join("backups/knowledge.db.pre-upgrade.bak"),
        ];
        fs::create_dir(home.join("backups")).unwrap();
        for snapshot in &snapshots {
            fs::write(snapshot, b"saved").unwrap();
        }
        failed(daemon(profile.path()), code).await;
        assert!(fs::read(&path).unwrap() == before.0);
        assert!(fs::read(&wal).unwrap() == before.1);
        for snapshot in &snapshots {
            assert_eq!(fs::read(snapshot).unwrap(), b"saved");
        }
    }
}

#[tokio::test]
async fn unreadable_sqlite_content_reports_database_open_failure_before_binding() {
    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
    let _listener = occupied_daemon_port(&home);
    let database = home.join("metheus.sqlite3");
    let bytes = b"invalid SQLite file";
    fs::write(&database, bytes).unwrap();

    let output = startup_failure(daemon(profile.path())).await;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr
            .lines()
            .any(|line| { line.contains("database_open_failed") && line.contains("NotADatabase") }),
        "{stderr}"
    );
    assert_eq!(fs::read(&database).unwrap(), bytes);
    assert!(!home.join("backups").exists());
}

#[tokio::test]
async fn ordinary_start_bootstraps_a_flat_daemon_home() {
    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
    let database = home.join("metheus.sqlite3");
    fs::File::create(&database).unwrap();
    for name in ["settings-token", "instance-id"] {
        fs::write(
            home.join(format!(".{name}.00000000-0000-4000-8000-000000000000.tmp")),
            b"interrupted write",
        )
        .unwrap();
    }
    let mut command = daemon(profile.path());
    let unused = profile.path().join("unused-data");
    command
        .env("XDG_DATA_HOME", &unused)
        .env("METHEUS_HOME", &unused);
    let (mut child, _) = listening(command).await;
    for file in [
        "settings-token",
        "instance-id",
        "metheus.sqlite3",
        "knowledge.db",
        "daemon.lock",
    ] {
        assert!(home.join(file).is_file(), "missing {file}");
    }
    let token = fs::read_to_string(home.join("settings-token")).unwrap();
    assert_eq!(URL_SAFE_NO_PAD.decode(&token).unwrap().len(), 32);
    let id = fs::read_to_string(home.join("instance-id")).unwrap();
    assert_eq!(uuid::Uuid::parse_str(&id).unwrap().get_version_num(), 4);
    assert!(home.join("workspace").is_dir());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mode = |name| fs::metadata(home.join(name)).unwrap().permissions().mode() & 0o777;
        for name in [".", "workspace"] {
            assert_eq!(mode(name), 0o700, "{name}");
        }
        for name in [
            "settings-token",
            "instance-id",
            "metheus.sqlite3",
            "knowledge.db",
        ] {
            assert_eq!(mode(name), 0o600, "{name}");
        }
    }
    let db = rusqlite::Connection::open(&database).unwrap();
    assert_eq!(
        database_marker(&db),
        (METHEUS_APP_ID, CURRENT_SCHEMA_VERSION)
    );
    let schema = schema_definitions(&db);
    for name in [
        "advance_message_order",
        "remove_unreferenced_attachment",
        "conversation_messages",
        "user_memory",
        "user_memory_forgotten",
        "provider_credentials",
        "provider_configurations",
        "mcp_directory",
        "card_requests",
        "bot_card_sources",
        "card_responses",
        "scheduled_tasks",
        "scheduled_precheck_runs",
    ] {
        assert!(
            schema.iter().any(|(object, _)| object == name),
            "missing {name}"
        );
    }
    let order: (i64, i64) = db
        .query_row("SELECT one, high_water FROM message_order", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap();
    assert_eq!(order, (1, 0));
    drop(db);
    assert!(home.join("cache/secrets").is_dir());
    for name in ["data", "secrets", "logs", "master.key", "backups"] {
        assert!(!home.join(name).exists(), "unexpected {name}");
    }
    assert!(!unused.exists());
    child.kill().unwrap();

    let truncated = &token[..token.len() - 1];
    let token_file = home.join("settings-token");
    fs::write(&token_file, truncated).unwrap();
    failed(daemon(profile.path()), "settings_token_invalid").await;
    assert_eq!(fs::read_to_string(token_file).unwrap(), truncated);
}

#[tokio::test]
async fn startup_cleans_stale_shell_attachments_with_host_tools_disabled() {
    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
    fs::write(
        home.join("config.toml"),
        "listen_port = 0\nhost_tools_enabled = false\n",
    )
    .unwrap();
    let cache = home.join("cache");
    fs::create_dir(&cache).unwrap();
    let attachments = cache.join("secrets");
    let (mut child, _) = listening(daemon(profile.path())).await;
    assert!(!attachments.exists());

    let stale_execution = attachments.join("execution-interrupted");
    fs::create_dir_all(&stale_execution).unwrap();
    let stale_field = stale_execution.join("field-0");
    fs::write(&stale_field, b"fixture secret").unwrap();
    failed(daemon(profile.path()), "daemon_already_running").await;
    assert_eq!(fs::read(&stale_field).unwrap(), b"fixture secret");

    child.kill().unwrap();
    let (mut restarted, _) = listening(daemon(profile.path())).await;
    assert!(!stale_execution.exists());
    restarted.kill().unwrap();
}

async fn instance_id(client: &Client, endpoint: &str) -> String {
    let health: Value = client
        .get(format!("{endpoint}/health"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    health["instanceId"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn managed_daemon_atomically_publishes_its_private_session() {
    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
    let desktop_data = tempfile::tempdir().unwrap();
    let path = desktop_data.path().join("managed-session");
    fs::write(&path, b"stale session").unwrap();
    #[cfg(unix)]
    let old_file = fs::File::open(&path).unwrap();

    let token = metheus_daemon_instance::generate_token().unwrap();
    let (mut daemon, endpoint) = listening(managed_daemon(profile.path(), &path, &token)).await;
    let session_json = fs::read(&path).unwrap();
    let session: Value = serde_json::from_slice(&session_json).unwrap();
    let record: metheus_daemon_instance::SessionFile =
        serde_json::from_slice(&session_json).unwrap();
    let client = Client::builder()
        .no_proxy()
        .timeout(DEADLINE)
        .build()
        .unwrap();
    let health: Value = client
        .get(format!("{endpoint}/health"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        health,
        json!({
            "service": "metheus-agent-daemon",
            "instanceId": session["instanceId"],
            "protocolVersion": metheus_protocol::PROTOCOL_VERSION,
        })
    );
    let active: Value = client
        .get(format!("{endpoint}/internal/managed-session"))
        .header("X-Metheus-Shutdown-Token", &token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        active,
        json!({
            "instanceId": session["instanceId"],
            "bootId": session["bootId"],
            "pid": daemon.0.id(),
        })
    );
    let active: metheus_daemon_instance::ManagedProcess = serde_json::from_value(active).unwrap();
    assert_eq!(active.identity, record.identity);
    assert_eq!(
        active.pid.expect("managed process reports its PID").get(),
        daemon.0.id()
    );
    assert_eq!(record.identity.boot_id.get_version_num(), 4);
    let boot_id = record.identity.boot_id;
    assert_eq!(
        session,
        json!({
            "instanceId": fs::read_to_string(home.join("instance-id")).unwrap(),
            "bootId": boot_id,
            "token": token,
            "address": endpoint.strip_prefix("http://").unwrap(),
        })
    );
    #[cfg(unix)]
    {
        use std::io::Read;
        use std::os::unix::fs::PermissionsExt;

        let mut previous = String::new();
        (&old_file).read_to_string(&mut previous).unwrap();
        assert_eq!(previous, "stale session", "the old file must stay intact");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    assert_eq!(fs::read_dir(desktop_data.path()).unwrap().count(), 1);
    daemon.kill().unwrap();
}

#[tokio::test]
async fn losing_daemon_cannot_overwrite_or_create_a_managed_session() {
    let profile = tempfile::tempdir().unwrap();
    configured_home(profile.path());
    let path = profile.path().join("managed-session");
    let (mut winner, _) = listening(managed_daemon(profile.path(), &path, "winner-token")).await;
    let winning_session = fs::read(&path).unwrap();

    failed(
        managed_daemon(profile.path(), &path, "loser-token"),
        "daemon_already_running",
    )
    .await;
    assert_eq!(fs::read(&path).unwrap(), winning_session);

    let unused_path = profile.path().join("unused-session");
    failed(
        managed_daemon(profile.path(), &unused_path, "loser-token"),
        "daemon_already_running",
    )
    .await;
    assert!(!unused_path.exists());
    assert_eq!(fs::read(&path).unwrap(), winning_session);
    winner.kill().unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn managed_daemon_removes_its_session_on_clean_exit() {
    let profile = tempfile::tempdir().unwrap();
    configured_home(profile.path());
    let path = profile.path().join("managed-session");
    let launch = || managed_daemon(profile.path(), &path, "managed-token");

    let (mut first, _) = listening(launch()).await;
    let first_session: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    first.terminate().await;
    assert!(
        !path.exists(),
        "the exiting daemon must remove its own session"
    );

    let (mut restarted, _) = listening(launch()).await;
    let next_session: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(next_session["instanceId"], first_session["instanceId"]);
    assert_ne!(next_session["bootId"], first_session["bootId"]);
    restarted.terminate().await;
}

#[cfg(unix)]
#[tokio::test]
async fn exiting_managed_daemon_preserves_a_session_for_another_boot() {
    let profile = tempfile::tempdir().unwrap();
    configured_home(profile.path());
    let path = profile.path().join("managed-session");
    let (mut daemon, _) = listening(managed_daemon(profile.path(), &path, "managed-token")).await;

    let mut session: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    session["bootId"] = json!(uuid::Uuid::nil());
    let replacement = tempfile::NamedTempFile::new_in(profile.path()).unwrap();
    serde_json::to_writer(replacement.as_file(), &session).unwrap();
    replacement.persist(&path).unwrap();
    let before = fs::read(&path).unwrap();

    daemon.terminate().await;
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[tokio::test]
async fn standalone_daemon_leaves_managed_session_files_alone() {
    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
    let path = home.join("managed-session");
    let (mut standalone, _) = listening(daemon(profile.path())).await;
    assert!(!path.exists());
    standalone.kill().unwrap();

    let (mut managed, _) = listening(managed_daemon(profile.path(), &path, "managed-token")).await;
    managed.kill().unwrap();
    let original = fs::read(&path).unwrap();

    let mut path_only = daemon(profile.path());
    path_only.env(MANAGED_PATH_ENV, &path);
    for command in [daemon(profile.path()), path_only] {
        let (mut standalone, _) = listening(command).await;
        assert_eq!(fs::read(&path).unwrap(), original);
        #[cfg(unix)]
        standalone.terminate().await;
        #[cfg(not(unix))]
        standalone.kill().unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
    }
}

#[tokio::test]
async fn shutdown_requires_a_managed_launch_and_its_unforwarded_boot_token() {
    let profile = tempfile::tempdir().unwrap();
    configured_home(profile.path());
    let path = profile.path().join("managed-session");
    let client = Client::builder()
        .no_proxy()
        .timeout(DEADLINE)
        .build()
        .unwrap();
    let (mut standalone, endpoint) = listening(daemon(profile.path())).await;
    let routes = [
        (reqwest::Method::POST, "/internal/shutdown"),
        (reqwest::Method::GET, "/internal/managed-session"),
    ];
    for (method, path) in &routes {
        assert_eq!(
            client
                .request(method.clone(), format!("{endpoint}{path}"))
                .header("X-Metheus-Shutdown-Token", "managed-token")
                .header("Forwarded", "for=192.0.2.1")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
    }
    standalone.kill().unwrap();

    let (mut managed, endpoint) =
        listening(managed_daemon(profile.path(), &path, "managed-token")).await;
    for (method, path) in routes {
        let request = || client.request(method.clone(), format!("{endpoint}{path}"));
        let header = "X-Metheus-Shutdown-Token";
        assert_eq!(
            request().send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            request()
                .header(header, "old-boot-token")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            request()
                .header(header, "managed-token")
                .header(header, "managed-token")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        for name in ["Forwarded", "X-Forwarded-For", "X-Forwarded-Custom"] {
            assert_eq!(
                request()
                    .header(header, "managed-token")
                    .header(name, "for=192.0.2.1")
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::FORBIDDEN,
                "forwarding header {name} on {path}"
            );
        }
    }
    assert!(managed.0.try_wait().unwrap().is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn signals_drain_requests_checkpoint_wal_and_release_the_home() {
    for signal in [libc::SIGTERM, libc::SIGINT] {
        let profile = tempfile::tempdir().unwrap();
        let home = configured_home(profile.path());
        // Keep an idle connection open so SQLite's last-close checkpoint cannot mask a missed drain.
        let database = rusqlite::Connection::open(home.join("metheus.sqlite3")).unwrap();
        database.pragma_update(None, "journal_mode", "WAL").unwrap();
        let (mut child, endpoint) = listening(daemon(profile.path())).await;
        let journal: String = database
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .unwrap();
        assert_eq!(journal, "wal");
        database
            .query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))
            .unwrap();
        let wal = home.join("metheus.sqlite3-wal");
        assert!(wal.metadata().unwrap().len() > 32);
        let token = fs::read_to_string(home.join("settings-token")).unwrap();
        let client = Client::builder()
            .no_proxy()
            .timeout(DEADLINE)
            .build()
            .unwrap();
        let mut events = client
            .get(format!("{endpoint}/conversations/events"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert!(events.chunk().await.unwrap().is_some());
        let body = r#"{"name":"Committed during signal shutdown"}"#;
        let mut write = begin_json_write(&endpoint, "POST /bots", &token, body).await;
        let deadline = Instant::now() + Duration::from_secs(5);
        child.signal(signal);
        timeout_at(deadline, events.bytes())
            .await
            .unwrap()
            .expect("stream closed cleanly");
        assert!(child.0.try_wait().unwrap().is_none());
        write.write_all(body.as_bytes()).await.unwrap();
        let mut response = String::new();
        timeout_at(deadline, write.read_to_string(&mut response))
            .await
            .unwrap()
            .unwrap();
        assert!(
            response.starts_with("HTTP/1.1 201 Created\r\n"),
            "{response}"
        );
        assert!(wait_for_exit(&mut child, deadline).await.success());
        assert!(
            !wal.exists() || wal.metadata().unwrap().len() == 0,
            "uncheckpointed WAL"
        );
        drop(database);
        let (_restarted, endpoint) = listening(daemon(profile.path())).await;
        let bots: Value = client
            .get(format!("{endpoint}/bots"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bots[0]["name"], "Committed during signal shutdown");
    }
}

#[tokio::test]
async fn managed_shutdown_closes_streams_and_drains_an_admitted_write() {
    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
    let path = profile.path().join("managed-session");
    let (mut child, endpoint) =
        listening(managed_daemon(profile.path(), &path, "managed-token")).await;
    let client = Client::builder()
        .no_proxy()
        .timeout(DEADLINE)
        .build()
        .unwrap();
    let settings_token = fs::read_to_string(home.join("settings-token")).unwrap();
    let bot: Value = client
        .post(format!("{endpoint}/bots"))
        .bearer_auth(&settings_token)
        .json(&json!({"name": "Before shutdown"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let bot_id = bot["id"].as_str().unwrap();
    let mut events = client
        .get(format!("{endpoint}/conversations/events"))
        .bearer_auth(&settings_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let first = events.chunk().await.unwrap().unwrap();
    assert!(str::from_utf8(&first).unwrap().contains("event: caught_up"));

    let body = r#"{"name":"Committed during shutdown"}"#;
    let mut write = begin_json_write(
        &endpoint,
        &format!("PATCH /bots/{bot_id}"),
        &settings_token,
        body,
    )
    .await;

    let shutdown = || {
        client
            .post(format!("{endpoint}/internal/shutdown"))
            .header("X-Metheus-Shutdown-Token", "managed-token")
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    assert_eq!(
        shutdown().send().await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(
        client
            .post(format!("{endpoint}/bots"))
            .bearer_auth(&settings_token)
            .json(&json!({"name": "Too late"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        shutdown().send().await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    timeout_at(deadline, async {
        while events
            .chunk()
            .await
            .expect("the SSE body ends cleanly")
            .is_some()
        {}
    })
    .await
    .expect("SSE closes before the admitted write is released");
    assert!(child.0.try_wait().unwrap().is_none());
    assert!(path.is_file());

    write.write_all(body.as_bytes()).await.unwrap();
    let mut response = String::new();
    timeout_at(deadline, write.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
    assert!(wait_for_exit(&mut child, deadline).await.success());
    assert!(!path.exists());

    let (_restarted, endpoint) = listening(daemon(profile.path())).await;
    let bots: Value = client
        .get(format!("{endpoint}/bots"))
        .bearer_auth(&settings_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bots.as_array().unwrap().len(), 1);
    assert_eq!(bots[0]["name"], "Committed during shutdown");
}

#[tokio::test]
async fn managed_shutdown_rejects_a_webhook_trigger_submitted_during_the_drain() {
    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
    let path = profile.path().join("managed-session");
    let (mut child, endpoint) =
        listening(managed_daemon(profile.path(), &path, "managed-token")).await;
    let client = Client::builder()
        .no_proxy()
        .timeout(DEADLINE)
        .build()
        .unwrap();
    let settings_token = fs::read_to_string(home.join("settings-token")).unwrap();
    let bot = uuid::Uuid::new_v4();
    let task = uuid::Uuid::new_v4();
    let db = rusqlite::Connection::open(home.join("metheus.sqlite3")).unwrap();
    db.execute(
        "INSERT INTO bots (id, name) VALUES (?1, 'Webhook Bot')",
        [bot.as_bytes()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO scheduled_tasks (id, bot_id, name, instructions, time_zone, deadline, event_trigger, event_revision)
         VALUES (?1, ?2, 'Webhook', 'Report a finding', 'UTC', 0, '{\"kind\":\"webhook\"}', ?3)",
        [task.as_bytes(), bot.as_bytes(), uuid::Uuid::new_v4().as_bytes()],
    ).unwrap();
    db.execute(
        "INSERT INTO scheduled_task_webhooks (task_id, scope) VALUES (?1, ?2)",
        [task.as_bytes(), uuid::Uuid::new_v4().as_bytes()],
    )
    .unwrap();
    drop(db);
    let webhook: Value = client
        .get(format!(
            "{endpoint}/bots/{bot}/scheduled-tasks/{task}/webhook"
        ))
        .bearer_auth(&settings_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let body = "{}";
    let target = format!("POST {}", webhook["path"].as_str().unwrap());
    let mut write =
        begin_json_write(&endpoint, &target, webhook["token"].as_str().unwrap(), body).await;

    let deadline = Instant::now() + Duration::from_secs(5);
    assert_eq!(
        client
            .post(format!("{endpoint}/internal/shutdown"))
            .header("X-Metheus-Shutdown-Token", "managed-token")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
    write.write_all(body.as_bytes()).await.unwrap();
    let mut response = String::new();
    timeout_at(deadline, write.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    assert!(
        response.starts_with("HTTP/1.1 503 Service Unavailable\r\n"),
        "{response}"
    );
    assert!(wait_for_exit(&mut child, deadline).await.success());
}

#[tokio::test]
async fn managed_shutdown_exits_at_the_deadline_with_a_blocked_sqlite_write() {
    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
    let path = profile.path().join("managed-session");
    let command = managed_daemon(profile.path(), &path, "managed-token");
    #[cfg(unix)]
    let command = {
        use std::os::unix::fs::PermissionsExt;
        // Ignore transport EOF so an extra executor grace period would exceed the deadline.
        let binary = profile.path().join("stalled-executor");
        fs::write(&binary, "#!/bin/sh\nexec sleep 15\n").unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        let mut command = command;
        command.env("METHEUS_BOT_SCREEN_EXECUTOR", binary);
        command
    };
    let (mut child, endpoint) = listening(command).await;
    let client = Client::builder()
        .no_proxy()
        .timeout(DEADLINE)
        .build()
        .unwrap();
    let settings_token = fs::read_to_string(home.join("settings-token")).unwrap();
    let body = r#"{"name":"Blocked write"}"#;
    let mut write = begin_json_write(&endpoint, "POST /bots", &settings_token, body).await;
    let mut db = rusqlite::Connection::open(home.join("metheus.sqlite3")).unwrap();
    let lock = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();

    let started = Instant::now();
    let shutdown = || {
        client
            .post(format!("{endpoint}/internal/shutdown"))
            .header("X-Metheus-Shutdown-Token", "managed-token")
    };
    assert_eq!(
        shutdown().send().await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    // Start SQLite's own busy timeout after the shutdown budget starts.
    tokio::time::sleep_until(started + Duration::from_secs(1)).await;
    write.write_all(body.as_bytes()).await.unwrap();
    assert_eq!(
        shutdown().send().await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    // Allow for process reaping and the interval before Bevy's next frame.
    let exit = wait_for_exit(&mut child, started + Duration::from_millis(5500)).await;
    assert!(exit.success(), "daemon exited with {exit}");
    assert!(started.elapsed() >= Duration::from_secs(5));
    assert!(!path.exists());
    drop(lock);

    let (_restarted, endpoint) = listening(daemon(profile.path())).await;
    let bots: Value = client
        .get(format!("{endpoint}/bots"))
        .bearer_auth(&settings_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bots, json!([]));
}

async fn begin_json_write(endpoint: &str, target: &str, token: &str, body: &str) -> TcpStream {
    let authority = endpoint.strip_prefix("http://").unwrap();
    let mut write = TcpStream::connect(authority).await.unwrap();
    write.write_all(format!(
        "{target} HTTP/1.1\r\nHost: {authority}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nExpect: 100-continue\r\nConnection: close\r\n\r\n",
        body.len(),
    ).as_bytes()).await.unwrap();
    // Hyper sends 100 Continue when the admitted handler begins reading the body.
    let mut admitted = [0; b"HTTP/1.1 100 Continue\r\n\r\n".len()];
    timeout(DEADLINE, write.read_exact(&mut admitted))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&admitted, b"HTTP/1.1 100 Continue\r\n\r\n");
    write
}

async fn wait_for_exit(daemon: &mut ChildGuard, deadline: Instant) -> std::process::ExitStatus {
    timeout_at(deadline, async {
        loop {
            if let Some(status) = daemon.0.try_wait().unwrap() {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("daemon exit deadline")
}

#[tokio::test]
async fn the_startup_lock_survives_until_exit_and_restart_preserves_state() {
    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
    let (mut first, endpoint) = listening(daemon(profile.path())).await;
    let other_cwd = profile.path().join("other-cwd");
    fs::create_dir(&other_cwd).unwrap();
    let mut duplicate = daemon(profile.path());
    duplicate.current_dir(&other_cwd).arg("--file-logs");
    failed(duplicate, "daemon_already_running").await;
    assert!(!home.join("logs").exists());
    #[cfg(unix)]
    {
        let alias = profile.path().join("profile-alias");
        std::os::unix::fs::symlink(profile.path(), &alias).unwrap();
        failed(daemon(&alias), "daemon_already_running").await;
    }

    let client = Client::builder()
        .no_proxy()
        .timeout(DEADLINE)
        .build()
        .unwrap();
    let id = instance_id(&client, &endpoint).await;
    assert_eq!(fs::read_to_string(home.join("instance-id")).unwrap(), id);
    let token = fs::read_to_string(home.join("settings-token")).unwrap();
    let bot: Value = client
        .post(format!("{endpoint}/bots"))
        .bearer_auth(&token)
        .json(&json!({"name": "Saved Bot"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    first.kill().unwrap();
    let db = rusqlite::Connection::open(home.join("metheus.sqlite3")).unwrap();
    assert_eq!(
        database_marker(&db),
        (METHEUS_APP_ID, CURRENT_SCHEMA_VERSION)
    );
    let schema_version: i32 = db
        .pragma_query_value(None, "schema_version", |row| row.get(0))
        .unwrap();
    let schema = schema_definitions(&db);
    assert!(!home.join("backups").exists());

    let mut restart = daemon(profile.path());
    restart.current_dir(&other_cwd);
    let (mut restarted, endpoint) = listening(restart).await;
    assert_eq!(instance_id(&client, &endpoint).await, id);
    assert_eq!(
        fs::read_to_string(home.join("settings-token")).unwrap(),
        token
    );
    assert_eq!(
        client
            .get(format!("{endpoint}/settings"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .get(format!("{endpoint}/settings"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let bots: Value = client
        .get(format!("{endpoint}/bots"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bots[0]["id"], bot["id"]);
    assert_eq!(
        database_marker(&db),
        (METHEUS_APP_ID, CURRENT_SCHEMA_VERSION)
    );
    assert_eq!(schema_definitions(&db), schema);
    assert_eq!(
        db.pragma_query_value(None, "schema_version", |row| row.get::<_, i32>(0))
            .unwrap(),
        schema_version
    );
    assert!(!home.join("backups").exists());
    restarted.kill().unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn restrictive_umask_does_not_prevent_daemon_restart() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
    let lock = home.join("daemon.lock");
    let launch = || {
        let mut shell = Command::new("sh");
        shell.args([
            "-c",
            "umask 0777; exec \"$@\"",
            "daemon-with-umask",
            env!("CARGO_BIN_EXE_metheus-agent-daemon"),
        ]);
        configure_daemon_command(shell, profile.path())
    };

    let (mut child, _) = listening(launch()).await;
    let first_lock = fs::metadata(&lock).unwrap();
    assert_eq!(first_lock.permissions().mode() & 0o777, 0o600);
    failed(launch(), "daemon_already_running").await;
    child.kill().unwrap();

    fs::set_permissions(&lock, fs::Permissions::from_mode(0o000)).unwrap();
    let (mut restarted, _) = listening(launch()).await;
    let repaired_lock = fs::metadata(&lock).unwrap();
    assert_eq!(repaired_lock.permissions().mode() & 0o777, 0o600);
    assert_eq!(repaired_lock.ino(), first_lock.ino());
    restarted.kill().unwrap();
}

#[cfg(unix)]
#[test]
fn readers_reject_named_pipes_without_waiting_for_a_writer() {
    use metheus_daemon_instance::DaemonHome;
    use std::process::Command;
    use std::sync::mpsc;
    use std::time::Duration;

    let directory = tempfile::tempdir().unwrap();
    for name in ["config.toml", "instance-id", "settings-token"] {
        assert!(
            Command::new("mkfifo")
                .arg(directory.path().join(name))
                .status()
                .unwrap()
                .success()
        );
    }
    let home = DaemonHome::at(directory.path()).unwrap();
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        send.send([
            home.listen_port().unwrap_err().code(),
            home.instance_id().unwrap_err().code(),
            home.settings_token_for(uuid::Uuid::nil())
                .unwrap_err()
                .code(),
        ])
        .unwrap();
    });
    assert_eq!(
        receive
            .recv_timeout(Duration::from_secs(2))
            .expect("reads must not block"),
        [
            "daemon_config_read_failed",
            "instance_id_invalid",
            "settings_token_invalid"
        ]
    );
}

#[tokio::test]
async fn rejects_invalid_bootstrap_files_without_replacing_them() {
    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
    for (name, code, values) in [
        (
            "settings-token",
            "settings_token_invalid",
            [b"contains a space".as_slice(), b"\xff", b""],
        ),
        (
            "instance-id",
            "instance_id_invalid",
            [b"invalid UUID".as_slice(), b"\xff", b""],
        ),
    ] {
        let path = home.join(name);
        for bytes in values {
            fs::write(&path, bytes).unwrap();
            failed(daemon(profile.path()), code).await;
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
        fs::remove_file(path).unwrap();
    }
}

#[tokio::test]
async fn startup_overrides_are_independent_and_leave_home_configuration_untouched() {
    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
    let occupied = occupied_daemon_port(&home);
    let config = format!(
        "listen_port = {}\nworkspace = 'invalid'\nself_update = true\n",
        occupied.local_addr().unwrap().port()
    );
    fs::write(home.join("config.toml"), &config).unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let mut command = daemon(profile.path());
    command
        .env(
            "METHEUS_LISTEN_PORT",
            occupied.local_addr().unwrap().port().to_string(),
        )
        .env("METHEUS_WORKSPACE", workspace.path())
        .env("METHEUS_NO_SELF_UPDATE", "false")
        .args([
            "--file-logs",
            "--listen-port",
            "0",
            "--no-self-update",
            "--host-tools",
        ]);
    let (_child, endpoint) = listening(command).await;
    assert!(endpoint.starts_with("http://127.0.0.1:"));
    let client = Client::builder()
        .no_proxy()
        .timeout(DEADLINE)
        .build()
        .unwrap();
    let install = client
        .post(format!("{endpoint}/update/install"))
        .send()
        .await
        .unwrap();
    assert_eq!(install.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        fs::read_to_string(home.join("config.toml")).unwrap(),
        config
    );
}

#[tokio::test]
async fn startup_rejects_ambiguous_or_invalid_overrides_before_readiness() {
    let profile = tempfile::tempdir().unwrap();
    for (args, reason) in [
        (
            &["--no-self-update", "--no-self-update"][..],
            "unknown_or_duplicate_argument",
        ),
        (
            &["--host-tools", "--host-tools=false"],
            "unknown_or_duplicate_argument",
        ),
        (&["--host-tools=invalid"], "invalid_host_tools"),
        (&["--listen-port", "65536"], "invalid_listen_port"),
        (&["--workspace", "--host-tools"], "missing_startup_value"),
        (&["--vault-key-file", "relative"], "invalid_vault_key_file"),
        (&["--tls-key", "server.key"], "remote_listen_required"),
        (
            &["--remote-listen", "0.0.0.0:8766", "--tls-key", "server.key"],
            "tls_cert_required",
        ),
        (
            &["--remote-listen", "invalid", "--tls-cert", "server.pem"],
            "invalid_remote_listen",
        ),
    ] {
        let mut command = daemon(profile.path());
        command.args(args);
        failed(command, reason).await;
    }
    for (name, reason) in [
        ("METHEUS_NO_SELF_UPDATE", "invalid_no_self_update"),
        ("METHEUS_HOST_TOOLS", "invalid_host_tools"),
        ("METHEUS_LISTEN_PORT", "invalid_listen_port"),
        ("METHEUS_VAULT_KEY_FILE", "invalid_vault_key_file"),
    ] {
        let mut command = daemon(profile.path());
        command.env(name, "invalid");
        failed(command, reason).await;
    }
    assert!(!profile.path().join(".metheus").exists());
}

#[tokio::test]
async fn configured_https_never_falls_back_to_plaintext() {
    let profile = tempfile::tempdir().unwrap();
    configured_home(profile.path());
    let mut combined = daemon(profile.path());
    combined.args([
        "--remote-listen",
        "0.0.0.0:8443",
        "--tls-cert",
        "server.pem",
    ]);
    failed(combined, "tls_cert_read_failed").await;
    let mut separate = daemon(profile.path());
    separate
        .env("METHEUS_REMOTE_LISTEN", "[::]:8443")
        .env("METHEUS_TLS_CERT", "cert.pem")
        .env("METHEUS_TLS_KEY", "key.pem");
    failed(separate, "tls_cert_read_failed").await;
}

#[tokio::test]
async fn invalid_tls_material_fails_before_readiness() {
    let profile = tempfile::tempdir().unwrap();
    configured_home(profile.path());
    let identity = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let cert = identity.cert.pem();
    let key = identity.signing_key.serialize_pem();
    let mismatch = rcgen::KeyPair::generate().unwrap().serialize_pem();
    let encrypted =
        "-----BEGIN ENCRYPTED PRIVATE KEY-----\nAQID\n-----END ENCRYPTED PRIVATE KEY-----";
    let invalid = "-----BEGIN CERTIFICATE-----\nAQID\n-----END CERTIFICATE-----";
    for (chain, private, reason) in [
        ("invalid", &key[..], "tls_cert_invalid"),
        (invalid, &key, "tls_cert_invalid"),
        (&cert, "", "tls_key_missing"),
        (&cert, encrypted, "tls_key_encrypted"),
        (&cert, &mismatch, "tls_key_mismatch"),
    ] {
        fs::write(
            profile.path().join("server.pem"),
            format!("{chain}\n{private}"),
        )
        .unwrap();
        let mut command = daemon(profile.path());
        command.args(["--remote-listen", "127.0.0.1:0", "--tls-cert", "server.pem"]);
        failed(command, reason).await;
    }
    fs::write(profile.path().join("cert.pem"), cert).unwrap();
    let mut command = daemon(profile.path());
    command.args([
        "--remote-listen",
        "127.0.0.1:0",
        "--tls-cert",
        "cert.pem",
        "--tls-key",
        "missing.key",
    ]);
    failed(command, "tls_key_read_failed").await;
}

async fn tls_stream(
    tls: &https::Https,
    version: &'static tokio_rustls::rustls::SupportedProtocolVersion,
) -> tokio_rustls::client::TlsStream<TcpStream> {
    use tokio_rustls::rustls::{ClientConfig, RootCertStore, crypto::aws_lc_rs};
    let mut roots = RootCertStore::empty();
    roots.add(tls.identity.cert.der().clone()).unwrap();
    let mut config = ClientConfig::builder_with_provider(aws_lc_rs::default_provider().into())
        .with_protocol_versions(&[version])
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let socket = TcpStream::connect(tls.address).await.unwrap();
    tokio_rustls::TlsConnector::from(std::sync::Arc::new(config))
        .connect(tls.address.ip().into(), socket)
        .await
        .unwrap()
}

#[tokio::test]
async fn tls_handshake_negotiates_only_http1_and_serves_the_same_daemon() {
    use tokio_rustls::rustls::version;
    let profile = tempfile::tempdir().unwrap();
    configured_home(profile.path());
    let tls = https::Https::new();
    let mut command = daemon(profile.path());
    fs::write(profile.path().join("cert.pem"), tls.identity.cert.pem()).unwrap();
    fs::write(
        profile.path().join("key.pem"),
        tls.identity.signing_key.serialize_pem(),
    )
    .unwrap();
    command
        .env("METHEUS_REMOTE_LISTEN", tls.address.to_string())
        .env("METHEUS_TLS_CERT", "cert.pem")
        .env("METHEUS_TLS_KEY", "key.pem");
    let (_child, local) = listening(command).await;
    let client = tls.client().timeout(DEADLINE).build().unwrap();
    let health = |url: String| client.get(format!("{url}/health")).send();
    let local = health(local)
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let remote = health(tls.url())
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(local, remote);
    assert!(health(format!("http://{}", tls.address)).await.is_err());
    for version in [&version::TLS12, &version::TLS13] {
        let stream = tls_stream(&tls, version).await;
        assert_eq!(stream.get_ref().1.alpn_protocol(), Some(&b"http/1.1"[..]));
    }
}

#[tokio::test]
async fn stalled_remote_connections_are_bounded_and_expire() {
    let profile = tempfile::tempdir().unwrap();
    configured_home(profile.path());
    let tls = https::Https::new();
    let mut command = daemon(profile.path());
    tls.configure(&mut command, profile.path());
    let (_child, local) = listening(command).await;
    let mut partial = tls_stream(&tls, &tokio_rustls::rustls::version::TLS13).await;
    partial
        .write_all(b"GET /health HTTP/1.1\r\nHost: ")
        .await
        .unwrap();
    let mut stalled = Vec::new();
    for _ in 1..128 {
        stalled.push(TcpStream::connect(tls.address).await.unwrap());
    }
    let mut excess = TcpStream::connect(tls.address).await.unwrap();
    let closed = |result: io::Result<usize>| matches!(result, Ok(0) | Err(_));
    assert!(closed(
        timeout(Duration::from_secs(2), excess.read(&mut [0]))
            .await
            .expect("connection limit")
    ));
    let client = tls.client().timeout(DEADLINE).build().unwrap();
    client
        .get(format!("{local}/health"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(closed(
        timeout(DEADLINE, stalled[0].read(&mut [0]))
            .await
            .expect("handshake timeout")
    ));
    assert!(closed(
        timeout(DEADLINE, partial.read(&mut [0]))
            .await
            .expect("header timeout")
    ));
    client
        .get(format!("{}/health", tls.url()))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
}

#[tokio::test]
async fn occupied_https_port_prevents_loopback_readiness() {
    let profile = tempfile::tempdir().unwrap();
    configured_home(profile.path());
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let identity = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    fs::write(profile.path().join("cert.pem"), identity.cert.pem()).unwrap();
    fs::write(
        profile.path().join("key.pem"),
        identity.signing_key.serialize_pem(),
    )
    .unwrap();
    let mut command = daemon(profile.path());
    command
        .env(
            "METHEUS_REMOTE_LISTEN",
            occupied.local_addr().unwrap().to_string(),
        )
        .env("METHEUS_TLS_CERT", "cert.pem")
        .env("METHEUS_TLS_KEY", "key.pem");
    failed(command, "remote_bind_failed").await;
}

#[tokio::test]
async fn rejects_a_relative_account_home_and_retired_launcher_flags() {
    let profile = tempfile::tempdir().unwrap();
    let mut relative = daemon(profile.path());
    relative
        .env("HOME", "relative-profile")
        .env("USERPROFILE", "relative-profile");
    failed(relative, "daemon_home_unavailable").await;
    for args in [&["--init"][..], &["--instance-root", "old-location"]] {
        let mut command = daemon(profile.path());
        command.args(args);
        failed(command, "unknown_or_duplicate_argument").await;
    }
    assert!(fs::read_dir(profile.path()).unwrap().next().is_none());
}

#[tokio::test]
async fn rejects_unknown_and_retired_daemon_config() {
    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
    for config in [
        "layout_version = 1",
        "[web_search]",
        "linear_staging_broker_origin = 'http://retired.invalid'",
        "unknown_setting = true",
        "unclosed = [",
    ] {
        fs::write(
            home.join("config.toml"),
            format!("listen_port = 0\n{config}\n"),
        )
        .unwrap();
        failed(daemon(profile.path()), "daemon_config_invalid_toml").await;
        for name in [
            "workspace",
            "settings-token",
            "instance-id",
            "metheus.sqlite3",
        ] {
            assert!(!home.join(name).exists(), "invalid config created {name}");
        }
    }
}

#[tokio::test]
async fn accepts_only_the_default_relative_workspace() {
    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
    for escape in [
        "../workspace",
        "workspace/../workspace",
        "other",
        "workspace/child",
    ] {
        fs::write(
            home.join("config.toml"),
            format!("listen_port = 0\nworkspace = '{escape}'\n"),
        )
        .unwrap();
        failed(
            daemon(profile.path()),
            "workspace_must_be_workspace_or_an_absolute_path",
        )
        .await;
    }
    fs::write(
        home.join("config.toml"),
        "listen_port = 0\nworkspace = './workspace/./'\n",
    )
    .unwrap();
    let (mut child, _) = listening(daemon(profile.path())).await;
    assert!(home.join("workspace").is_dir());
    child.kill().unwrap();
}

#[tokio::test]
async fn external_workspace_must_be_an_existing_disjoint_directory() {
    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
    let configure = |workspace: &Path| {
        let workspace = serde_json::to_string(workspace).unwrap();
        fs::write(
            home.join("config.toml"),
            format!("listen_port = 0\nworkspace = {workspace}\n"),
        )
        .unwrap();
    };
    let child_path = home.join("child");
    fs::create_dir(&child_path).unwrap();
    for overlap in [profile.path(), home.as_path(), child_path.as_path()] {
        configure(overlap);
        failed(
            daemon(profile.path()),
            "external_workspace_must_be_disjoint_from_daemon_home",
        )
        .await;
    }
    #[cfg(unix)]
    {
        let alias = profile.path().join("alias");
        std::os::unix::fs::symlink(&child_path, &alias).unwrap();
        configure(&alias);
        failed(
            daemon(profile.path()),
            "external_workspace_must_be_disjoint_from_daemon_home",
        )
        .await;
    }
    let external = profile.path().join(".metheus-external");
    configure(&external);
    failed(daemon(profile.path()), "external_workspace_unavailable").await;
    fs::write(&external, "a file").unwrap();
    failed(daemon(profile.path()), "workspace_must_be_a_directory").await;
    fs::remove_file(&external).unwrap();
    fs::create_dir(&external).unwrap();
    let (mut child, _) = listening(daemon(profile.path())).await;
    child.kill().unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn default_workspace_must_resolve_to_its_directory_in_daemon_home() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
    let sibling = profile.path().join("sibling");
    fs::create_dir(&sibling).unwrap();
    fs::set_permissions(&sibling, fs::Permissions::from_mode(0o755)).unwrap();
    symlink(&sibling, home.join("workspace")).unwrap();

    failed(daemon(profile.path()), "default_workspace_unavailable").await;
    assert_eq!(
        fs::metadata(sibling).unwrap().permissions().mode() & 0o777,
        0o755
    );
}

#[cfg(unix)]
#[tokio::test]
async fn sqlite_wal_sidecars_inherit_private_database_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
    let database = home.join("metheus.sqlite3");
    let connection = rusqlite::Connection::open(&database).unwrap();
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .unwrap();
    drop(connection);
    fs::set_permissions(&database, fs::Permissions::from_mode(0o644)).unwrap();
    let (mut child, _) = listening(daemon(profile.path())).await;
    for name in [
        "metheus.sqlite3",
        "metheus.sqlite3-wal",
        "metheus.sqlite3-shm",
    ] {
        assert_eq!(
            fs::metadata(home.join(name)).unwrap().permissions().mode() & 0o777,
            0o600,
            "{name}"
        );
    }
    child.kill().unwrap();
}
