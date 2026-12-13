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
    first.text("Checking the sender.").await;
    tool(
        first,
        1,
        "desktop_read",
        json!({"device":"this computer","path":"Documents/order.txt"}),
    )
    .await;
    reply.expect("fragment").await;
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
        2,
        "desktop_read",
        json!({"device":"Mac mini","path":"Documents/order.txt"}),
    )
    .await;
    let call = provider.next().await;
    assert!(
        latest_result(&call).contains("Ask in Chat"),
        "{}",
        latest_result(&call)
    );
    tool(
        call,
        3,
        "desktop_read",
        json!({"device":"this computer","path":"Documents/order.txt"}),
    )
    .await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("Laptop is offline"));
    tool(call, 4, "read", json!({"path":"Documents/order.txt"})).await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("requested desktop"));
    let mut events = daemon.events(&client, id, 0).await;
    tool(
        call,
        5,
        "write",
        json!({"path":"copy.txt","content":"guessed data"}),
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
    call.finish().await;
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
        0,
        "write",
        json!({"path":"copy.txt","content":"guessed"}),
    )
    .await;
    let premature = provider.next().await;
    assert!(latest_result(&premature).contains("source"));
    assert!(!dir.path().join("workspace/copy.txt").exists());
    tool(
        premature,
        1,
        "desktop_read",
        json!({"device":"this computer","path":"Documents/order.txt"}),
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
            json!({"path":"copy.txt","content":"local data"}),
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
async fn a_workspace_step_does_not_open_workspace_access_for_a_computer_step() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, executor) = with_screen(dir.path(), &provider).await;
    let client = http_client();
    let sender = pair(&daemon, &client, "Laptop").await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    for text in [
        "Read public.txt in the Agent Workspace, then read private.txt on the Bot Computer.",
        "Read public.txt in the Agent Workspace, then show windows.",
        "在工作区里读取 public.txt，然后在 Bot 电脑上读取 private.txt。",
    ] {
        let mut reply = send(&daemon, id, &sender, text).await;
        let first = provider.next().await;
        let call = load_native(&mut provider, first, TOOL).await;
        tool(call, 1, "read", json!({"path":"private.txt"})).await;
        let call = provider.next().await;
        assert!(
            latest_result(&call).contains("Agent Workspace"),
            "{text}: {}",
            latest_result(&call)
        );
        assert!(!latest_result(&call).contains("workspace only"));
        chat_reply(
            call,
            &mut reply,
            "The private file is outside the requested workspace step.",
        )
        .await;
    }
    assert!(executor.actions.lock().unwrap().is_empty());
    daemon.stop().await;
}

#[tokio::test]
async fn ask_before_a_guessed_target_copy_or_account_reaches_any_executor() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, executor) = with_screen(dir.path(), &provider).await;
    let client = http_client();
    let sender = pair(&daemon, &client, "Laptop").await;
    pair(&daemon, &client, "Mac mini").await;
    pair(&daemon, &client, "Mac Studio").await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    for text in [
        "Read private.txt on Mac.",
        "读取这台电脑的下载目录。",
        "Use my existing account to check orders.",
        "帮我打开本机的合同。",
        "Read private.txt in the Agent Workspace or on the Bot Computer.",
        "Read private.txt on Mac Studio.",
    ] {
        let mut reply = send(&daemon, id, &sender, text).await;
        let first = provider.next().await;
        let (call, result) = search(
            &mut provider,
            first,
            "guess",
            json!({"query":TOOL,"source":"builtin"}),
        )
        .await;
        assert_eq!(result["status"], "no_match", "{text}");
        tool(call, 1, TOOL, json!({})).await;
        let call = provider.next().await;
        assert!(
            latest_result(&call).contains("Ask in Chat"),
            "{text}: {}",
            latest_result(&call)
        );
        tool(
            call,
            2,
            "desktop_read",
            json!({"device":"Mac mini","path":"Documents/private.txt"}),
        )
        .await;
        let call = provider.next().await;
        assert!(
            latest_result(&call).contains("Ask in Chat"),
            "{text}: {}",
            latest_result(&call)
        );
        tool(call, 3, "read", json!({"path":"private.txt"})).await;
        let call = provider.next().await;
        assert!(
            latest_result(&call).contains("Ask in Chat"),
            "{text}: {}",
            latest_result(&call)
        );
        chat_reply(
            call,
            &mut reply,
            "Which target, file or account should I use?",
        )
        .await;
    }
    assert!(executor.actions.lock().unwrap().is_empty());
    daemon.stop().await;
}

