use super::bot_cards::{action_message, decisions, expect_tool_result, fixture, message_item};
use super::bot_questions::{accepted, answer};
use super::card_recall::result;
use super::host_tools::pair;
use super::{
    Daemon, FULL_CONTEXT_MODEL, Provider, ReplyStream, SETTINGS_TOKEN, bot_id, http_client,
};
use metheus_protocol::{PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER};
use reqwest::StatusCode;
use serde_json::{Value, json};

fn withdraw(id: &Value) -> Value {
    json!({"card_id":id, "base_revision":1, "withdraw_reason":"Release canceled."})
}

#[tokio::test]
async fn withdrawal_replaces_the_surface_and_closes_requests_without_a_blank_reply() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("withdraw/.metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let client = http_client();
    let daemon = Daemon::start_with_model(&db, &provider, FULL_CONTEXT_MODEL).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut reply = ReplyStream::new(daemon.send(&client, id, "Monitor the build.").await);
    provider
        .next()
        .await
        .tools(&[("build", "show_card", decisions())])
        .await;
    provider.next().await.finish().await;
    let original = reply.expect("committed").await;
    let card = &original["cards"][0]["id"];
    let before = daemon.snapshot(&client, id).await;
    let cursor = before["cursor"].as_str().unwrap().parse().unwrap();
    accepted(
        answer(
            &client,
            &daemon,
            id,
            SETTINGS_TOKEN,
            &json!({
                "requestId":uuid::Uuid::new_v4(), "card":{"messageId":original["id"],"cardId":card},
                "action":action_message(card,"refresh","poll",json!({}),json!({}))
            }),
        )
        .send()
        .await
        .unwrap(),
    )
    .await;
    provider
        .next()
        .await
        .tools(&[("close", "show_card", withdraw(card))])
        .await;
    let call = provider.next().await;
    expect_tool_result(&call, "close", "staged");
    let staged = daemon.snapshot(&client, id).await;
    assert_eq!(message_item(&staged, &original)["settled"], false);
    assert_eq!(
        message_item(&staged, &original)["message"]["cards"],
        original["cards"]
    );
    call.finish().await;
    let mut replay = daemon.events(&client, id, cursor).await;
    let item = loop {
        let item = replay.until("item").await;
        if item["message"]["id"] == original["id"] && item["settled"] == true {
            break item;
        }
    };
    assert_eq!(
        item["position"],
        message_item(&before, &original)["position"]
    );
    assert_eq!(
        item["message"]["cards"][0],
        json!({
            "kind":"withdrawn", "id":card, "revision":2, "reason":"Release canceled.",
            "messages":[{"version":"1.0","deleteSurface":{"surfaceId":card}}]
        })
    );
    assert!(item["cardStates"].as_array().is_none_or(Vec::is_empty));
    replay.until("settled").await;
    assert_eq!(
        daemon.read(&client, id).await["messages"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    daemon.stop().await;
}

#[tokio::test]
async fn answer_during_withdrawal_keeps_its_work_receipt_and_keyed_history_after_reconnect() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("race/.metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let client = http_client();
    let daemon = Daemon::start_with_model(&db, &provider, FULL_CONTEXT_MODEL).await;
    let laptop = pair(&daemon, &client, "Laptop").await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut reply = ReplyStream::new(daemon.send(&client, id, "Check builds.").await);
    provider
        .next()
        .await
        .tools(&[
            ("builds", "show_card", fixture("build row decisions")),
            ("other", "show_card", decisions()),
        ])
        .await;
    provider.next().await.finish().await;
    let original = reply.expect("committed").await;
    let card = &original["cards"][0]["id"];
    let request = |key| {
        json!({
            "requestId":uuid::Uuid::new_v4(), "card":{"messageId":original["id"],"cardId":card},
            "action":action_message(card,"ignore","ignore",json!({}),json!({"itemKey":key}))
        })
    };
    let before = daemon.snapshot(&client, id).await;
    let cursor = before["cursor"].as_str().unwrap().parse().unwrap();
    accepted(
        answer(&client, &daemon, id, SETTINGS_TOKEN, &request("a"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    provider
        .next()
        .await
        .tools(&[("close", "show_card", withdraw(card))])
        .await;
    let call = provider.next().await;
    expect_tool_result(&call, "close", "staged");
    // The write has not committed yet. B still wins admission on the paired device.
    let racing = request("b");
    let receipt = accepted(
        answer(&client, &daemon, id, &laptop, &racing)
            .send()
            .await
            .unwrap(),
    )
    .await;
    call.finish().await;
    let next = provider.next().await;
    let delivered: Value =
        serde_json::from_str(next.last_message()["content"].as_str().unwrap()).unwrap();
    assert_eq!(delivered, receipt["cardResponse"]);
    next.text("Recorded B.").await;
    next.finish().await;
    daemon
        .events(&client, id, cursor)
        .await
        .until("committed")
        .await;
    daemon.stop().await;

    let daemon = Daemon::start_with_model(&db, &provider, FULL_CONTEXT_MODEL).await;
    assert_eq!(
        answer(&client, &daemon, id, &laptop, &request("c"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        accepted(
            answer(&client, &daemon, id, &laptop, &racing)
                .send()
                .await
                .unwrap()
        )
        .await,
        receipt
    );
    let snapshot: Value = client
        .get(format!("{}/bots/{id}", daemon.url))
        .bearer_auth(&laptop)
        .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let item = message_item(&snapshot, &original);
    let current = &item["message"]["cards"][0];
    assert_eq!(current["reason"], "Release canceled.");
    assert_eq!(item["message"]["cards"][1], original["cards"][1]);
    assert_eq!(
        item["settled"], false,
        "the other card still needs attention"
    );
    let states = item["cardStates"].as_array().unwrap();
    assert_eq!(states.len(), 2);
    assert!(
        states
            .iter()
            .all(|state| state["cardId"] == original["cards"][1]["id"])
    );
    assert_eq!(
        super::timeline_items(&snapshot)
            .iter()
            .filter(|item| item["message"]["cardResponse"].is_object())
            .count(),
        2
    );
    let mut check = ReplyStream::new(daemon.send(&client, id, "What changed?").await);
    provider
        .next()
        .await
        .tools(&[
            ("now", "recall", json!({"card_id":card})),
            ("then", "recall", json!({"card_id":card,"revision":1})),
        ])
        .await;
    let call = provider.next().await;
    let now = result(&call, "now");
    assert_eq!(now["card"], *current);
    assert_eq!(now["actions"], json!([]));
    let then = result(&call, "then");
    assert_eq!(then["card"], original["cards"][0]);
    assert_eq!(then["actions"][1]["item_key"], "b");
    assert_eq!(then["actions"][1]["response"], receipt["cardResponse"]);
    assert_eq!(then["actions"][1]["message_id"], receipt["id"]);
    assert_eq!(then["actions"][2]["status"], "pending");
    super::chat_reply(call, &mut check, "Release canceled.").await;
    daemon.stop().await;
}
