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
