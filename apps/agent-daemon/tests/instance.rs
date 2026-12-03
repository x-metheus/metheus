use std::fs;
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::time::timeout;

const DEADLINE: Duration = Duration::from_secs(10);

struct ChildGuard(Child);

impl ChildGuard {
    fn kill(&mut self) -> io::Result<()> {
        let _ = self.0.kill();
        self.0.wait().map(drop)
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
        .env_remove("METHEUS_AGENT_RECALL_DOWNLOAD")
        .env_remove("METHEUS_AGENT_RECALL_BUNDLE_DIR")
        .env_remove("METHEUS_AGENT_RECALL_MODEL_DIR")
        .stdin(Stdio::null());
    command
}

fn configured_home(profile: &Path) -> PathBuf {
    let home = profile.join(".metheus");
    fs::create_dir(&home).unwrap();
    fs::write(home.join("config.toml"), "listen_port = 0\n").unwrap();
    home
}

async fn listening(mut command: Command) -> (ChildGuard, String) {
    let mut child = ChildGuard(command.stdout(Stdio::piped()).spawn().unwrap());
    let stdout = child.0.stdout.take().unwrap();
    let line = timeout(
        DEADLINE,
        tokio::task::spawn_blocking(move || {
            let mut stdout = BufReader::new(stdout);
            let mut line = String::new();
            stdout.read_line(&mut line)?;
            Ok::<_, io::Error>(line)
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
    (child, endpoint.to_owned())
}

async fn failed(mut command: Command, diagnostic: &str) {
    let output = timeout(
        DEADLINE,
        tokio::task::spawn_blocking(move || command.output()),
    )
    .await
    .expect("daemon should exit before listening")
    .unwrap()
    .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(diagnostic), "{stderr}");
}

#[tokio::test]
async fn ordinary_start_bootstraps_a_flat_daemon_home() {
    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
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
        for name in ["settings-token", "instance-id", "metheus.sqlite3"] {
            assert_eq!(mode(name), 0o600, "{name}");
        }
    }
    for name in ["data", "secrets", "cache", "logs", "master.key"] {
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
    let cache = home.join("cache");
    fs::create_dir(&cache).unwrap();
    let attachments = cache.join("secrets");
    let (mut child, _) = listening(daemon(profile.path())).await;
    assert!(!attachments.exists());
    child.kill().unwrap();

    let stale_execution = attachments.join("execution-interrupted");
    fs::create_dir_all(&stale_execution).unwrap();
    fs::write(stale_execution.join("field-0"), b"fixture secret").unwrap();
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
            home.config().unwrap_err().code(),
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
