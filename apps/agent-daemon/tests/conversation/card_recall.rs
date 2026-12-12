use super::{Daemon, FULL_CONTEXT_MODEL, Provider, ReplyStream, bot_id, chat_reply, http_client};
use serde_json::{Value, json};

fn result(call: &super::ProviderCall, id: &str) -> Value {
    let message = call.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["tool_call_id"] == id)
        .expect("Recall result");
    serde_json::from_str(message["content"].as_str().unwrap())
        .unwrap_or_else(|_| panic!("{message}"))
}

#[tokio::test]
async fn second_choice_is_in_compact_conversation_history() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let client = http_client();
    let daemon = Daemon::start_with_model(&db, &provider, FULL_CONTEXT_MODEL).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let fixtures: Vec<Value> =
        serde_json::from_str(include_str!("../fixtures/bot-cards.json")).unwrap();
    let mut inventory = fixtures
        .into_iter()
        .find(|v| v["name"] == "batch form")
        .unwrap();
    inventory["card"]["responses"][1] = json!({
        "componentId":"cancel", "groupId":"dismiss", "blocking":false, "lifetime":"repeatable"
    });
    // Component definitions need not be in presentation order.
    inventory["card"]["components"]
        .as_array_mut()
        .unwrap()
        .reverse();
    let mut reply = ReplyStream::new(daemon.send(&client, id, "Show inventory.").await);
    provider
        .next()
        .await
        .tools(&[("inventory", "show_card", inventory["card"].clone())])
        .await;
    provider.next().await.finish().await;
    let committed = reply.expect("committed").await;
    let card = &committed["cards"][0];

    let mut followup =
        ReplyStream::new(daemon.send(&client, id, "What was the second item?").await);
    let call = provider.next().await;
    let context = call.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "assistant")
        .expect("card-only reply in history")["content"]
        .as_str()
        .unwrap();
    assert!(context.contains(card["id"].as_str().unwrap()), "{context}");
    assert!(context.contains("Review inventory changes"));
    assert!(context.contains("\"revision\":1"));
    assert!(context.find("Washers").unwrap() < context.find("Bolts").unwrap());
    assert!(context.find("Bolts").unwrap() < context.find("Screws").unwrap());
    assert!(context.find("Confirm all").unwrap() < context.find("Cancel").unwrap());
    for excluded in ["createSurface", "components", "Quarterly review", "@checks"] {
        assert!(!context.contains(excluded), "{context}");
    }
    call.tools(&[(
        "inventory",
        "recall",
        json!({"card_id":card["id"], "revision":1}),
    )])
    .await;
    let answer = provider.next().await;
    let evidence = result(&answer, "inventory");
    assert_eq!(evidence["card"], *card);
    let action = |group| {
        evidence["actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["group_id"] == group)
            .unwrap()
    };
    assert_eq!(action("inventory")["status"], "skipped");
    assert_eq!(action("dismiss")["repeatable"], true);
    assert_eq!(action("dismiss")["available"], true);
    chat_reply(answer, &mut followup, "Bolts.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn recall_reads_only_committed_revisions_and_their_own_answers_after_restart() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let client = http_client();
    let daemon = Daemon::start_with_model(&db, &provider, FULL_CONTEXT_MODEL).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let fixtures: Vec<Value> =
        serde_json::from_str(include_str!("../fixtures/bot-cards.json")).unwrap();
    let inbox = fixtures
        .iter()
        .find(|v| v["name"] == "templated item action")
        .unwrap();
    let mut list = inbox["card"].clone();
    list["responses"][0]["lifetime"] = json!("single_use_per_item");
    list["responses"][0]["blocking"] = json!(false);
    list["responses"][1]["groupId"] = json!("finish");
    list["responses"][1]["blocking"] = json!(false);
    let mut reply = ReplyStream::new(daemon.send(&client, id, "Show inbox.").await);
    provider
        .next()
        .await
        .tools(&[("inbox", "show_card", list)])
        .await;
    provider.next().await.finish().await;
    let committed = reply.expect("committed").await;
    let original = &committed["cards"][0];
    let card_id = &original["id"];
    let snapshot = daemon.snapshot(&client, id).await;
    let source = super::timeline_items(&snapshot)
        .iter()
        .find(|item| item["message"]["id"] == committed["id"])
        .unwrap();
    assert_eq!(source["settled"], true, "optional records never block");
    let action = super::bot_cards::action_message(
        card_id,
        "archive",
        "archive",
        inbox["submission"]["botAuthored"]["context"].clone(),
        json!({"itemKey": "msg-2", "values": inbox["submission"]["action"]["values"]}),
    );
    let accepted: Value = client
        .post(format!("{}/bots/{id}/card-responses", daemon.url))
        .bearer_auth(super::SETTINGS_TOKEN)
        .json(&json!({
            "requestId": uuid::Uuid::new_v4(),
            "card": {"messageId": committed["id"], "cardId": card_id},
            "action": action,
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut events = daemon.events(&client, id, 0).await;
    // This turn's accepted response is live input and falls outside Recall's history boundary.
    provider
        .next()
        .await
        .tools(&[("before", "recall", json!({"card_id":card_id}))])
        .await;
    let confirmation = provider.next().await;
    let prior = result(&confirmation, "before");
    assert_eq!(prior["actions"][0]["status"], "pending");
    assert!(prior["actions"][0].get("response").is_none());
    confirmation.text("Archived.").await;
    confirmation.finish().await;
    events.until("committed").await;
    events.until("committed").await;
    daemon.stop().await;

    // Stand in for a later committed display revision, before show_card supports updates.
    let mut current = original.clone();
    current.as_object_mut().unwrap().remove("responses");
    current["revision"] = json!(2);
    current["summary"] = json!("Inbox cleared");
    current["messages"][0]["createSurface"]["components"] =
        json!([{"id":"root","component":"Text","text":"No mail"}]);
    current["messages"][0]["createSurface"]["dataModel"] = json!({});
    {
        let mut connection = rusqlite::Connection::open(&db).unwrap();
        let tx = connection.transaction().unwrap();
        let source = committed["id"].as_i64().unwrap();
        tx.execute(
            "UPDATE message_cards SET cards = ?1 WHERE message_id = ?2",
            rusqlite::params![json!([current]).to_string(), source],
        )
        .unwrap();
        tx.execute("DELETE FROM card_requests WHERE message_id = ?1", [source])
            .unwrap();
        tx.commit().unwrap();
    }
    let daemon = Daemon::start_with_model(&db, &provider, FULL_CONTEXT_MODEL).await;
    let mut reply = ReplyStream::new(
        daemon
            .send(&client, id, "Which message did I archive?")
            .await,
    );
    provider
        .next()
        .await
        .tools(&[
            ("latest", "recall", json!({"card_id":card_id})),
            (
                "original",
                "recall",
                json!({"card_id":card_id,"revision":1}),
            ),
            ("missing", "recall", json!({"card_id":card_id,"revision":3})),
        ])
        .await;
    let call = provider.next().await;
    let latest = result(&call, "latest");
    assert_eq!(latest["historical"], true);
    assert_eq!(latest["card"], current);
    assert_eq!(latest["actions"], json!([]));
    let old = result(&call, "original");
    assert_eq!(old["historical"], true);
    assert_eq!(old["bot_id"], id);
    assert_eq!(old["message_id"], committed["id"]);
    assert_eq!(old["card"], *original);
    assert_eq!(old["actions"][0]["group_id"], "archive");
    assert_eq!(old["actions"][0]["item_key"], "msg-1");
    assert_eq!(old["actions"][0]["status"], "pending");
    assert_eq!(old["actions"][1]["item_key"], "msg-2");
    assert_eq!(old["actions"][1]["repeatable"], false);
    assert_eq!(old["actions"][1]["status"], "accepted");
    assert_eq!(old["actions"][1]["response"], accepted["cardResponse"]);
    assert_eq!(old["actions"][1]["message_id"], accepted["id"]);
    assert_eq!(result(&call, "missing")["status"], "unavailable");
    chat_reply(call, &mut reply, "Release notes.").await;

    let other = daemon.create(&client).await;
    let mut foreign = ReplyStream::new(
        daemon
            .send(&client, bot_id(&other), "Find that card.")
            .await,
    );
    provider
        .next()
        .await
        .tools(&[
            ("current", "recall", json!({"card_id":card_id})),
            (
                "archived",
                "recall",
                json!({"card_id":card_id,"revision":1}),
            ),
            (
                "source",
                "recall",
                json!({"card_id":card_id,"scope":"source_bot"}),
            ),
            (
                "mixed",
                "recall",
                json!({"card_id":card_id,"query":"Inbox"}),
            ),
        ])
        .await;
    let call = provider.next().await;
    for name in ["current", "archived"] {
        let denied = result(&call, name);
        assert_eq!(denied["status"], "unavailable");
        assert!(denied.get("card").is_none());
    }
    for name in ["source", "mixed"] {
        let message = call.body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["tool_call_id"] == name)
            .unwrap();
        assert!(
            message["content"]
                .as_str()
                .unwrap()
                .contains("either query or card_id"),
            "{message}"
        );
    }
    chat_reply(call, &mut foreign, "That card is unavailable here.").await;
    daemon.stop().await;
}
