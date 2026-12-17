use super::bot_cards::{expect_tool_result, message_item};
use super::tool_discovery_search::load_native;
use super::{Daemon, FULL_CONTEXT_MODEL, Provider, ReplyStream, bot_id, chat_reply, http_client};
use serde_json::{Value, json};

fn report() -> Value {
    json!({
        "summary":"Build status", "data":{"build":{"state":"Waiting","job":"Atlas"}},
        "components":[
            {"id":"root","component":"Column","properties":{"children":["title","state"]}},
            {"id":"title","component":"Text","properties":{"text":"Job"}},
            {"id":"state","component":"Text","properties":{"text":{"@path":"/build/state"}}}
        ]
    })
}

fn update(id: &Value, base: u32, change: Value) -> Value {
    json!({"card_id":id,"base_revision":base,"summary":"Build updated.","components":[],"data":{},"updates":[change]})
}

pub(super) fn result(call: &super::ProviderCall, id: &str) -> Value {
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
async fn chat_refresh_commits_in_place_and_replays_both_revisions() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let client = http_client();
    let daemon = Daemon::start_with_model(&db, &provider, FULL_CONTEXT_MODEL).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut reply = ReplyStream::new(daemon.send(&client, id, "Show the build.").await);
    let call = provider.next().await;
    let call = load_native(&mut provider, call, "show_card").await;
    call.tools(&[("build", "show_card", report())]).await;
    provider.next().await.finish().await;
    let committed = reply.expect("committed").await;
    let original = &committed["cards"][0];
    let card_id = &original["id"];
    let mut refresh = ReplyStream::new(daemon.send(&client, id, "Refresh the build.").await);
    let call = provider.next().await;
    let call = load_native(&mut provider, call, "show_card").await;
    call.tools(&[(
        "refresh",
        "show_card",
        json!({
            "card_id":card_id,"base_revision":1,"summary":"Atlas passed.","components":[],"data":{},
            "updates":[{"path":"/build/state","value":"Passed"},
                {"components":[{"id":"title","component":"Text","properties":{"text":"Atlas"}}]}]
        }),
    )])
    .await;
    let call = provider.next().await;
    expect_tool_result(&call, "refresh", "staged");
    assert_eq!(
        message_item(&daemon.snapshot(&client, id).await, &committed)["message"]["cards"][0],
        *original
    );
    call.finish().await;
    let latest = refresh.expect("committed").await;
    assert_eq!(latest["text"], "Atlas passed.");
    assert!(latest["cards"].as_array().is_none_or(Vec::is_empty));
    daemon.stop().await;
    let daemon = Daemon::start_with_model(&db, &provider, FULL_CONTEXT_MODEL).await;
    let snapshot = daemon.snapshot(&client, id).await;
    let current = &message_item(&snapshot, &committed)["message"]["cards"][0];
    assert_eq!(current["id"], *card_id);
    assert_eq!(current["revision"], 2);
    let surface = &current["messages"][0]["createSurface"];
    assert_eq!(
        surface["dataModel"]["build"],
        json!({"job":"Atlas","state":"Passed"})
    );
    assert_eq!(surface["components"][1]["text"], "Atlas");
    let mut check = ReplyStream::new(daemon.send(&client, id, "Compare both versions.").await);
    let call = provider.next().await;
    let call = load_native(&mut provider, call, "recall").await;
    let recall = super::scheduled_tasks::tool_definition(&call, "recall").unwrap();
    for key in ["query", "card_id", "revision"] {
        assert!(recall["parameters"]["properties"][key].is_object());
    }
    call.tools(&[
        ("old", "recall", json!({"card_id":card_id,"revision":1})),
        ("latest", "recall", json!({"card_id":card_id})),
    ])
    .await;
    let call = provider.next().await;
    assert_eq!(result(&call, "old")["card"], *original);
    assert_eq!(result(&call, "latest")["card"], *current);
    chat_reply(call, &mut check, "Waiting, then passed.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn concurrent_display_changes_merge_and_conflicts_require_current_recall() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("merge/.metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let client = http_client();
    let daemon = Daemon::start_with_model(&db, &provider, FULL_CONTEXT_MODEL).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut reply = ReplyStream::new(daemon.send(&client, id, "Show the build.").await);
    provider
        .next()
        .await
        .tools(&[("report", "show_card", report())])
        .await;
    provider.next().await.finish().await;
    let committed = reply.expect("committed").await;
    let card = &committed["cards"][0]["id"];
    let state = |base, value| update(card, base, json!({"path":"/build/state","value":value}));
    let title = |base, value| {
        update(
            card,
            base,
            json!({"components":[{"id":"title","component":"Text","properties":{"text":value}}]}),
        )
    };
    let unchanged = |mut patch: Value| {
        patch["summary"] = report()["summary"].clone();
        patch
    };
    let mut refresh = ReplyStream::new(daemon.send(&client, id, "Refresh both fields.").await);
    provider
        .next()
        .await
        .tools(&[
            ("title", "show_card", title(1, "Atlas")),
            ("state", "show_card", unchanged(state(1, "Passed"))),
        ])
        .await;
    let call = provider.next().await;
    expect_tool_result(&call, "title", "staged");
    expect_tool_result(&call, "state", "staged");
    chat_reply(call, &mut refresh, "Atlas passed.").await;
    let mut next = ReplyStream::new(daemon.send(&client, id, "Update the job.").await);
    provider
        .next()
        .await
        .tools(&[(
            "job",
            "show_card",
            unchanged(update(
                card,
                1,
                json!({"path":"/build/job","value":"Atlas II"}),
            )),
        )])
        .await;
    let call = provider.next().await;
    expect_tool_result(&call, "job", "staged");
    chat_reply(call, &mut next, "Job renamed.").await;
    let snapshot = daemon.snapshot(&client, id).await;
    let latest = &message_item(&snapshot, &committed)["message"]["cards"][0];
    assert_eq!(latest["revision"], 3);
    assert_eq!(latest["summary"], "Build updated.");
    assert_eq!(
        latest["messages"][0]["createSurface"]["dataModel"]["build"],
        json!({"job":"Atlas II","state":"Passed"})
    );
    assert_eq!(
        latest["messages"][0]["createSurface"]["components"][1]["text"],
        "Atlas"
    );
    let mut correction = ReplyStream::new(daemon.send(&client, id, "Correct the state.").await);
    provider
        .next()
        .await
        .tools(&[("stale", "show_card", state(1, "Failed"))])
        .await;
    let call = provider.next().await;
    expect_tool_result(&call, "stale", "conflict");
    chat_reply(
        call,
        &mut correction,
        "The report changed. I'll check the latest version.",
    )
    .await;
    daemon.stop().await;

    // A restart must not let a guessed revision or historical read bypass the conflict.
    let daemon = Daemon::start_with_model(&db, &provider, FULL_CONTEXT_MODEL).await;
    let mut correction = ReplyStream::new(
        daemon
            .send(&client, id, "Finish correcting the state.")
            .await,
    );
    let call = provider.next().await;
    call.tools(&[("historical", "recall", json!({"card_id":card,"revision":2}))])
        .await;
    let call = provider.next().await;
    assert_eq!(result(&call, "historical")["card"]["revision"], 2);
    call.tools(&[("guessed", "show_card", title(3, "Changed"))])
        .await;
    let call = provider.next().await;
    expect_tool_result(&call, "guessed", "recall");
    call.tools(&[("current", "recall", json!({"card_id":card}))])
        .await;
    let call = provider.next().await;
    assert_eq!(result(&call, "current")["card"], *latest);
    call.tools(&[("correct", "show_card", state(3, "Failed"))])
        .await;
    let call = provider.next().await;
    expect_tool_result(&call, "correct", "staged");
    chat_reply(call, &mut correction, "Correction, Atlas failed.").await;
    let snapshot = daemon.snapshot(&client, id).await;
    let current = &message_item(&snapshot, &committed)["message"]["cards"][0];
    assert_eq!(current["revision"], 4);
    assert_eq!(
        current["messages"][0]["createSurface"]["dataModel"]["build"]["state"],
        "Failed"
    );
    // The data path is new, but the summary diverged from revision one.
    let mut conflict = ReplyStream::new(daemon.send(&client, id, "Add the branch.").await);
    let mut branch = update(card, 1, json!({"path":"/build/branch","value":"main"}));
    branch["summary"] = json!("All builds passed.");
    provider
        .next()
        .await
        .tools(&[("branch", "show_card", branch)])
        .await;
    let call = provider.next().await;
    expect_tool_result(&call, "branch", "conflict");
    call.tools(&[("reread", "recall", json!({"card_id":card}))])
        .await;
    let call = provider.next().await;
    assert_eq!(result(&call, "reread")["card"], *current);
    chat_reply(call, &mut conflict, "The build failed.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn in_card_refresh_replays_at_the_original_position_without_a_bot_message() {
    use super::bot_cards::{action_message, decisions};
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("action/.metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let client = http_client();
    let daemon = Daemon::start_with_model(&db, &provider, FULL_CONTEXT_MODEL).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut reply = ReplyStream::new(daemon.send(&client, id, "Monitor the build.").await);
    provider
        .next()
        .await
        .tools(&[
            ("report", "show_card", report()),
            ("controls", "show_card", decisions()),
        ])
        .await;
    provider.next().await.finish().await;
    let committed = reply.expect("committed").await;
    let display = &committed["cards"][0]["id"];
    let controls = &committed["cards"][1]["id"];
    let before = daemon.snapshot(&client, id).await;
    let cursor = before["cursor"].as_str().unwrap().parse().unwrap();
    client.post(format!("{}/bots/{id}/card-responses",daemon.url))
        .bearer_auth(super::SETTINGS_TOKEN).json(&json!({
            "requestId":uuid::Uuid::new_v4(), "card":{"messageId":committed["id"],"cardId":controls},
            "action":action_message(controls,"refresh","poll",json!({}),json!({}))
        })).send().await.unwrap().error_for_status().unwrap();
    let change = json!({"path":"/build/state","value":"Passed"});
    provider
        .next()
        .await
        .tools(&[
            (
                "interactive",
                "show_card",
                update(controls, 1, json!({"path":"/status","value":"Ready"})),
            ),
            ("refresh", "show_card", update(display, 1, change)),
        ])
        .await;
    let call = provider.next().await;
    expect_tool_result(&call, "interactive", "staged");
    expect_tool_result(&call, "refresh", "staged");
    call.finish().await;
    let mut replay = daemon.events(&client, id, cursor).await;
    loop {
        let item = replay.until("item").await;
        if item["message"]["id"] == committed["id"] && item["message"]["cards"][0]["revision"] == 2
        {
            assert_eq!(
                item["position"],
                message_item(&before, &committed)["position"]
            );
            assert_eq!(item["message"]["cards"][1]["revision"], 2);
            assert_eq!(
                item["message"]["cards"][1]["responses"],
                committed["cards"][1]["responses"]
            );
            assert!(
                item["cardStates"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|state| state["outcome"]["selection"]["componentId"] == "refresh")
            );
            break;
        }
    }
    let history = daemon.read(&client, id).await;
    assert_eq!(
        history["messages"].as_array().unwrap().len(),
        3,
        "Only the request, original reply and Card Response belong in history"
    );
    replay.until("settled").await;
    daemon.stop().await;
}

#[tokio::test]
async fn invalid_foreign_and_interrupted_refreshes_leave_the_committed_surface_intact() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("interruption/.metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let client = http_client();
    let daemon = Daemon::start_with_model(&db, &provider, FULL_CONTEXT_MODEL).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut reply = ReplyStream::new(daemon.send(&client, id, "Show status.").await);
    provider
        .next()
        .await
        .tools(&[("report", "show_card", report())])
        .await;
    provider.next().await.finish().await;
    let committed = reply.expect("committed").await;
    let card = &committed["cards"][0]["id"];
    let change = update(card, 1, json!({"path":"/build/state","value":"Changed"}));
    let other = daemon.create(&client).await;
    let mut foreign = ReplyStream::new(daemon.send(&client, bot_id(&other), "Refresh.").await);
    provider
        .next()
        .await
        .tools(&[("foreign", "show_card", change.clone())])
        .await;
    let call = provider.next().await;
    expect_tool_result(&call, "foreign", "unavailable");
    chat_reply(call, &mut foreign, "Unavailable.").await;
    let mut invalid = ReplyStream::new(daemon.send(&client, id, "Check the build.").await);
    provider
        .next()
        .await
        .tools(&[(
            "invalid",
            "show_card",
            update(
                card,
                1,
                json!({"path":"/build/state","value":"<b>Unsafe</b>"}),
            ),
        )])
        .await;
    let call = provider.next().await;
    expect_tool_result(&call, "invalid", "raw HTML");
    expect_tool_result(&call, "invalid", "2 corrections");
    let malformed = update(card, 1, json!({"path":42,"value":"bad"}));
    call.tools(&[
        ("wrong_target", "show_card", report()),
        ("malformed", "show_card", malformed),
    ])
    .await;
    let call = provider.next().await;
    expect_tool_result(&call, "wrong_target", "repair_id");
    expect_tool_result(&call, "malformed", "1 correction");
    call.tools(&[(
        "last",
        "show_card",
        update(
            card,
            1,
            json!({"path":"/build/state","value":"<b>Unsafe</b>"}),
        ),
    )])
    .await;
    let call = provider.next().await;
    expect_tool_result(&call, "last", "Markdown");
    assert_eq!(call.body["tool_choice"], "none");
    call.tools(&[("late", "show_card", change.clone())]).await;
    let call = provider.next().await;
    expect_tool_result(&call, "late", "Markdown");
    chat_reply(call, &mut invalid, "No change.").await;
    let _pending = ReplyStream::new(daemon.send(&client, id, "Refresh.").await);
    provider
        .next()
        .await
        .tools(&[("pending", "show_card", change)])
        .await;
    let call = provider.next().await;
    expect_tool_result(&call, "pending", "staged");
    daemon.stop().await;
    drop(call);
    let daemon = Daemon::start_with_model(&db, &provider, FULL_CONTEXT_MODEL).await;
    let snapshot = daemon.snapshot(&client, id).await;
    assert_eq!(
        message_item(&snapshot, &committed)["message"]["cards"],
        committed["cards"]
    );
    daemon.stop().await;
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
    let started = chrono::Utc::now();
    let mut reply = ReplyStream::new(daemon.send(&client, id, "Show inbox.").await);
    provider
        .next()
        .await
        .tools(&[("inbox", "show_card", list)])
        .await;
    provider.next().await.finish().await;
    let committed = reply.expect("committed").await;
    let original = &committed["cards"][0];
    let recorded = chrono::Utc::now();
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
    super::assert_host_time(prior["created_at"].as_str().unwrap(), started, recorded);
    assert_eq!(prior["actions"][0]["status"], "pending");
    assert!(prior["actions"][0].get("response").is_none());
    confirmation.text("Archived.").await;
    events.until("committed").await;
    events.until("committed").await;
    let mut refresh = ReplyStream::new(daemon.send(&client, id, "Refresh inbox").await);
    let remaining = &inbox["card"]["data"]["mail/items"][0];
    provider.next().await.tools(&[("update", "show_card", json!({
        "card_id":card_id,"base_revision":1,"summary":"One email remains", "components":[], "data":{},
        "updates":[{"path":"/mail~1items", "value":[remaining]}]
    }))]).await;
    let call = provider.next().await;
    expect_tool_result(&call, "update", "staged");
    call.finish().await;
    refresh.expect("committed").await;
    daemon.stop().await;
    let daemon = Daemon::start_with_model(&db, &provider, FULL_CONTEXT_MODEL).await;
    let mut reply = ReplyStream::new(
        daemon
            .send(&client, id, "Which message did I archive?")
            .await,
    );
    let requested = chrono::Utc::now();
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
    assert!(latest.get("attachments").is_none());
    assert_eq!(latest["card"]["revision"], 2);
    assert_eq!(
        latest["card"]["messages"][0]["createSurface"]["dataModel"]["mail/items"],
        json!([remaining])
    );
    assert!(
        latest["actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|action| action["item_key"] == "msg-2"
                && action["response"] == accepted["cardResponse"])
    );
    let old = result(&call, "original");
    for evidence in [&latest, &old] {
        assert_eq!(evidence["created_at"], prior["created_at"]);
        super::assert_host_time(
            evidence["current_time"].as_str().unwrap(),
            requested,
            chrono::Utc::now(),
        );
    }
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
                .contains("exactly one of query, message_id, or card_id"),
            "{message}"
        );
    }
    chat_reply(call, &mut foreign, "That card is unavailable here.").await;
    daemon.stop().await;
}
