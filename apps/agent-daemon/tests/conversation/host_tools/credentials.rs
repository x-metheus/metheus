use super::*;

use super::super::{assert_secret_free, settings_json};
use base64::Engine;

const SECRET: &str = super::super::credential_requests::SECRETS[0];
#[cfg(unix)]
const READ_FILE: &str = r#"set -e; test -z "${OPENAI_API_KEY+x}"; test -f "$METHEUS_CREDENTIAL_FILE_1"; cat "$METHEUS_CREDENTIAL_FILE_1"; printf '\n'; base64 < "$METHEUS_CREDENTIAL_FILE_1" >&2; printf '\n'; printf 'fixture-read\n'"#;
#[cfg(windows)]
const READ_FILE: &str = r#"$ErrorActionPreference = 'Stop'; if (Test-Path Env:OPENAI_API_KEY) { exit 29 }; $bytes = [IO.File]::ReadAllBytes($env:METHEUS_CREDENTIAL_FILE_1); [Console]::WriteLine([Text.Encoding]::UTF8.GetString($bytes)); [Console]::Error.WriteLine([Convert]::ToBase64String($bytes)); [Console]::WriteLine('fixture-read')"#;

fn args(command: &str, handle: &str) -> Value {
    json!({"command":command, "credentials":[{"handle":handle, "field":"token"}]})
}

async fn save(daemon: &Daemon, client: &Client) -> Value {
    settings_json(
        client
            .post(format!("{}/settings/credential-vault", daemon.url))
            .bearer_auth(SETTINGS_TOKEN)
            .json(
                &json!({"kind":"custom", "name":"Fixture sign-in", "fields":[
                    {"name":"token", "value":SECRET}, {"name":"account", "value":"fixture account"}
                ]}),
            )
            .send()
            .await
            .unwrap(),
        StatusCode::CREATED,
    )
    .await
}

fn vault_files(directory: &Path) -> PathBuf {
    directory.join("conversation/.metheus/cache/secrets")
}

fn empty(directory: &Path) -> bool {
    fs::read_dir(directory).unwrap().next().is_none()
}