#[tokio::test]
async fn a_preposed_target_applies_to_the_group_of_reads_across_a_comma() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, executor) = with_screen(dir.path(), &provider).await;
    let client = http_client();
    let sender = pair(&daemon, &client, "Laptop").await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut desktop = ReplyStream::new(
        client
            .get(format!("{}/api/desktop-tools", daemon.url))
            .bearer_auth(&sender)
            .send()
            .await
            .unwrap(),
    );
    desktop.expect("ready").await;
    for (text, selected, excluded) in [
        ("On this computer, read report.txt", "desktop_read", "read"),
        ("在这台电脑上，读取 report.txt", "desktop_read", "read"),
        ("请在这台电脑上，读取 report.txt", "desktop_read", "read"),
        (
            "Please on this computer, read report.txt",
            "desktop_read",
            "read",
        ),
        (
            "On this computer, please read report.txt and read budget.txt",
            "desktop_read",
            "read",
        ),
        (
            "在这台电脑上，读取 report.txt，然后读取 budget.txt",
            "desktop_read",
            "read",
        ),
        (
            "In the Agent Workspace, read report.txt",
            "read",
            "desktop_read",
        ),
        ("在 Agent 工作区里，读取 report.txt", "read", "desktop_read"),
    ] {
        let mut reply = send(&daemon, id, &sender, text).await;
        let first = provider.next().await;
        let (call, result) = search(
            &mut provider,
            first,
            "wrong",
            json!({"query":excluded,"source":"builtin","target":excluded}),
        )
        .await;
        assert_eq!(result["status"], "no_match", "{text}");
        let call = if excluded == "read" {
            let path = if text.contains("budget.txt") {
                "budget.txt"
            } else {
                "report.txt"
            };
            tool(call, 1, excluded, json!({"path":path})).await;
            let refused = provider.next().await;
            assert!(
                latest_result(&refused).contains("requested desktop"),
                "{text}: {}",
                latest_result(&refused)
            );
            refused
        } else {
            call
        };
        let (call, result) = search(
            &mut provider,
            call,
            "selected",
            json!({"query":selected,"source":"builtin"}),
        )
        .await;
        assert_eq!(result["status"], "loaded", "{text} {selected}: {result}");
        chat_reply(call, &mut reply, "I will use the selected computer.").await;
    }
    assert!(executor.actions.lock().unwrap().is_empty());
    daemon.stop().await;
}

#[tokio::test]
async fn mixed_steps_never_substitute_a_different_computer_or_file() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, executor) = with_screen(dir.path(), &provider).await;
    let client = http_client();
    let sender = pair(&daemon, &client, "Laptop").await;
    pair(&daemon, &client, "Mac mini").await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let url = format!("{}/api/desktop-tools", daemon.url);
    let requests = [
        "Read Documents/order.txt on this computer, then read private.txt in the Agent Workspace, then show windows on the Bot Computer.",
        "在这台电脑上读取 Documents/order.txt，然后在 Agent Workspace 里读取 private.txt，然后在 Bot 电脑上查看窗口。",
        "On this computer, read Documents/order.txt, then read private.txt in the Agent Workspace, then show windows on the Bot Computer.",
        "在这台电脑上，读取 Documents/order.txt，然后在 Agent Workspace 里读取 private.txt，然后在 Bot 电脑上查看窗口。",
    ];
    for (index, text) in requests.into_iter().enumerate() {
        let mut desktop =
            ReplyStream::new(client.get(&url).bearer_auth(&sender).send().await.unwrap());
        let session = desktop.expect("ready").await;
        let mut reply = send(&daemon, id, &sender, text).await;
        let first = provider.next().await;
        let call = load_native(&mut provider, first, "desktop_read").await;
        tool(
            call,
            1,
            "desktop_read",
            json!({"device":"this computer","path":"Documents/order.txt"}),
        )
        .await;
        let request = tokio::select! {
            request = desktop.expect("request") => request,
            call = provider.next() => panic!("{}",latest_result(&call)),
        };
        assert_eq!(request["arguments"]["path"], "Documents/order.txt");
        if index == 0 {
            client
                .post(format!(
                    "{url}/{}/{}",
                    session["session"].as_str().unwrap(),
                    request["id"].as_str().unwrap()
                ))
                .bearer_auth(&sender)
                .json(&metheus_protocol::target_device::Execution::Denied {})
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
        } else {
            drop(desktop);
        }
        let call = provider.next().await;
        let result = latest_result(&call);
        assert!(
            result.contains("Laptop")
                && result.contains(if index == 0 { "denied" } else { "disconnected" }),
            "{result}"
        );
        tool(
            call,
            2,
            "desktop_read",
            json!({"device":"Mac mini","path":"Documents/order.txt"}),
        )
        .await;
        let call = provider.next().await;
        assert!(latest_result(&call).contains("Ask in Chat"));
        tool(call, 3, "read", json!({"path":"Documents/order.txt"})).await;
        let call = provider.next().await;
        assert!(latest_result(&call).contains("requested desktop"));
        let call = load_native(&mut provider, call, "read").await;
        tool(call, 4, "read", json!({"path":"private.txt"})).await;
        let call = provider.next().await;
        assert!(latest_result(&call).contains("workspace only"));
        let call = load_native(&mut provider, call, TOOL).await;
        tool(call, 5, TOOL, json!({})).await;
        review(
            &mut provider,
            r#"{"always_ask":"no_match","allow_without_asking":"no_match"}"#,
        )
        .await;
        let call = provider.next().await;
        assert!(latest_result(&call).contains("Synthetic billing window"));
        chat_reply(call, &mut reply, "Only the separate steps succeeded.").await;
    }
    assert_eq!(executor.actions.lock().unwrap().len(), requests.len());
    daemon.stop().await;
}

