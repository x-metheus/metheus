use axum::http::StatusCode;
use reqwest::Client;
use serde_json::Value;

use super::{
    BOOTSTRAP_KEY, Daemon, MODEL, Provider, ReplyStream, bot_id, chat_reply, http_client, json,
    recall_status, transcript,
};

#[tokio::test]
#[ignore = "requires the verified Recall model in METHEUS_AGENT_RECALL_TEST_MODEL_DIR"]
async fn source_bot_recall_returns_matching_originals_in_the_current_conversation() {
    let model_dir = std::env::var_os("METHEUS_AGENT_RECALL_TEST_MODEL_DIR")
        .expect("provide the pinned Recall model directory");
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().expect("create disposable daemon directory");
    let mut command = Daemon::command(
        &directory.path().join("daemon/.metheus/metheus.sqlite3"),
        &provider,
    );
    command
        .env("METHEUS_AGENT_MODEL", MODEL)
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
        .env("METHEUS_AGENT_RECALL_MODEL_DIR", model_dir);
    let daemon = Daemon::launch(command).await;
    let client = http_client();
    let current = daemon.create(&client).await;
    let current_id = bot_id(&current);
    let source = create_named(&daemon, &client, "Studio").await;
    let source_id = bot_id(&source);
    let other = create_named(&daemon, &client, "Gallery").await;
    let other_id = bot_id(&other);
    recall_status(&client, &daemon, "ready").await;

    let token = super::host_tools::pair(&daemon, &client, "Studio files").await;
    let private = "Private invoice amount: 9876.";
    let file =
        super::attachments::stage(&daemon, &client, source_id, &token, "pickup.txt", private).await;
    let current_text = "I have a package reference LP-832-A.";
    let original = "The ceramic lamp order LP-832-A is ready for pickup.";
    let original_reply = "Pick up ceramic lamp LP-832-A at the studio on Friday.";
    let decoy = "Pick up the ceramic lamp order LP-832-B on Saturday.";
    for (id, text, answer) in [
        (current_id, current_text, "Recorded the reference."),
        (source_id, original, original_reply),
        (other_id, decoy, "Recorded the pickup date."),
    ] {
        let response = if id == source_id {
            super::attachments::send(
                &daemon,
                &client,
                id,
                json!({"text":text,"attachments":[file]}),
            )
            .await
        } else {
            daemon.send(&client, id, text).await
        };
        let mut reply = ReplyStream::new(response);
        chat_reply(provider.next().await, &mut reply, answer).await;
    }
    let source_history = daemon.read(&client, source_id).await;
    let page: Value = client
        .post(format!("{}/bots/{source_id}/library/search", daemon.url))
        .bearer_auth(&token)
        .json(&json!({"query":"pickup"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let document = &page["items"][0]["document_id"];
    assert!(document.is_string());
    assert_ne!(document, &file["id"]);
    let attachments = json!([{"id": document, "title": "pickup.txt", "kind": "file"}]);
    let question = "Which other Bot did I discuss the lamp order LP-832-A with?";
    let mut reply = ReplyStream::new(daemon.send(&client, current_id, question).await);
    let call = provider.next().await;
    call.assert_messages(&[
        ("user", current_text),
        ("assistant", "Recorded the reference."),
        ("user", question),
    ]);
    let later = "The ceramic lamp order LP-832-A now has a new pickup time.";
    let late_file = super::attachments::stage(
        &daemon,
        &client,
        other_id,
        &token,
        "pickup.txt",
        "Late upload",
    )
    .await;
    let mut other_reply = ReplyStream::new(
        super::attachments::send(
            &daemon,
            &client,
            other_id,
            json!({"text":later,"attachments":[late_file]}),
        )
        .await,
    );
    chat_reply(
        provider.next().await,
        &mut other_reply,
        "Recorded the change.",
    )
    .await;
    let other_history = daemon.read(&client, other_id).await;

    let call =
        super::tool_discovery_search::load_native(&mut provider, call, "library_search").await;
    call.tools(&[
        (
            "file",
            "library_search",
            json!({"query":"pickup.txt","scope":"source_bot"}),
        ),
        (
            "body",
            "library_search",
            json!({"query":"9876","scope":"source_bot"}),
        ),
    ])
    .await;
    let call = provider.next().await;
    let lookup =
        |id| serde_json::from_str::<Value>(&super::library_tools::output(&call, id)).unwrap();
    assert_eq!(lookup("body")["hits"], json!([]));
    let found = lookup("file");
    assert_eq!(
        found["hits"].as_array().unwrap().len(),
        1,
        "exclude sends after this turn began"
    );
    let hit = &found["hits"][0];
    assert_eq!(hit["bot_id"], source_id);
    assert_eq!(hit["bot_name"], "Studio");
    assert_eq!(hit["document_id"], *document);
    assert_eq!(hit["title"], "pickup.txt");
    assert_eq!(hit["kind"], "file");
    assert_eq!(hit["locator"], "pickup.txt");
    assert_eq!(
        hit["source_message_ids"],
        json!([source_history["messages"][0]["id"]])
    );
    let queries = [
        ("call_default", json!({"query": "LP-832-A"})),
        (
            "call_source",
            json!({"query": "LP-832-A", "scope": "source_bot"}),
        ),
        (
            "call_context",
            json!({"message_id": hit["source_message_ids"][0], "scope":"source_bot", "context_window":2}),
        ),
        (
            "call_semantic",
            json!({"query": "collect a ceramic lamp at the studio on Friday", "scope": "source_bot"}),
        ),
        (
            "call_absent",
            json!({"query": "LP-832-Z", "scope": "source_bot"}),
        ),
        (
            "call_unrelated",
            json!({"query": "whale migration in the north Atlantic", "scope": "source_bot"}),
        ),
    ];
    let calls: Vec<_> = queries
        .iter()
        .enumerate()
        .map(|(index, (id, args))| {
            json!({"index": index, "id": id, "type": "function", "function": {
                "name": "recall", "arguments": args.to_string(),
            }})
        })
        .collect();
    call.chat(
        json!({"role": "assistant", "tool_calls": calls}),
        "tool_calls",
    )
    .await;
    let continuation = provider.next().await;
    assert!(!continuation.body.to_string().contains(private));
    assert!(
        !continuation
            .body
            .to_string()
            .contains(file["id"].as_str().unwrap())
    );
    let messages = continuation.body["messages"]
        .as_array()
        .expect("continued Chat Completions messages");
    let result = |call_id| {
        let output = messages
            .iter()
            .find(|message| message["role"] == "tool" && message["tool_call_id"] == call_id)
            .expect("Recall output reached the same Turn");
        let output: Value = serde_json::from_str(output["content"].as_str().unwrap())
            .unwrap_or_else(|_| panic!("expected Recall JSON for {call_id}: {output}"));
        assert_eq!(output["historical"], true);
        output["messages"]
            .as_array()
            .expect("Recall returns a message list")
            .clone()
    };
    let ordinary = result("call_default");
    assert_eq!(ordinary[0]["text"], current_text);
    assert!(
        ordinary
            .iter()
            .all(|hit| hit["bot_id"] == current_id && hit.get("attachments").is_none())
    );

    let context = result("call_context");
    assert_eq!(context.len(), 2);
    assert_eq!(context[0]["focus"], true);
    assert_eq!(
        hit["source_message_created_at"][0],
        context[0]["created_at"]
    );
    assert_eq!(context[0]["attachments"], attachments);
    assert_eq!(context[1]["text"], original_reply);
    assert!(context[1].get("attachments").is_none());

    let scoped = result("call_source");
    assert_eq!(scoped.len(), 2, "only matching originals: {scoped:?}");
    for source_message in source_history["messages"].as_array().unwrap() {
        let hit = scoped
            .iter()
            .find(|hit| hit["message_id"] == source_message["id"])
            .expect("original message has a source reference");
        let text = source_message["text"].as_str().unwrap();
        assert_eq!(hit["bot_id"], source_id);
        assert_eq!(hit["bot_name"], "Studio");
        assert_eq!(hit["role"], source_message["role"]);
        if text == original {
            assert_eq!(hit["attachments"], attachments);
            assert_eq!(hit["created_at"], context[0]["created_at"]);
        } else {
            assert!(hit.get("attachments").is_none());
        }
        assert_eq!(hit["text"], text);
        assert_eq!(hit["start_byte"], 0);
        assert_eq!(hit["end_byte"], text.len());
    }
    let semantic = result("call_semantic");
    assert_eq!(semantic[0]["bot_id"], source_id, "{semantic:?}");
    assert_eq!(semantic[0]["text"], original_reply);
    assert!(result("call_absent").is_empty());
    assert!(result("call_unrelated").is_empty());

    let continuation =
        super::tool_discovery_search::load_native(&mut provider, continuation, "library_read")
            .await;
    continuation
        .tools(&[
            (
                "foreign",
                "library_read",
                json!({"document_id":hit["document_id"]}),
            ),
            (
                "scope",
                "library_read",
                json!({"document_id":document,"scope":"source_bot"}),
            ),
            (
                "raw",
                "library_read",
                json!({"document_id":document,"raw":true}),
            ),
            (
                "cells",
                "library_read",
                json!({"document_id":document,"sheet":"Totals","row_start":1,"row_limit":2}),
            ),
            (
                "ocr",
                "library_read",
                json!({"document_id":document,"ocr":true}),
            ),
        ])
        .await;
    let continuation = provider.next().await;
    for id in ["foreign", "scope", "raw", "cells", "ocr"] {
        let output = super::library_tools::output(&continuation, id);
        assert!(
            output.contains("unavailable")
                || output.contains("do not fit its schema")
                || output.contains("has no argument"),
            "{id}: {output}"
        );
    }
    assert!(!continuation.body.to_string().contains(private));
    let answer = "You discussed LP-832-A with Studio. Pickup is on Friday.";
    chat_reply(continuation, &mut reply, answer).await;
    let persisted = daemon.read(&client, current_id).await;
    assert_eq!(persisted["bot"], current);
    assert_eq!(
        transcript(&persisted),
        [
            ("user", current_text),
            ("assistant", "Recorded the reference."),
            ("user", question),
            ("assistant", answer),
        ]
    );
    assert_eq!(daemon.read(&client, source_id).await, source_history);
    assert_eq!(daemon.read(&client, other_id).await, other_history);
    daemon.stop().await;
}

async fn create_named(daemon: &Daemon, client: &Client, name: &str) -> Value {
    let response = client
        .post(format!("{}/bots", daemon.url))
        .json(&json!({"name": name}))
        .send()
        .await
        .expect("create named Bot");
    assert_eq!(response.status(), StatusCode::CREATED);
    response.json().await.expect("read created Bot")
}