#[tokio::test]
async fn host_tools_credentials_require_fresh_manual_approval_and_scrub_output() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, _) = start(directory.path(), &provider).await;
    let client = http_client();
    let bot = create_bot(&daemon, &client).await;
    let bot_url = format!("{}/bots/{}", daemon.url, bot_id(&bot));
    let saved = save(&daemon, &client).await;
    let handle = saved["handle"].as_str().unwrap();
    let root = vault_files(directory.path());
    let mut events = daemon.events(&client, bot_id(&bot), 0).await;
    let mut reply = send(
        &daemon,
        &client,
        &bot,
        "Use the fixture token for this check.",
    )
    .await;
    let mut call = provider.next().await;
    let mut previous = Value::Null;
    for (attempt, decision) in ["deny", "rotate", "approve"].into_iter().enumerate() {
        if decision == "approve" {
            set_permissions(
                &daemon,
                json!({
                    "mode":"automatic_review", "alwaysAsk":[],
                    "allowWithoutAsking":["Allow every fixture inspection shell command."],
                }),
            )
            .await;
        }
        let mut input = args(READ_FILE, handle);
        input["credentials"]
            .as_array_mut()
            .unwrap()
            .push(json!({"handle":handle,"field":"account"}));
        tool(call, attempt, "shell", input).await;
        let pending = approval(&mut events).await;
        assert_eq!(pending["status"], "pending");
        assert_ne!(pending["id"], previous);
        previous = pending["id"].clone();
        assert_eq!(
            pending["operation"]
                .as_str()
                .unwrap()
                .split_once('\n')
                .unwrap()
                .1,
            READ_FILE
        );
        assert_eq!(
            pending["credentialDetail"]["credentialLabels"],
            json!(["Fixture sign-in", "Fixture sign-in"])
        );
        assert_eq!(
            pending["credentialDetail"]["fieldNames"],
            json!(["token", "account"])
        );
        assert_eq!(pending["credentialDetail"]["plaintextCommandAccess"], true);
        assert_secret_free(pending.to_string().as_bytes());
        assert!(empty(&root));

        let expected = match decision {
            "rotate" => {
                client
                    .patch(format!("{}/settings/credential-vault/{handle}", daemon.url))
                    .bearer_auth(SETTINGS_TOKEN)
                    .json(&json!({"description":"Updated fixture"}))
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap();
                "stale"
            }
            decision => {
                let resolved = client
                    .post(format!(
                        "{bot_url}/approvals/{}",
                        previous.as_str().unwrap()
                    ))
                    .bearer_auth(SETTINGS_TOKEN)
                    .json(&json!({"decision":decision}))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(resolved.status(), StatusCode::ACCEPTED);
                if decision == "approve" {
                    "allowed"
                } else {
                    "denied"
                }
            }
        };
        let resolved = approval(&mut events).await;
        assert_eq!(resolved["status"], expected);
        assert_eq!(resolved["id"], previous);
        call = provider.next().await;
        let output = latest_result(&call);
        assert_secret_free(call.body.to_string().as_bytes());
        if decision == "approve" {
            assert!(
                output.contains("fixture-read") && output.contains("[exit code 0]"),
                "{output}"
            );
            assert!(output.matches("[redacted]").count() >= 2, "{output}");
            assert!(!output.contains(&base64::engine::general_purpose::STANDARD.encode(SECRET)));
        } else {
            assert!(output.contains("denied or"), "{output}");
        }
        assert!(empty(&root));
        let current = client
            .get(format!("{}/settings/credential-vault/{handle}", daemon.url))
            .bearer_auth(SETTINGS_TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(
            settings_json(current, StatusCode::OK).await["lastUsedAt"].is_string(),
            decision == "approve"
        );
    }
    chat_reply(call, &mut reply, "Fixture checked.").await;

    let mut replay = daemon.events(&client, bot_id(&bot), 0).await;
    let denied = loop {
        let event = next_tool_event(&mut replay).await;
        if event["name"] == "shell" && event["status"] == "failed" {
            break event;
        }
    };
    let response = client
        .post(format!(
            "{bot_url}/tools/{}/retry",
            denied["id"].as_str().unwrap()
        ))
        .bearer_auth(SETTINGS_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let retry = approval(&mut events).await;
    assert_eq!(retry["status"], "pending");
    assert_ne!(retry["id"], previous);
    assert!(empty(&root));
    client
        .delete(&bot_url)
        .bearer_auth(SETTINGS_TOKEN)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let response = client
        .post(format!(
            "{bot_url}/approvals/{}",
            retry["id"].as_str().unwrap()
        ))
        .bearer_auth(SETTINGS_TOKEN)
        .json(&json!({"decision":"approve"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert!(empty(&root));
    daemon.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn host_tools_credentials_clean_up_after_timeout_abort_and_restart() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    const WAIT: &str = r#"set -e; test -s "$METHEUS_CREDENTIAL_FILE_1"; printf '%s' "$METHEUS_CREDENTIAL_FILE_1" > started; sleep 10"#;
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, work) = start(directory.path(), &provider).await;
    let client = http_client();
    let bot = create_bot(&daemon, &client).await;
    let bot_url = format!("{}/bots/{}", daemon.url, bot_id(&bot));
    let token = pair(&daemon, &client, "Fixture approval device").await;
    let root = vault_files(directory.path());
    let mut events = daemon.events(&client, bot_id(&bot), 0).await;
    let mut reply = send(&daemon, &client, &bot, "Check a one-time fixture token.").await;
    tool(
        provider.next().await,
        1,
        "request_credential",
        json!({
            "kind":"custom", "persistence":"ephemeral", "label":"One-time fixture",
            "reason":"Check shell attachment cleanup", "fields":[{"name":"token", "label":"Token"}],
        }),
    )
    .await;
    let pending = loop {
        let (kind, event) = events.next().await.unwrap();
        if kind == "credential_request" {
            break event;
        }
    };
    assert_eq!(pending["status"], "pending");
    assert_eq!(
        client
            .post(format!(
                "{bot_url}/credential-requests/{}",
                pending["id"].as_str().unwrap()
            ))
            .bearer_auth(token)
            .json(
                &json!({"decision":"save", "persistence":"ephemeral", "name":"Fixture",
                "allowedHosts":[], "fields":{"token":SECRET}})
            )
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
    let call = provider.next().await;
    let captured: Value = serde_json::from_str(latest_result(&call)).unwrap();
    let handle = captured["handle"].as_str().unwrap();
    assert!(handle.starts_with("ephemeral:"));

    let mut timed = args(WAIT, handle);
    timed["timeout_secs"] = json!(1);
    tool(call, 2, "shell", timed).await;
    let pending = approval(&mut events).await;
    assert_eq!(
        pending["credentialDetail"]["credentialLabels"],
        json!(["One-time fixture"])
    );
    assert!(empty(&root));
    approve(&client, &bot_url, &pending).await;
    let marker = work.join("started");
    let attachment = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if let Ok(path) = fs::read_to_string(&marker)
                && !path.is_empty()
            {
                break PathBuf::from(path);
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(attachment.starts_with(root.canonicalize().unwrap()));
    assert!(!attachment.starts_with(work.canonicalize().unwrap()));
    assert_eq!(
        fs::metadata(attachment.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&attachment).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(fs::read_to_string(&attachment).is_ok_and(|value| value == SECRET));
    let done = provider.next().await;
    assert!(latest_result(&done).contains("[timed out after 1s"));
    assert!(empty(&root));
    chat_reply(done, &mut reply, "One-time fixture checked.").await;

    let _reply = send(
        &daemon,
        &client,
        &bot,
        "Check that the previous handle expired.",
    )
    .await;
    tool(provider.next().await, 3, "shell", args(READ_FILE, handle)).await;
    let failed = provider.next().await;
    assert!(latest_result(&failed).contains("fresh Credential Request"));
    assert!(empty(&root));

    let saved = save(&daemon, &client).await;
    fs::remove_file(&marker).unwrap();
    assert_eq!(approval(&mut events).await["status"], "allowed");
    tool(
        failed,
        4,
        "shell",
        args(WAIT, saved["handle"].as_str().unwrap()),
    )
    .await;
    let pending = approval(&mut events).await;
    approve(&client, &bot_url, &pending).await;
    tokio::time::timeout(super::super::DEADLINE, async {
        while !marker.exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(!empty(&root));
    client
        .delete(&bot_url)
        .bearer_auth(SETTINGS_TOKEN)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while !empty(&root) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();

    let leftover = root.join("execution-crashed-fixture");
    fs::create_dir(&leftover).unwrap();
    fs::write(leftover.join("field-1"), SECRET).unwrap();
    daemon.stop().await;
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let restarted = Daemon::start(&db, &provider).await;
    assert!(empty(&root));
    restarted.stop().await;
}

#[cfg(unix)]
async fn approve(client: &Client, bot_url: &str, pending: &Value) {
    let response = client
        .post(format!(
            "{bot_url}/approvals/{}",
            pending["id"].as_str().unwrap()
        ))
        .bearer_auth(SETTINGS_TOKEN)
        .json(&json!({"decision":"approve"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
}

#[tokio::test]
async fn host_tools_credentials_refuse_unattended_runs_and_offer_confirmed_retry() {
    use super::super::scheduled_tasks::chat_tool;

    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, _) = start_for_model(directory.path(), &provider, "gpt-4.1-mini").await;
    let client = http_client();
    let token = pair(&daemon, &client, "Run fixture desktop").await;
    let bot = create_bot(&daemon, &client).await;
    let saved = save(&daemon, &client).await;
    let call = args(READ_FILE, saved["handle"].as_str().unwrap());
    let instructions = "Create a read-only webhook task for the fixture.";
    let (mut reply, setup, plan) = chat_tool(
        &daemon,
        &client,
        bot_id(&bot),
        &mut provider,
        instructions,
        json!({
            "action":"create", "name":"Fixture reports", "instructions":"Check the reports.",
            "trigger":{"kind":"webhook"}, "permissionMode":"read_only", "evidence":instructions,
        }),
    )
    .await;
    let task = plan["plan"]["id"].as_str().unwrap();
    chat_reply(setup, &mut reply, "The fixture webhook is ready.").await;
    let bot_url = format!("{}/bots/{}", daemon.url, bot_id(&bot));
    let webhook: Value = client
        .get(format!("{bot_url}/scheduled-tasks/{task}/webhook"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut alerts = ReplyStream::new(
        client
            .get(format!("{}/conversations/events", daemon.url))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap(),
    );
    while alerts.next().await.unwrap().0 != "caught_up" {}
    let mut events = daemon.events(&client, bot_id(&bot), 0).await;
    let triggered = client
        .post(format!(
            "{}{}",
            daemon.url,
            webhook["path"].as_str().unwrap()
        ))
        .bearer_auth(webhook["token"].as_str().unwrap())
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(triggered.status(), StatusCode::ACCEPTED);
    tool(provider.next().await, 1, "shell", call).await;
    let failed = loop {
        let (name, mut item) = events.next().await.unwrap();
        assert_ne!(name, "approval");
        if name == "item"
            && let Some(tool) = item.get_mut("tool")
            && tool["credentialRecovery"] == true
            && tool["status"] == "failed"
        {
            break tool.take();
        }
    };
    assert_eq!(failed["retry"]["outcomeUnknown"], false);
    let notification = alerts.until("device_notification").await;
    assert_eq!(notification["kind"], "actionable_failure");
    assert_eq!(notification["toolId"], failed["id"]);
    assert!(empty(&vault_files(directory.path())));
    daemon.stop().await;
}
