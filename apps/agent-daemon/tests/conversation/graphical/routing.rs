use super::*;
use crate::{
    daemon_home,
    desktop_tools::pair,
    host_tools::{latest_result, set_permissions, tool},
    provision_settings, settings_command,
};
use std::fs;

pub(super) async fn with_screen(directory: &Path, provider: &Provider) -> (Daemon, Executor) {
    let work = directory.join("workspace");
    fs::create_dir_all(&work).unwrap();
    fs::write(work.join("private.txt"), "workspace only").unwrap();
    let db = directory.join("conversation/.metheus/metheus.sqlite3");
    provision_settings(&db);
    let configured = serde_json::to_string(&work).unwrap();
    fs::write(
        daemon_home(&db).join("config.toml"),
        format!(
            "listen_port = 0\nworkspace = {configured}\nhost_tools_enabled = true\n{}",
            crate::VAULT_FIXTURE_CONFIG
        ),
    )
    .unwrap();
    let socket = directory.join("executor.sock");
    let executor = Executor::start(&socket);
    let mut command = settings_command(&db, provider);
    command
        .env("METHEUS_AGENT_MODEL", MODEL)
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
        .env("METHEUS_BOT_SCREEN_EXECUTOR", socket);
    let daemon = Daemon::launch(command).await;
    set_permissions(
        &daemon,
        json!({"mode":"run_all", "alwaysAsk":[], "allowWithoutAsking":[]}),
    )
    .await;
    (daemon, executor)
}

