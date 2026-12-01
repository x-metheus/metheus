use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::Client;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Child;

fn daemon(cwd: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_metheus-agent-daemon"));
    command
        .current_dir(cwd)
        .env_remove("OPENAI_API_KEY")
        .env_remove("OPENAI_BASE_URL")
        .env_remove("ANTHROPIC_BASE_URL")
        .env_remove("METHEUS_AGENT_RECALL_DOWNLOAD")
        .env_remove("METHEUS_AGENT_RECALL_BUNDLE_DIR")
        .env_remove("METHEUS_AGENT_RECALL_MODEL_DIR")
        .stdin(Stdio::null());
    command
}

fn init(root: &Path, cwd: &Path) -> Output {
    daemon(cwd)
        .args(["--init", "--instance-root"])
        .arg(root)
        .output()
        .unwrap()
}

#[test]
fn initializes_only_empty_roots_with_private_managed_data() {
    let fixture = tempfile::tempdir().unwrap();
    let cwd = fixture.path();
    let root = cwd.join("instance");
    std::fs::create_dir(&root).unwrap();
    let output = init(&root, cwd);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let config = std::fs::read_to_string(root.join("config.toml")).unwrap();
    assert_eq!(
        config,
        "layout_version = 1\nlisten_port = 8765\nworkspace = \"workspace\"\nhost_tools_enabled = false\n"
    );
    for file in [
        "data/metheus.sqlite3",
        "secrets/instance-id",
        "secrets/settings-token",
    ] {
        let metadata = std::fs::metadata(root.join(file)).unwrap();
        assert!(metadata.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(metadata.permissions().mode() & 0o777, 0o600, "{file}");
        }
    }
    let token = fs::read_to_string(root.join("secrets/settings-token")).unwrap();
    let token_bytes = URL_SAFE_NO_PAD
        .decode(token)
        .expect("URL-safe settings token");
    assert_eq!(token_bytes.len(), 32, "settings token length in bytes");
    let id = fs::read_to_string(root.join("secrets/instance-id")).unwrap();
    assert_eq!(uuid::Uuid::parse_str(&id).unwrap().get_version_num(), 4);
    assert!(!root.join("secrets/master.key").exists());
    assert_eq!(
        fs::metadata(root.join("data/metheus.sqlite3"))
            .unwrap()
            .len(),
        0
    );
    assert!(root.join("workspace").is_dir());
    assert!(!root.join("cache").exists());
    assert!(!root.join("logs").exists());
    assert!(!init(&root, cwd).status.success());
    assert!(!init(Path::new("relative"), cwd).status.success());
    assert!(!cwd.join("relative").exists());
    let occupied = cwd.join("occupied");
    std::fs::create_dir(&occupied).unwrap();
    std::fs::write(occupied.join("keep"), b"old data").unwrap();
    assert!(!init(&occupied, cwd).status.success());
    assert_eq!(std::fs::read(occupied.join("keep")).unwrap(), b"old data");
}

fn start(root: &Path, cwd: &Path) -> Command {
    let mut command = daemon(cwd);
    command.arg("--instance-root").arg(root);
    command
}

async fn listening(command: Command) -> (Child, String) {
    let mut command = tokio::process::Command::from(command);
    let mut child = command
        .kill_on_drop(true)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(5), stdout.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    let endpoint = line
        .trim_end()
        .strip_prefix("LISTENING ")
        .expect("daemon listener endpoint");
    (child, endpoint.to_owned())
}

fn failed(mut command: Command, diagnostic: &str) {
    let output = command.output().unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(diagnostic), "{stderr}");
}

