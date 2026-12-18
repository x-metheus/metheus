use super::super::super::{ANTHROPIC_KEY, MESSAGES_PATH, put_settings};
use super::*;

// Leave the announced input raw, including duplicate fields.
fn announcement(input: &str) -> String {
    format!(r#"{{"type":"tool_use","id":"first","name":"ask_bot","input":{input}}}"#)
}

fn whole(input: &str) -> String {
    let block = announcement(input);
    format!(
        r#"data: {{"type":"message","role":"assistant","stop_reason":"tool_use","content":[{block}]}}"#
    ) + "\n\n"
}

fn blocks(input: &str, streamed: Option<&str>) -> String {
    let block = announcement(input);
    let mut body =
        format!(r#"data: {{"type":"content_block_start","index":0,"content_block":{block}}}"#)
            + "\n\n";
    let mut frames = vec![json!({"type":"content_block_stop","index":0})];
    if let Some(raw) = streamed {
        frames.push(json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"second","name":"ask_bot","input":{}}}));
        let (start, end) = raw.split_at(7);
        for fragment in ["", start, end] {
            frames.push(json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":fragment}}));
        }
        frames.push(json!({"type":"content_block_stop","index":1}));
    }
    frames.push(json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}));
    for frame in frames {
        body.push_str(&format!("data: {frame}\n\n"));
    }
    body
}

#[tokio::test]
async fn messages_reviews_only_unambiguous_announcements_and_deltas() -> anyhow::Result<()> {
    const MODEL: &str = "claude-haiku-4-5";
    const VALID: &str =
        r#"{"recipient":"Harbor","task":"Describe the next meeting.","output":"answer"}"#;
    const DUPLICATE: &str = r#"{"recipient":"Harbor","recipient":"Cedar","task":"Describe the next meeting.","output":"answer"}"#;
    let dir = tempfile::tempdir()?;
    let mut provider = Provider::start().await;
    let daemon = Daemon::start(
        &dir.path().join("conversation/.metheus/metheus.sqlite3"),
        &provider,
    )
    .await;
    let client = http_client();
    put_settings(
        &client,
        &daemon,
        json!({"provider":"anthropic","model":MODEL,"apiKey":ANTHROPIC_KEY}),
        reqwest::StatusCode::OK,
    )
    .await;
    let token = host_tools::pair(&daemon, &client, "Reader").await;
    let cedar = daemon.create_with(&client, json!({"name":"Cedar"})).await;
    let harbor = daemon.create_with(&client, json!({"name":"Harbor"})).await;
    for (body, expect_review) in [
        (whole(DUPLICATE), false),
        (whole(VALID), true),
        (blocks(DUPLICATE, None), false),
        (blocks(VALID, None), true),
        (blocks(DUPLICATE, Some(VALID)), true),
        (blocks(VALID, Some(DUPLICATE)), true),
    ] {
        let sender = daemon.create_with(&client, json!({"name":"Atlas"})).await;
        let a = bot_id(&sender);
        let mut chat = ReplyStream::new(
            daemon
                .send_as(&client, a, "What is next on the agenda?", &token)
                .await,
        );
        provider
            .next()
            .await
            .tools(&[(
                "load",
                "tool_search",
                json!({"query":"ask_bot","source":"builtin"}),
            )])
            .await;
        let call = provider.next().await;
        assert!(
            call.body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == "ask_bot")
        );
        call.assert_request(MESSAGES_PATH, MODEL, ANTHROPIC_KEY);
        call.sse().await.send(Ok(body)).await.unwrap();
        if expect_review {
            let review = provider.next().await;
            assert_eq!(review_input(&review)["recipient"]["id"], bot_id(&harbor));
            review
                .messages_reply(&assessment("proposal").to_string())
                .await;
        }
        // The very next call must resume the root, excluding extra reviews or answers.
        let reply = provider.next().await;
        assert!(
            reply.body["tools"]
                .as_array()
                .is_some_and(|tools| !tools.is_empty())
        );
        reply.messages_reply("Checked.").await;
        assert_eq!(chat.expect("committed").await["text"], "Checked.");
        let proposals = cards(&daemon, a).await;
        assert_eq!(proposals.len(), usize::from(expect_review));
        if expect_review {
            assert_eq!(proposals[0]["recipient"], bot_id(&harbor));
            assert_eq!(proposals[0]["progress"]["status"], "awaiting_approval");
        }
        for bot in [&cedar, &harbor] {
            assert!(cards(&daemon, bot_id(bot)).await.is_empty());
        }
    }
    daemon.stop().await;
    assert!(provider.calls.try_recv().is_err());
    Ok(())
}
