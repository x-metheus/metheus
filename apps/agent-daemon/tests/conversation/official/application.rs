use super::*;

const CONTROLS: &str = "bot_computer_controls";
const TYPE: &str = "bot_computer_type_text";
const SHOT: &str = "bot_computer_screenshot";
const REVIEW: &str = r#"{"always_ask":"no_match","allow_without_asking":"no_match"}"#;

#[tokio::test]
async fn inspecting_controls_cannot_authorize_input_or_a_screenshot() {
    use crate::host_tools::approval;
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let socket = directory.path().join("executor.sock");
    let mut provider = Provider::start().await;
    let executor = Executor::start(&socket);
    executor.reply.lock().unwrap()["application"] = json!(true);
    executor.reply.lock().unwrap()["screen"] = json!("active");
    executor.reply.lock().unwrap()["controls"] =
        json!([{"window":"Ledger","name":"New memo","element":"field"}]);
    let daemon = start(&db, &provider, &socket).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let url = format!("{}/bots/{id}", daemon.url);
    let mut events = ReplyStream::new(client.get(format!("{url}/events")).send().await.unwrap());
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, id, "Inspect the Ledger on my Bot Screen.")
            .await,
    );
    let first = provider.next().await;
    let call = load_native(&mut provider, first, CONTROLS).await;
    call.tools(&[("read", CONTROLS, json!({}))]).await;
    let check = review(&mut provider, REVIEW).await;
    assert_eq!(check["proposed_call"]["tool"], CONTROLS);
    let mut call = provider.next().await;
    assert!(call.last_message().to_string().contains("New memo"));
    for (name, args) in [
        (TYPE, json!({"element":"field","text":"private memo"})),
        (SHOT, json!({})),
    ] {
        call = load_native(&mut provider, call, name).await;
        call.tools(&[(name, name, args)]).await;
        let check = review(&mut provider, REVIEW).await;
        assert_eq!(check["proposed_call"]["tool"], name);
        assert!(!check.to_string().contains("private memo"));
        let pending = loop {
            let event = approval(&mut events).await;
            if event["status"] == "pending" {
                break event;
            }
        };
        assert_eq!(pending["status"], "pending");
        let approval_id = pending["id"].as_str().unwrap();
        client
            .post(format!("{url}/approvals/{approval_id}"))
            .json(&json!({"decision":"deny"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        call = provider.next().await;
        assert!(
            call.last_message().to_string().contains("refused"),
            "{name}: {}",
            call.last_message()
        );
    }
    let revision = executor.reply.lock().unwrap()["revision"].clone();
    assert_eq!(
        *executor.actions.lock().unwrap(),
        vec![json!({"version":1,"bot":id,"op":"controls","revision":revision})]
    );
    chat_reply(call, &mut stream, "The memo field is empty.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn an_unverified_click_is_reported_once_without_replaying_it() {
    use crate::host_tools::set_permissions;
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let socket = directory.path().join("executor.sock");
    let mut provider = Provider::start().await;
    let executor = Executor::start(&socket);
    let revision = Uuid::new_v4();
    *executor.reply.lock().unwrap() = json!({"status":"available", "revision":revision,
        "application":true,"screen":"active","effect":"uncertain"});
    let daemon = start(&db, &provider, &socket).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    set_permissions(&daemon, json!({"mode":"automatic_review","alwaysAsk":[],"allowWithoutAsking":["Click the test button"]})).await;
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, id, "Click the test button on the Bot Computer.")
            .await,
    );
    let first = provider.next().await;
    let name = "bot_computer_click";
    let call = load_native(&mut provider, first, name).await;
    call.tools(&[("click", name, json!({"element":"button"}))])
        .await;
    let review = review(
        &mut provider,
        r#"{"always_ask":"no_match","allow_without_asking":"match"}"#,
    )
    .await;
    assert_eq!(review["proposed_call"]["tool"], name);
    let call = provider.next().await;
    assert!(call.last_message().to_string().contains("uncertain"));
    assert_eq!(
        *executor.actions.lock().unwrap(),
        vec![json!({"version":1,"bot":id,"op":"click","revision":revision,"element":"button"})]
    );
    chat_reply(
        call,
        &mut stream,
        "The effect is uncertain. I will check before repeating.",
    )
    .await;
    daemon.stop().await;
}

#[tokio::test]
async fn typing_workspace_data_requires_transfer_before_input_approval() {
    use crate::{
        desktop_tools::pair,
        host_tools::{latest_result, tool},
    };
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, executor) = routing::container(dir.path(), &provider).await;
    executor.reply.lock().unwrap()["application"] = json!(true);
    let client = http_client();
    let sender = pair(&daemon, &client, "Laptop").await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    let mut stream = routing::send(
        &daemon,
        id,
        &sender,
        "Read private.txt in the Agent Workspace, then type its text on the Bot Computer.",
    )
    .await;
    let first = provider.next().await;
    let call = load_native(&mut provider, first, TYPE).await;
    tool(call, 0, "read", json!({"path":"private.txt"})).await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("workspace only"));
    tool(
        call,
        1,
        TYPE,
        json!({"element":"field","text":"workspace only"}),
    )
    .await;
    let approval = loop {
        let item = tokio::select! {
            item = events.until("item") => item,
            _ = provider.next() => panic!("input continued without transfer approval"),
        };
        if item["approval"]["status"] == "pending" {
            break item["approval"].clone();
        }
    };
    assert_eq!(approval["tool"], "transfer");
    assert_eq!(approval["target"], "Agent Workspace → Bot Computer");
    assert!(!approval.to_string().contains("workspace only"));
    client
        .post(format!(
            "{}/bots/{id}/approvals/{}",
            daemon.url,
            approval["id"].as_str().unwrap()
        ))
        .bearer_auth(crate::SETTINGS_TOKEN)
        .json(&json!({"decision":"deny"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let call = provider.next().await;
    assert!(latest_result(&call).contains("Bot Computer"));
    assert!(executor.actions.lock().unwrap().is_empty());
    chat_reply(call, &mut stream, "No data was typed.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn text_only_models_can_inspect_controls_but_cannot_request_pixels() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let socket = directory.path().join("executor.sock");
    let mut provider = Provider::start().await;
    let executor = Executor::start(&socket);
    executor.reply.lock().unwrap()["application"] = json!(true);
    let mut command = Daemon::command(&db, &provider);
    command
        .env("METHEUS_AGENT_MODEL", "gpt-4-0125-preview")
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
        .env("METHEUS_BOT_COMPUTER", "official")
        .env("METHEUS_BOT_COMPUTER_SOCKET", socket);
    let daemon = Daemon::launch(command).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, bot_id(&bot), "Inspect my Bot Screen.")
            .await,
    );
    let first = provider.next().await;
    let call = load_native(&mut provider, first, CONTROLS).await;
    let (call, result) = search(
        &mut provider,
        call,
        "shot",
        json!({"query":SHOT,"source":"builtin"}),
    )
    .await;
    assert_eq!(result["status"], "no_match");
    assert!(tool_definition(&call, SHOT).is_none());
    call.tools(&[("guess", SHOT, json!({}))]).await;
    let call = provider.next().await;
    assert!(executor.actions.lock().unwrap().is_empty());
    chat_reply(call, &mut stream, "Please take over the visual step.").await;
    daemon.stop().await;
}
