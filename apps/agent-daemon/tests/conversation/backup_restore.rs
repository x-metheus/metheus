use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use chrono::Utc;
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::time::{Duration, timeout};

use super::super::unauthenticated_client;
use super::{
    DEADLINE, Daemon, MODEL, OPENAI_KEY, Provider, SETTINGS_TOKEN, bot_id, chat_reply, chat_tool,
    create, http_client, occurrence, plans, provision_settings, put_settings, reply,
    scheduled_result, settings, settings_json, transcript,
};

async fn recipe<const N: usize>(heading: &str, paths: [(&str, &Path); N]) {
    let guide = include_str!("../../README.md");
    let (_, section) = guide.split_once(heading).expect("workflow section exists");
    let (_, code) = section
        .split_once("```sh\n")
        .expect("section has a shell recipe");
    let (code, _) = code.split_once("\n```").expect("shell recipe ends");
    let output = timeout(
        DEADLINE,
        Command::new("sh")
            .args(["-c", code])
            .envs(paths)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("offline recipe finishes")
    .expect("run offline recipe");
    assert!(
        output.status.success(),
        "{heading}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
#[ignore = "operator workflow requires the POSIX shell, sqlite3 and openssl"]
async fn offline_backup_restores_only_one_active_deployment() {
    const CONFIG: &str = "layout_version = 1\nlisten_port = 0\n";
    const REQUEST: &str = "Schedule a parcel check in six seconds in Etc/UTC.";
    const ACK: &str = "Parcel check scheduled.";
    const REPORT: &str = "The parcel arrived at the depot.";
    const CACHE: &str = "cache/disposable-fixture";
    const LOG: &str = "logs/agent-daemon.log";
    const FILE: &str = "nested/parcel.txt";
    const CONTENT: &str = "Parcel manifest\n";

    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source instance");
    let backup = directory.path().join("offline backup");
    let retired = directory.path().join("retired instance");
    let restored = directory.path().join("restored instance");
    let workspace = directory.path().join("external workspace");
    let source_db = source.join("data/metheus.sqlite3");
    let restored_db = restored.join("data/metheus.sqlite3");
    provision_settings(&source_db);
    rusqlite::Connection::open(&source_db)
        .unwrap()
        .pragma_update(None, "journal_mode", "WAL")
        .unwrap();
    let source_config = format!("{CONFIG}workspace = {workspace:?}\n");
    fs::write(source.join("config.toml"), &source_config).unwrap();
    fs::create_dir_all(workspace.join("nested")).unwrap();
    fs::write(workspace.join(FILE), CONTENT).unwrap();
    fs::create_dir_all(source.join("cache")).unwrap();
    fs::write(source.join(CACHE), "rebuildable").unwrap();

    let client = http_client();
    let mut source_provider = Provider::start().await;
    let mut source_command = Daemon::command(&source_db, &source_provider);
    source_command.arg("--file-logs");
    let source_daemon = Daemon::launch(source_command).await;
    put_settings(
        &client,
        &source_daemon,
        json!({"provider": "openai", "model": MODEL, "apiKey": OPENAI_KEY}),
        StatusCode::OK,
    )
    .await;
    let original_settings = settings(&client, &source_daemon).await;
    let source_url = source_daemon.url.clone();
    let original_id = instance_id(&source_daemon).await;
    let bot = source_daemon.create(&client).await;
    let id = bot_id(&bot);
    let (mut stream, call, created) = chat_tool(
        &source_daemon,
        &client,
        id,
        &mut source_provider,
        REQUEST,
        create(REQUEST, 6),
    )
    .await;
    assert_eq!(
        plans(&source_daemon, &client, id).await,
        vec![created["plan"].clone()]
    );
    chat_reply(call, &mut stream, ACK).await;
    let original_conversation = source_daemon.read(&client, id).await;
    assert_eq!(
        transcript(&original_conversation),
        [("user", REQUEST), ("assistant", ACK)]
    );
    let mut blocked_restart = Daemon::command(&source_db, &source_provider);
    source_daemon.stop().await;
    assert!(
        client
            .get(format!("{source_url}/health"))
            .send()
            .await
            .is_err()
    );
    assert!(source.join(LOG).is_file());
    assert!(
        source
            .join("data/metheus.sqlite3-wal")
            .metadata()
            .unwrap()
            .len()
            > 32
    );

    recipe(
        "### Snapshot the stopped instance",
        [
            ("source_root", source.as_path()),
            ("source_workspace", workspace.as_path()),
            ("backup_root", backup.as_path()),
        ],
    )
    .await;
    assert_eq!(
        fs::read_to_string(backup.join("config.toml")).unwrap(),
        source_config
    );
    assert!(!backup.join("cache").exists());
    assert!(!backup.join("logs").exists());
    recipe(
        "### Stage the restore",
        [
            ("backup_root", backup.as_path()),
            ("restore_root", restored.as_path()),
        ],
    )
    .await;
    for root in [&backup, &restored] {
        assert_eq!(
            fs::metadata(root).unwrap().permissions().mode() & 0o777,
            0o700
        );
        for file in ["secrets/instance-id", "data/metheus.sqlite3"] {
            assert_eq!(
                fs::metadata(root.join(file)).unwrap().permissions().mode() & 0o777,
                0o600,
                "{file}"
            );
        }
    }
    fs::write(
        restored.join("config.toml"),
        format!("{CONFIG}workspace = \"workspace\"\n"),
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(restored.join("workspace").join(FILE)).unwrap(),
        CONTENT
    );
    assert!(!restored.join("cache").exists());
    assert!(!restored.join("logs").exists());
    recipe(
        "### Activate the restored deployment",
        [
            ("source_root", source.as_path()),
            ("retired_root", retired.as_path()),
        ],
    )
    .await;
    let blocked = timeout(DEADLINE, blocked_restart.output())
        .await
        .unwrap()
        .unwrap();
    assert!(!blocked.status.success() && blocked.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&blocked.stderr)
            .contains("instance_data_directory_missing_or_invalid")
    );

    let mut restore_provider = Provider::start().await;
    let mut restore_command = Daemon::command(&restored_db, &restore_provider);
    restore_command.arg("--file-logs");
    let daemon = Daemon::launch(restore_command).await;
    assert!(Utc::now().timestamp_millis() < occurrence(&created["plan"]));
    assert_eq!(instance_id(&daemon).await, original_id);
    assert_eq!(daemon.read(&client, id).await, original_conversation);
    assert_eq!(settings(&client, &daemon).await, original_settings);
    assert_eq!(
        plans(&daemon, &client, id).await,
        vec![created["plan"].clone()]
    );

    let run = restore_provider.next().await;
    assert!(
        run.last_message()
            .to_string()
            .contains("Look up the parcel status.")
    );
    assert_eq!(run.body["model"], MODEL);
    assert_eq!(run.headers["authorization"], format!("Bearer {OPENAI_KEY}"));
    let mut events = daemon.events(&client, id, 0).await;
    reply(run, REPORT).await;
    let report = scheduled_result(&mut events).await;
    assert_eq!(
        report["text"],
        format!("Scheduled task **Parcel check**\n\n{REPORT}")
    );
    assert!(plans(&daemon, &client, id).await.is_empty());
    let restored_conversation = daemon.read(&client, id).await;
    assert_eq!(
        transcript(&restored_conversation)
            .iter()
            .filter(|(_, text)| text.contains(REPORT))
            .count(),
        1
    );

    fs::create_dir_all(restored.join("cache")).unwrap();
    fs::write(restored.join(CACHE), "rebuildable").unwrap();
    daemon.stop().await;
    assert!(restored.join(LOG).is_file());
    recipe(
        "### Clear disposable data",
        [("restore_root", restored.as_path())],
    )
    .await;
    assert!(!restored.join("cache").exists());
    assert!(!restored.join("logs").exists());
    recipe(
        "#### Rotate the operator token",
        [("restore_root", restored.as_path())],
    )
    .await;
    let token = fs::read_to_string(restored.join("secrets/settings-token")).unwrap();
    let daemon = Daemon::launch(Daemon::command(&restored_db, &restore_provider)).await;
    assert_eq!(instance_id(&daemon).await, original_id);
    let endpoint = format!("{}/bots/{id}", daemon.url);
    assert_eq!(
        client.get(&endpoint).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_ne!(token.trim(), SETTINGS_TOKEN);
    let rotated_client = unauthenticated_client();
    let conversation: Value = rotated_client
        .get(&endpoint)
        .bearer_auth(token.trim())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(conversation, restored_conversation);
    let saved_settings = rotated_client
        .get(format!("{}/settings", daemon.url))
        .bearer_auth(token.trim())
        .send()
        .await
        .unwrap();
    assert_eq!(
        settings_json(saved_settings, StatusCode::OK).await,
        original_settings
    );
    assert_eq!(
        fs::read_to_string(restored.join("workspace").join(FILE)).unwrap(),
        CONTENT
    );
    assert!(
        timeout(Duration::from_millis(250), restore_provider.calls.recv())
            .await
            .is_err(),
        "restored deployment dispatched another Run"
    );
    assert!(
        source_provider.calls.try_recv().is_err(),
        "source deployment dispatched after stopping"
    );
    daemon.stop().await;
}

async fn instance_id(daemon: &Daemon) -> Value {
    let health: Value = unauthenticated_client()
        .get(format!("{}/health", daemon.url))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(health["instanceId"].is_string());
    health["instanceId"].clone()
}