#[tokio::test]
async fn starts_with_a_retired_setting_in_existing_config() {
    let profile = tempfile::tempdir().unwrap();
    let cwd = profile.path();
    let root = cwd.join("instance");
    assert!(init(&root, cwd).status.success());
    fs::write(
        root.join("config.toml"),
        "listen_port = 0\nlinear_staging_broker_origin = \"http://retired.invalid\"\n",
    )
    .unwrap();
    let (mut child, _) = listening(start(&root, cwd)).await;
    child.kill().await.unwrap();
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
async fn locks_the_selected_root_and_keeps_disjoint_instances_isolated() {
    let profile = tempfile::tempdir().unwrap();
    let first = profile.path().join("first");
    let second = profile.path().join("second");
    for root in [&first, &second] {
        assert!(init(root, profile.path()).status.success());
        fs::write(root.join("config.toml"), "listen_port = 0\n").unwrap();
    }
    let (mut left, first_endpoint) = listening(start(&first, profile.path())).await;
    let (mut right, second_endpoint) = listening(start(&second, profile.path())).await;
    assert_ne!(first_endpoint, second_endpoint);
    assert!(first_endpoint.starts_with("http://127.0.0.1:"));
    assert!(second_endpoint.starts_with("http://127.0.0.1:"));
    failed(
        start(&first, &second),
        "instance_already_in_use_or_lock_unavailable",
    );
    #[cfg(unix)]
    {
        let alias = profile.path().join("first-alias");
        std::os::unix::fs::symlink(&first, &alias).unwrap();
        failed(
            start(&alias, &second),
            "instance_already_in_use_or_lock_unavailable",
        );
    }

    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    let old_id = instance_id(&client, &first_endpoint).await;
    assert_ne!(old_id, instance_id(&client, &second_endpoint).await);
    let old_token = fs::read_to_string(first.join("secrets/settings-token")).unwrap();
    assert_eq!(
        fs::read_to_string(first.join("secrets/instance-id")).unwrap(),
        old_id
    );
    let response = client
        .post(format!("{first_endpoint}/bots"))
        .bearer_auth(&old_token)
        .json(&json!({"name": "Old Bot"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::CREATED);
    assert_eq!(
        client
            .get(format!("{second_endpoint}/bots"))
            .bearer_auth(&old_token)
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    left.kill().await.unwrap();
    right.kill().await.unwrap();

    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    #[cfg(unix)]
    let wal_sidecar = first.join("data/metheus.sqlite3-wal");
    #[cfg(unix)]
    fs::write(&wal_sidecar, []).unwrap();
    #[cfg(unix)]
    let private_files = [
        first.join("data/metheus.sqlite3"),
        wal_sidecar,
        first.join("secrets/instance-id"),
    ];
    #[cfg(unix)]
    for file in &private_files {
        fs::set_permissions(file, fs::Permissions::from_mode(0o644)).unwrap();
    }
    let (mut restarted, endpoint) = listening(start(&first, &second)).await;
    assert_eq!(instance_id(&client, &endpoint).await, old_id);
    #[cfg(unix)]
    for file in private_files {
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600,
            "{}",
            file.display()
        );
    }
    restarted.kill().await.unwrap();

    fs::rename(&first, profile.path().join("old")).unwrap();
    assert!(init(&first, &second).status.success());
    fs::write(first.join("config.toml"), "listen_port = 0\n").unwrap();
    let (mut replacement, endpoint) = listening(start(&first, &second)).await;
    let new_token = fs::read_to_string(first.join("secrets/settings-token")).unwrap();
    assert_ne!(new_token, old_token);
    assert_ne!(instance_id(&client, &endpoint).await, old_id);
    assert_eq!(
        client
            .get(format!("{endpoint}/bots"))
            .bearer_auth(new_token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap(),
        json!([])
    );
    replacement.kill().await.unwrap();
}

#[test]
fn ordinary_start_rejects_incomplete_instances_and_invalid_ids() {
    let profile = tempfile::tempdir().unwrap();
    let cwd = profile.path();
    let root = cwd.join("instance");
    fs::create_dir(&root).unwrap();
    failed(
        start(&root, cwd),
        "instance_data_directory_missing_or_invalid",
    );
    assert!(fs::read_dir(&root).unwrap().next().is_none());
    assert!(init(&root, cwd).status.success());
    let config_path = root.join("config.toml");
    let config = fs::read(&config_path).unwrap();
    fs::write(&config_path, "layout_version = 2\n").unwrap();
    failed(start(&root, cwd), "unsupported_instance_layout_version");
    fs::write(&config_path, &config).unwrap();

    let id_path = root.join("secrets/instance-id");
    for invalid in [b"invalid UUID".as_slice(), b"\xff", b""] {
        fs::write(&id_path, invalid).unwrap();
        failed(start(&root, cwd), "instance_id_invalid");
        assert_eq!(fs::read(&id_path).unwrap(), invalid);
    }
    fs::remove_file(id_path).unwrap();
    failed(start(&root, cwd), "instance_id_invalid");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn resolves_the_same_account_root_across_working_directories_and_supports_headless_override()
{
    let profile = tempfile::tempdir().unwrap();
    let cwd = profile.path();
    let other = cwd.join("other-cwd");
    let data_base = cwd.join("local-data");
    fs::create_dir(&other).unwrap();
    let first = daemon(cwd)
        .env("XDG_DATA_HOME", &data_base)
        .arg("--init")
        .output()
        .unwrap();
    assert!(first.status.success());
    let root = data_base.join("metheus/daemon/default");
    let (socket, port) = {
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = socket.local_addr().unwrap().port();
        (socket, port)
    };
    fs::write(root.join("config.toml"), format!("listen_port = {port}\n")).unwrap();
    drop(socket);
    let mut command = daemon(&other);
    command.env("XDG_DATA_HOME", &data_base);
    let (mut instance, endpoint) = listening(command).await;
    assert_eq!(endpoint, format!("http://127.0.0.1:{port}"));
    instance.kill().await.unwrap();
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();

    let fallback = cwd.join("account-home");
    let fallback_init = daemon(&other)
        .env("XDG_DATA_HOME", "relative-xdg")
        .env("HOME", &fallback)
        .arg("--init")
        .output()
        .unwrap();
    assert!(fallback_init.status.success());
    assert!(
        fallback
            .join(".local/share/metheus/daemon/default/config.toml")
            .is_file()
    );

    let headless = |mut command: Command| {
        command
            .env("XDG_DATA_HOME", "relative-xdg")
            .env("HOME", "relative-home");
        command
    };
    failed(
        headless(daemon(cwd)),
        "account_data_directory_unavailable_supply_instance_root",
    );
    let (mut explicit, selected) = listening(headless(start(&root, &other))).await;
    assert_eq!(selected, endpoint);
    assert!(!instance_id(&client, &selected).await.is_empty());
    assert!(!other.join("metheus.sqlite3").exists());
    explicit.kill().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn external_workspace_is_resolved_before_start_and_must_be_disjoint() {
    use std::os::unix::fs::PermissionsExt;

    let profile = tempfile::tempdir().unwrap();
    let cwd = profile.path();
    let root = cwd.join("instance");
    assert!(init(&root, cwd).status.success());
    let workspace_link = cwd.join("alias");
    std::os::unix::fs::symlink(root.join("workspace"), &workspace_link).unwrap();
    let configure = |workspace: &Path| {
        fs::write(
            root.join("config.toml"),
            format!(
                "listen_port = 0\nworkspace = {}\n",
                serde_json::to_string(workspace).unwrap()
            ),
        )
        .unwrap();
    };
    configure(&workspace_link);
    failed(
        start(&root, cwd),
        "external_workspace_must_be_disjoint_from_instance_root",
    );
    configure(cwd);
    failed(
        start(&root, cwd),
        "external_workspace_must_be_disjoint_from_instance_root",
    );
    let parent = cwd.join("traverse-only");
    fs::create_dir(&parent).unwrap();
    let workspace = parent.join("external-workspace");
    fs::create_dir(&workspace).unwrap();
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o100)).unwrap();
    configure(&workspace);
    let (mut daemon, _) = listening(start(&root, cwd)).await;
    daemon.kill().await.unwrap();
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
}
