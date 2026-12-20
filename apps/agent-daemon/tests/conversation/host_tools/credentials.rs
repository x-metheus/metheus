use super::*;

use super::super::{assert_secret_free, settings_json};
use base64::Engine;

const SECRET: &str = super::super::credential_requests::SECRETS[0];
#[cfg(unix)]
const READ_FILE: &str = r#"set -e; test -f "$METHEUS_CREDENTIAL_FILE_1"; cat "$METHEUS_CREDENTIAL_FILE_1"; printf '\n'; base64 < "$METHEUS_CREDENTIAL_FILE_1" >&2; printf '\n'; printf 'fixture-read\n'"#;
#[cfg(windows)]
const READ_FILE: &str = r#"$ErrorActionPreference = 'Stop'; $bytes = [IO.File]::ReadAllBytes($env:METHEUS_CREDENTIAL_FILE_1); [Console]::WriteLine([Text.Encoding]::UTF8.GetString($bytes)); [Console]::Error.WriteLine([Convert]::ToBase64String($bytes)); [Console]::WriteLine('fixture-read')"#;

fn args(command: &str, handle: &str) -> Value {
    json!({"target":"bot_computer", "command":command, "credentials":[{"handle":handle, "field":"token"}]})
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
async fn delegated_host_shell_uses_the_default_and_caps_long_credentialed_commands() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, work) = start(directory.path(), &provider).await;
    let client = http_client();
    let bot = create_bot(&daemon, &client).await;
    let id = bot_id(&bot);
    let saved = save(&daemon, &client).await;
    let handle = saved["handle"].as_str().unwrap();
    let mut events = daemon.events(&client, id, 0).await;
    let prompt = "Run the long workspace check with the fixture token.";
    let mut reply = send(&daemon, &client, &bot, prompt).await;
    let first = provider.next().await;
    assert!(
        first.body["messages"][0]
            .to_string()
            .contains("Delegate long-running host shell commands to a Subagent")
    );
    tool(
        first,
        1,
        "task",
        json!({"description":"Workspace check", "prompt":prompt, "tools":["shell"]}),
    )
    .await;
    let (root, child) = provider.delegated_calls(prompt).await;
    let wait = json!({"agent":root.started_agent()});
    tool(root, 2, "wait", wait).await;
    tool(
        child,
        1,
        "shell",
        json!({"target":"bot_computer", "command":APPEND_FIXTURE, "timeout_secs":7200}),
    )
    .await;
    let mut call = provider.next().await;
    assert_eq!(fs::read_to_string(work.join("report.txt")).unwrap(), "x");
    assert_shell_card(&approval(&mut events).await, APPEND_FIXTURE, 7200);
    for (index, (requested, expected)) in [(None, 600), (Some(7201), 7200)].into_iter().enumerate()
    {
        let mut input = args(READ_FILE, handle);
        if let Some(seconds) = requested {
            input["timeout_secs"] = json!(seconds);
        }
        tool(call, index + 2, "shell", input).await;
        let pending = approval(&mut events).await;
        assert_shell_card(&pending, READ_FILE, expected);
        approve(&client, &format!("{}/bots/{id}", daemon.url), &pending).await;
        assert_eq!(approval(&mut events).await["status"], "allowed");
        call = provider.next().await;
        assert!(latest_result(&call).contains("fixture-read"));
    }
    call.text("Checks passed.").await;
    chat_reply(provider.next().await, &mut reply, "Workspace checked.").await;
    daemon.stop().await;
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
    let call = provider.next().await;
    let call = load_native(&mut provider, call, "shell").await;
    let mut long = args(READ_FILE, handle);
    long["timeout_secs"] = json!(601);
    tool(call, 0, "shell", long).await;
    let mut call = tokio::select! {
        call = provider.next() => call,
        _ = approval(&mut events) => panic!("over-limit command reached credential approval"),
    };
    assert!(latest_result(&call).contains("Subagent"));
    assert!(empty(&root));
    let mut previous = Value::Null;
    let command = require_filtered_environment(READ_FILE);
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
        let mut input = args(&command, handle);
        input["credentials"]
            .as_array_mut()
            .unwrap()
            .push(json!({"handle":handle,"field":"account"}));
        tool(call, attempt + 1, "shell", input).await;
        let pending = approval(&mut events).await;
        assert_eq!(pending["status"], "pending");
        assert_ne!(pending["id"], previous);
        previous = pending["id"].clone();
        assert_shell_card(&pending, &command, 600);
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
            assert!(output.contains("fixture-read"), "{output}");
            assert_eq!(output.lines().last(), Some("[exit code 0]"));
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

    let _repeat = send(&daemon, &client, &bot, "Run the fixture check again.").await;
    tool(provider.next().await, 1, "shell", args(READ_FILE, handle)).await;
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
    assert_shell_card(&pending, WAIT, 1);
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

