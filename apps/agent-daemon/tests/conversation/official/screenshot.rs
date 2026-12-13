use super::*;

const SHOT: &str = "bot_computer_screenshot";

#[tokio::test]
async fn text_only_models_can_list_windows_but_cannot_request_pixels_or_native_input() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let socket = directory.path().join("executor.sock");
    let mut provider = Provider::start().await;
    let executor = Executor::start(&socket);
    executor.reply.lock().unwrap()["screenshots"] = json!(true);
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
    let mut call = load_native(&mut provider, first, TOOL).await;
    for name in [
        SHOT,
        "bot_computer_controls",
        "bot_computer_type_text",
        "bot_computer_click",
    ] {
        let result;
        (call, result) = search(
            &mut provider,
            call,
            name,
            json!({"query":name,"source":"builtin"}),
        )
        .await;
        assert_eq!(result["status"], "no_match", "{name}");
        assert!(tool_definition(&call, name).is_none());
    }
    call.tools(&[("guess", SHOT, json!({}))]).await;
    let call = provider.next().await;
    assert!(executor.actions.lock().unwrap().is_empty());
    chat_reply(call, &mut stream, "Please take over the visual step.").await;
    daemon.stop().await;
}
