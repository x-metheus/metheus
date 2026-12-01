use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;

const DEADLINE: Duration = Duration::from_secs(10);
const SECRET: &str = "fixture-secret-in-database-path";

fn daemon(profile: &Path, root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_metheus-agent-daemon"));
    command
        .kill_on_drop(true)
        .current_dir(profile)
        .arg("--instance-root")
        .arg(root)
        .env("RUST_LOG", "trace")
        .env_remove("OPENAI_API_KEY")
        .env_remove("OPENAI_BASE_URL")
        .env_remove("ANTHROPIC_BASE_URL")
        .env_remove("METHEUS_AGENT_RECALL_MODEL_DIR")
        .env_remove("METHEUS_AGENT_RECALL_BUNDLE_DIR")
        .env_remove("METHEUS_AGENT_RECALL_DOWNLOAD")
        .env_remove("OMARCHY_AGENT_RECALL_MODEL_DIR")
        .env_remove("OMARCHY_AGENT_RECALL_BUNDLE_DIR")
        .env_remove("OMARCHY_AGENT_RECALL_DOWNLOAD")
        .stdin(Stdio::null());
    command
}

fn initialize(profile: &Path, root: &Path, port: u16) {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_metheus-agent-daemon"))
        .current_dir(profile)
        .args(["--init", "--instance-root"])
        .arg(root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    std::fs::write(root.join("config.toml"), format!("listen_port = {port}\n")).unwrap();
}

#[tokio::test]
async fn standalone_sends_diagnostics_to_stderr_and_only_readiness_to_stdout() {
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path().join("instance");
    initialize(profile.path(), &root, 0);
    let mut child = daemon(profile.path(), &root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut readiness = String::new();
    tokio::time::timeout(DEADLINE, stdout.read_line(&mut readiness))
        .await
        .unwrap()
        .unwrap();
    let address = readiness
        .trim_end()
        .strip_prefix("LISTENING http://")
        .expect("readiness line");
    assert!(
        address
            .parse::<std::net::SocketAddr>()
            .unwrap()
            .ip()
            .is_loopback()
    );
    child.kill().await.unwrap();
    let output = child.wait_with_output().await.unwrap();
    let mut rest = String::new();
    stdout.read_to_string(&mut rest).await.unwrap();
    assert!(rest.is_empty(), "unexpected stdout after readiness: {rest}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("Agent Daemon startup"));
    assert!(stderr.contains("Agent Daemon ready"));
    assert!(!root.join("logs").exists());
}

#[tokio::test]
async fn managed_startup_failure_reaches_its_file_or_stderr_when_file_is_unavailable() {
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path().join(SECRET);
    initialize(profile.path(), &root, 0);
    std::fs::remove_file(root.join("data/metheus.sqlite3")).unwrap();
    let logs = root.join("logs");

    let managed = tokio::time::timeout(
        DEADLINE,
        daemon(profile.path(), &root).arg("--file-logs").output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(managed.status.code(), Some(1));
    assert!(managed.stdout.is_empty());
    assert!(managed.stderr.is_empty());
    let records = std::fs::read_to_string(logs.join("agent-daemon.log")).unwrap();
    assert!(records.contains("Agent Daemon startup"));
    assert!(records.contains("Agent Daemon startup failed"));
    assert!(records.contains("instance_database_missing_or_invalid"));
    assert!(!records.contains(SECRET));
    std::fs::remove_dir_all(&logs).unwrap();
    std::fs::write(&logs, b"unavailable directory").unwrap();

    let fallback = tokio::time::timeout(
        DEADLINE,
        daemon(profile.path(), &root).arg("--file-logs").output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(fallback.status.code(), Some(1));
    assert!(fallback.stdout.is_empty());
    let stderr = String::from_utf8(fallback.stderr).unwrap();
    assert!(
        stderr.contains("log_open_failed")
            && stderr.contains("instance_database_missing_or_invalid")
    );
    assert!(!stderr.contains(SECRET));
    assert_eq!(std::fs::read(&logs).unwrap(), b"unavailable directory");
}

#[tokio::test]
async fn bind_failure_logs_the_io_kind() {
    let profile = tempfile::tempdir().unwrap();
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let root = profile.path().join("instance");
    initialize(profile.path(), &root, socket.local_addr().unwrap().port());
    let output = tokio::time::timeout(DEADLINE, daemon(profile.path(), &root).output())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr
            .lines()
            .any(|line| line.contains("http_bind_failed") && line.contains("AddrInUse"))
    );
}
