use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const DEADLINE: Duration = Duration::from_secs(10);
const SECRET: &str = "fixture-secret-in-database-path";

struct ChildGuard(Child);

impl ChildGuard {
    fn kill(&mut self) -> io::Result<()> {
        let _ = self.0.kill();
        self.0.wait().map(drop)
    }

    fn wait_with_output(mut self) -> io::Result<std::process::Output> {
        let mut stdout = Vec::new();
        if let Some(mut pipe) = self.0.stdout.take() {
            pipe.read_to_end(&mut stdout)?;
        }
        let mut stderr = Vec::new();
        if let Some(mut pipe) = self.0.stderr.take() {
            pipe.read_to_end(&mut stderr)?;
        }
        let status = self.0.wait()?;
        Ok(std::process::Output {
            status,
            stdout,
            stderr,
        })
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn daemon(profile: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_metheus-agent-daemon"));
    command
        .current_dir(profile)
        .env("HOME", profile)
        .env("USERPROFILE", profile)
        .env("RUST_LOG", "trace")
        .env_remove("OPENAI_API_KEY")
        .env_remove("OPENAI_BASE_URL")
        .env_remove("ANTHROPIC_BASE_URL")
        .env_remove("METHEUS_AGENT_RECALL_MODEL_DIR")
        .env_remove("METHEUS_AGENT_RECALL_BUNDLE_DIR")
        .env_remove("METHEUS_AGENT_RECALL_DOWNLOAD")
        .stdin(Stdio::null());
    command
}

fn configure(profile: &Path, port: u16) -> std::path::PathBuf {
    let home = profile.join(".metheus");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.toml"), format!("listen_port = {port}\n")).unwrap();
    home
}

#[tokio::test]
async fn standalone_sends_diagnostics_to_stderr_and_only_readiness_to_stdout() {
    let profile = tempfile::tempdir().unwrap();
    let home = configure(profile.path(), 0);
    let mut child = ChildGuard(
        daemon(profile.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = child.0.stdout.take().unwrap();
    let (readiness, mut stdout) = tokio::time::timeout(
        DEADLINE,
        tokio::task::spawn_blocking(move || {
            let mut reader = BufReader::new(stdout);
            let mut readiness = String::new();
            reader.read_line(&mut readiness)?;
            Ok::<_, io::Error>((readiness, reader))
        }),
    )
    .await
    .unwrap()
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
    let _ = child.0.kill();
    let output = tokio::task::spawn_blocking(move || child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    let rest = tokio::task::spawn_blocking(move || {
        let mut rest = String::new();
        stdout.read_to_string(&mut rest)?;
        Ok::<_, io::Error>(rest)
    })
    .await
    .unwrap()
    .unwrap();
    assert!(rest.is_empty(), "unexpected stdout after readiness: {rest}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("Agent Daemon startup"));
    assert!(stderr.contains("Agent Daemon ready"));
    assert!(!home.join("logs").exists());
}

#[tokio::test]
async fn file_logging_bootstraps_a_home_without_config() {
    let profile = tempfile::tempdir().unwrap();
    let home = profile.path().join(".metheus");
    let mut child = ChildGuard(
        daemon(profile.path())
            .arg("--file-logs")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = child.0.stdout.take().unwrap();
    let readiness = tokio::time::timeout(
        DEADLINE,
        tokio::task::spawn_blocking(move || {
            let mut stdout = BufReader::new(stdout);
            let mut readiness = String::new();
            stdout.read_line(&mut readiness)?;
            Ok::<_, io::Error>(readiness)
        }),
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();
    let logs = std::fs::read_to_string(home.join("logs/agent-daemon.log")).unwrap();
    assert!(logs.contains("Agent Daemon startup"));
    assert!(!home.join("config.toml").exists());
    assert!(home.join("workspace").is_dir());
    assert!(home.join("settings-token").is_file());
    assert!(home.join("metheus.sqlite3").is_file());
    if readiness.is_empty() {
        // A daemon running outside the test suite can already own the default port.
        let status = tokio::task::spawn_blocking(move || child.0.wait())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(status.code(), Some(1));
        assert!(
            logs.contains("http_bind_failed") && logs.contains("AddrInUse"),
            "{logs}"
        );
    } else {
        assert_eq!(readiness.trim_end(), "LISTENING http://127.0.0.1:8765");
        assert!(logs.contains("Agent Daemon ready"));
        child.kill().unwrap();
    }
}

#[tokio::test]
async fn managed_startup_failure_reaches_its_file_or_stderr_when_file_is_unavailable() {
    let profile = tempfile::tempdir().unwrap();
    let profile = profile.path().join(SECRET);
    let home = configure(&profile, 0);
    std::fs::create_dir(home.join("metheus.sqlite3")).unwrap();
    let logs = home.join("logs");

    let mut command = daemon(&profile);
    command.arg("--file-logs");
    let managed = tokio::time::timeout(
        DEADLINE,
        tokio::task::spawn_blocking(move || command.output()),
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();
    assert_eq!(managed.status.code(), Some(1));
    assert!(managed.stdout.is_empty());
    assert!(managed.stderr.is_empty());
    let records = std::fs::read_to_string(logs.join("agent-daemon.log")).unwrap();
    assert!(records.contains("Agent Daemon startup"));
    assert!(records.contains("Agent Daemon startup failed"));
    assert!(records.contains("daemon_database_unavailable"));
    assert!(!records.contains(SECRET));
    std::fs::remove_dir_all(&logs).unwrap();
    std::fs::write(&logs, b"unavailable directory").unwrap();

    let mut command = daemon(&profile);
    command.arg("--file-logs");
    let fallback = tokio::time::timeout(
        DEADLINE,
        tokio::task::spawn_blocking(move || command.output()),
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();
    assert_eq!(fallback.status.code(), Some(1));
    assert!(fallback.stdout.is_empty());
    let stderr = String::from_utf8(fallback.stderr).unwrap();
    assert!(stderr.contains("log_open_failed") && stderr.contains("daemon_database_unavailable"));
    assert!(!stderr.contains(SECRET));
    assert_eq!(std::fs::read(&logs).unwrap(), b"unavailable directory");
}

#[tokio::test]
async fn bind_failure_logs_the_io_kind() {
    let profile = tempfile::tempdir().unwrap();
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    configure(profile.path(), socket.local_addr().unwrap().port());
    let mut command = daemon(profile.path());
    let output = tokio::time::timeout(
        DEADLINE,
        tokio::task::spawn_blocking(move || command.output()),
    )
    .await
    .unwrap()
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