#[tokio::test]
async fn credential_shell_retry_preserves_order_and_recognizes_the_decoded_timeout() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let model = "gpt-4.1-mini";
    let (daemon, _) = start_for_model(directory.path(), &provider, model).await;
    let client = http_client();
    let bot = create_bot(&daemon, &client).await;
    let id = bot_id(&bot);
    let saved = save(&daemon, &client).await;
    let handle = saved["handle"].as_str().unwrap();
    let mut input = args("echo checked", handle);
    input["credentials"]
        .as_array_mut()
        .unwrap()
        .push(json!({"handle":handle,"field":"account"}));
    input["timeout_secs"] = json!(600.0);
    let mut events = daemon.events(&client, id, 0).await;
    let reply = send(&daemon, &client, &bot, "Check the attached fields.").await;
    tool(provider.next().await, 1, "shell", input.clone()).await;
    let pending = approval(&mut events).await;
    approve(&client, &format!("{}/bots/{id}", daemon.url), &pending).await;
    let held = provider.next().await;
    assert!(latest_result(&held).contains("[exit code 0]"));
    let message = daemon.read(&client, id).await["messages"][0]["id"]
        .as_i64()
        .unwrap();
    daemon.stop().await;
    drop((held, reply, events));

    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let daemon = Daemon::start_with_model(&db, &provider, model).await;
    let bot_url = format!("{}/bots/{id}", daemon.url);
    let mut events = daemon.events(&client, id, 0).await;
    let retry = client
        .post(format!("{bot_url}/work/{message}/retry"))
        .send()
        .await
        .unwrap();
    assert_eq!(retry.status(), StatusCode::ACCEPTED);
    input["timeout_secs"] = json!(600);
    input["cwd"] = json!("./");
    // Omission has the same execution limit, but a distinct recovery fingerprint.
    let mut omitted = input.clone();
    omitted.as_object_mut().unwrap().remove("timeout_secs");
    let mut reversed = input.clone();
    reversed["credentials"].as_array_mut().unwrap().reverse();
    for (index, (args, repeated, fields)) in [
        (omitted, false, ["token", "account"]),
        (reversed, false, ["account", "token"]),
        (input, true, ["token", "account"]),
    ]
    .into_iter()
    .enumerate()
    {
        tool(provider.next().await, index + 2, "shell", args).await;
        let pending = loop {
            let item = events.until("item").await;
            if item["approval"]["status"] == "pending" && item["approval"]["id"] != pending["id"] {
                break item["approval"].clone();
            }
        };
        assert_eq!(pending["outcomeUnknown"] == true, repeated);
        assert_eq!(pending["credentialDetail"]["fieldNames"], json!(fields));
        assert_secret_free(pending.to_string().as_bytes());
        let response = client
            .post(format!(
                "{bot_url}/approvals/{}",
                pending["id"].as_str().unwrap()
            ))
            .json(&json!({"decision":"deny"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
    }
    daemon.stop().await;
}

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
async fn host_tools_credentials_refuse_unattended_runs_and_surface_a_drawer_failure() {
    use super::super::scheduled_tasks::{chat_tool, wait_for_failures};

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
    let before = daemon.snapshot(&client, bot_id(&bot)).await;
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
    let run = provider.next().await;
    let run =
        crate::tool_discovery_search::external::unavailable(&mut provider, run, "shell").await;
    tool(run, 1, "shell", call).await;
    let notification = alerts.until("device_notification").await;
    assert_eq!(notification["kind"], "actionable_failure");
    assert_eq!(notification["destination"], "scheduled_tasks");
    assert!(notification.get("toolId").is_none());
    let failures = wait_for_failures(&daemon, &client, bot_id(&bot), 1).await;
    assert_eq!(failures[0]["task"], task);
    assert_eq!(failures[0]["settingsShortcut"], "credentials");
    assert_eq!(
        daemon.snapshot(&client, bot_id(&bot)).await["items"],
        before["items"]
    );
    assert!(empty(&vault_files(directory.path())));
    daemon.stop().await;
}