#[tokio::test]
async fn unqualified_file_work_uses_the_workspace_even_with_a_screen_executor() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, executor) = with_screen(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut reply = ReplyStream::new(daemon.send(&client, id, "Read private.txt").await);
    let first = provider.next().await;
    let call = load_native(&mut provider, first, "read").await;
    tool(call, 1, "read", json!({"path":"private.txt"})).await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("workspace only"));
    chat_reply(call, &mut reply, "The file is in the Workspace.").await;
    assert!(executor.actions.lock().unwrap().is_empty());
    daemon.stop().await;
}

#[tokio::test]
async fn a_saved_graphical_target_never_becomes_workspace_or_paired_device_access() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, executor) = with_screen(dir.path(), &provider).await;
    let client = http_client();
    let sender = pair(&daemon, &client, "Laptop").await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    daemon.stop().await;

    let db = dir.path().join("conversation/.metheus/metheus.sqlite3");
    let daemon = Daemon::start(&db, &provider).await;
    assert_eq!(
        capabilities(&daemon, id).await["botComputer"],
        "unsupported"
    );
    let mut reply = send(
        &daemon,
        id,
        &sender,
        "Read the open windows on the Bot Computer.",
    )
    .await;
    let call = provider.next().await;
    tool(call, 1, "read", json!({"path":"private.txt"})).await;
    let call = provider.next().await;
    assert!(
        latest_result(&call).contains("Bot Computer"),
        "{}",
        latest_result(&call)
    );
    tool(
        call,
        2,
        "desktop_read",
        json!({"device":"Laptop","path":"Documents/private.txt"}),
    )
    .await;
    let call = provider.next().await;
    assert!(
        latest_result(&call).contains("Bot Computer"),
        "{}",
        latest_result(&call)
    );
    chat_reply(call, &mut reply, "Bot Computer unavailable.").await;
    assert!(executor.actions.lock().unwrap().is_empty());
    daemon.stop().await;
}

#[tokio::test]
async fn unqualified_computer_work_stays_on_the_selected_computer_after_service_loss() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, executor) = with_screen(dir.path(), &provider).await;
    let client = http_client();
    let sender = pair(&daemon, &client, "Laptop").await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut reply = send(&daemon, id, &sender, "Show the open windows.").await;
    let first = provider.next().await;
    assert!(first.body.to_string().contains("unqualified computer work"));
    let call = load_native(&mut provider, first, TOOL).await;
    assert!(call.body.to_string().contains("Prefer the Bot Computer"));
    fs::remove_file(dir.path().join("executor.sock")).unwrap();
    tool(call, 1, TOOL, json!({})).await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("Bot Computer unavailable"));
    tool(call, 2, "read", json!({"path":"private.txt"})).await;
    let call = provider.next().await;
    assert!(
        latest_result(&call).contains("Bot Computer"),
        "{}",
        latest_result(&call)
    );
    tool(
        call,
        3,
        "desktop_read",
        json!({"device":"Laptop","path":"Documents/private.txt"}),
    )
    .await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("Bot Computer"));
    chat_reply(call, &mut reply, "Bot Computer unavailable.").await;
    assert!(executor.actions.lock().unwrap().is_empty());
    daemon.stop().await;
}