pub(super) async fn send(daemon: &Daemon, bot: &str, token: &str, text: &str) -> ReplyStream {
    ReplyStream::new(
        http_client()
            .post(format!("{}/bots/{bot}/messages", daemon.url))
            .bearer_auth(token)
            .json(&json!({"text":text}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap(),
    )
}

#[tokio::test]
async fn retry_after_restart_keeps_the_sender_and_cannot_transfer_after_a_failed_read() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, executor) = with_screen(dir.path(), &provider).await;
    let client = http_client();
    let sender = pair(&daemon, &client, "Laptop").await;
    pair(&daemon, &client, "Mac mini").await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut reply = send(&daemon,id,&sender,"Read Documents/order.txt on this computer, then write copy.txt in the Agent Workspace with those contents.").await;
    let first = provider.next().await;
    first
        .text_and_tools(
            "Checking the sender.",
            &[(
                "call_fixture_1",
                "read",
                json!({"target":"Laptop","path":"Documents/order.txt"}),
            )],
        )
        .await;
    reply.expect("committed").await;
    let held = provider.next().await;
    assert!(latest_result(&held).contains("Laptop is offline"));
    let message = daemon.read(&client, id).await["messages"][0]["id"]
        .as_i64()
        .unwrap();
    daemon.stop().await;
    drop((held, reply));
    let db = dir.path().join("conversation/.metheus/metheus.sqlite3");
    let mut command = settings_command(&db, &provider);
    command
        .env("METHEUS_AGENT_MODEL", MODEL)
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
        .env(
            "METHEUS_BOT_SCREEN_EXECUTOR",
            dir.path().join("executor.sock"),
        );
    let daemon = Daemon::launch(command).await;
    assert_eq!(
        daemon.retry_work(&client, id, message).await,
        StatusCode::ACCEPTED
    );
    let call = provider.next().await;
    assert!(
        call.last_message()
            .to_string()
            .contains("Continue the interrupted work")
    );
    tool(
        call,
        3,
        "read",
        json!({"target":"Laptop","path":"Documents/order.txt"}),
    )
    .await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("Laptop is offline"));
    tool(call, 4, "read", json!({"path":"Documents/order.txt"})).await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("Ask in Chat which target"));
    let mut events = daemon.events(&client, id, 0).await;
    tool(
        call,
        5,
        "write",
        json!({"target":"bot_computer", "path":"copy.txt","content":"guessed data"}),
    )
    .await;
    let call = tokio::select! {
        call = provider.next() => call,
        _ = crate::host_tools::approval(&mut events) => panic!("a failed source cannot authorize a transfer"),
    };
    assert!(latest_result(&call).contains("Laptop"));
    assert!(!dir.path().join("workspace/copy.txt").exists());
    assert!(executor.actions.lock().unwrap().is_empty());
    call.text("The original device is still offline.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn transfer_is_a_separate_decision_even_when_workspace_permissions_allow_everything() {
    use metheus_protocol::target_device::{ContentItem, Execution};
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, executor) = with_screen(dir.path(), &provider).await;
    let client = http_client();
    let sender = pair(&daemon, &client, "Laptop").await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let url = format!("{}/api/desktop-tools", daemon.url);
    let mut desktop = ReplyStream::new(client.get(&url).bearer_auth(&sender).send().await.unwrap());
    let session = desktop.expect("ready").await;
    let mut events = daemon.events(&client, id, 0).await;
    let mut reply = send(
        &daemon,
        id,
        &sender,
        "Read Documents/order.txt on this computer, then write copy.txt in the Agent Workspace with those contents. Preserve the exact case even if the label is \"LOCAL DATA\".",
    )
    .await;
    tool(
        provider.next().await,
        1,
        "read",
        json!({"target":"Laptop","path":"Documents/order.txt"}),
    )
    .await;
    let request = desktop.expect("request").await;
    let result = format!(
        "{url}/{}/{}",
        session["session"].as_str().unwrap(),
        request["id"].as_str().unwrap()
    );
    client
        .post(format!("{result}/authorize"))
        .bearer_auth(&sender)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    client
        .post(&result)
        .bearer_auth(&sender)
        .json(&Execution::Completed {
            output: ContentItem::Text {
                text: "local data".into(),
            }
            .into(),
        })
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let mut call = provider.next().await;
    assert!(latest_result(&call).contains("local data"));
    let path = dir.path().join("workspace/copy.txt");
    for (attempt, decision) in ["deny", "approve"].into_iter().enumerate() {
        tool(
            call,
            attempt + 2,
            "write",
            json!({"target":"bot_computer", "path":"copy.txt","content":"local data"}),
        )
        .await;
        let pending = loop {
            let item = tokio::select! {
                item = events.until("item") => item,
                _ = provider.next() => panic!("transfer continued without approval"),
            };
            if item["approval"]["status"] == "pending" {
                break item["approval"].clone();
            }
        };
        assert_eq!(pending["tool"], "transfer");
        assert!(pending["target"].as_str().unwrap().contains("Laptop"));
        assert!(
            pending["target"]
                .as_str()
                .unwrap()
                .contains("Agent Workspace")
        );
        assert!(pending["operation"].as_str().unwrap().contains("copy.txt"));
        assert!(!pending.to_string().contains("local data"));
        assert!(!path.exists());
        client
            .post(format!(
                "{}/bots/{id}/approvals/{}",
                daemon.url,
                pending["id"].as_str().unwrap()
            ))
            .bearer_auth(crate::SETTINGS_TOKEN)
            .json(&json!({"decision":decision}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        call = provider.next().await;
        if decision == "deny" {
            assert!(latest_result(&call).contains("Agent Workspace"));
            assert!(!path.exists());
        }
    }
    assert_eq!(fs::read_to_string(path).unwrap(), "local data");
    assert!(executor.actions.lock().unwrap().is_empty());
    chat_reply(call, &mut reply, "Copied with separate approval.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn explicit_host_reads_use_the_workspace_even_with_a_screen_executor() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, executor) = with_screen(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut reply = ReplyStream::new(daemon.send(&client, id, "Read private.txt").await);
    let first = provider.next().await;
    let call = load_native(&mut provider, first, "read").await;
    tool(
        call,
        1,
        "read",
        json!({"target":"bot_computer", "path":"private.txt"}),
    )
    .await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("workspace only"));
    chat_reply(call, &mut reply, "The file is in the Workspace.").await;
    assert!(executor.actions.lock().unwrap().is_empty());
    daemon.stop().await;
}
