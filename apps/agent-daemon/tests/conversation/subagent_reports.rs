use std::fs;

use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

use super::host_tools::{latest_result, start};
use super::{
    Daemon, Provider, ProviderCall, ReplyStream, SETTINGS_TOKEN, bot_id, chat_reply, http_client,
    timeline_items, timeline_position,
};

/// A Collaboration Response must never join the next user input as a
/// Subagent Report. Only the visible assistant message belongs in chat.
pub(super) fn assert_collaboration_separate(
    snapshot: &Value,
    call: &ProviderCall,
    answer: &str,
    report: &str,
) {
    let messages = call.body["messages"].to_string();
    assert!(!messages.contains(answer));
    assert_eq!(messages.matches(report).count(), 1);
    let items = timeline_items(snapshot);
    assert_eq!(
        items
            .iter()
            .filter(|item| item["message"]["text"]
                .as_str()
                .is_some_and(|text| text.contains(report)))
            .count(),
        1
    );
    assert!(
        items
            .iter()
            .all(|item| !item["message"].to_string().contains(answer))
    );
}

async fn answer(call: ProviderCall, text: &str) {
    call.text(text).await;
}

async fn timeline_page_before(daemon: &Daemon, client: &Client, bot: &str, before: i64) -> Value {
    client
        .get(format!(
            "{}/bots/{bot}/timeline?before={before}&limit=1",
            daemon.url
        ))
        .bearer_auth(SETTINGS_TOKEN)
        .send()
        .await
        .expect("fetch Conversation Timeline page")
        .error_for_status()
        .expect("Conversation Timeline page is available")
        .json()
        .await
        .expect("decode Conversation Timeline page")
}

async fn delegate(
    daemon: &Daemon,
    client: &Client,
    provider: &mut Provider,
    bot: &str,
    prompt: &str,
) -> (String, ProviderCall) {
    let mut stream = ReplyStream::new(daemon.send(client, bot, prompt).await);
    provider
        .next()
        .await
        .tools(&[(
            "delegate",
            "task",
            json!({"description":prompt,"prompt":prompt}),
        )])
        .await;
    let (root, child) = provider.delegated_calls(prompt).await;
    let agent = root.started_agent().to_owned();
    chat_reply(root, &mut stream, "Checking.").await;
    (agent, child)
}

// Reports are intentionally absent from the public timeline. Synchronize on the
// commit so the next model step exercises Memory with the report already stored.
async fn wait_for_commit(directory: &std::path::Path, text: &str) {
    let db = rusqlite::Connection::open(directory.join("conversation/.metheus/metheus.sqlite3"))
        .unwrap();
    tokio::time::timeout(super::DEADLINE, async {
        while !db.query_row("SELECT EXISTS(SELECT 1 FROM messages JOIN memory_reports ON message_id = id WHERE text = ?1)", [text], |row| row.get::<_, bool>(0)).unwrap() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }).await.expect("Subagent Report committed");
}

#[tokio::test]
async fn unrelated_reports_stay_out_of_memory_then_join_chat_once() {
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let (daemon, _) = start(directory.path(), &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let (_, first) = delegate(&daemon, &client, &mut provider, id, "Check Alder").await;
    let (_, second) = delegate(&daemon, &client, &mut provider, id, "Check Birch").await;
    let mut chat = ReplyStream::new(daemon.send(&client, id, "Check the workspace").await);
    let foreground = provider.next().await;
    for (child, text) in [(first, "Alder 471"), (second, "Birch 812")] {
        answer(child, text).await;
        wait_for_commit(directory.path(), text).await;
    }
    foreground
        .tools(&[("check", "work_status", json!({}))])
        .await;
    let step = provider.next().await;
    let history = step.body["messages"].to_string();
    assert!(
        !history.contains("Alder 471") && !history.contains("Birch 812"),
        "{history}"
    );
    chat_reply(step, &mut chat, "Workspace checked.").await;
    let mut next = ReplyStream::new(daemon.send(&client, id, "Any news?").await);
    let call = provider.next().await;
    let history = call.body["messages"].to_string();
    for text in ["Any news?", "Alder 471", "Birch 812"] {
        assert_eq!(history.matches(text).count(), 1, "{history}");
    }
    for item in timeline_items(&daemon.snapshot(&client, id).await)
        .iter()
        .filter(|item| {
            matches!(
                item["message"]["text"].as_str(),
                Some("Check Alder" | "Check Birch")
            )
        })
    {
        assert_eq!(item["work"]["status"], "waiting");
    }
    chat_reply(call, &mut next, "Both results arrived.").await;
    let snapshot = daemon.snapshot(&client, id).await;
    for item in timeline_items(&snapshot)
        .iter()
        .filter(|item| item["work"].is_object())
    {
        assert_eq!(item["work"]["status"], "completed");
    }
    daemon.stop().await;
}

// The independent task signals that Rig dispatched the reply containing wait.
async fn compare_while_waiting(
    daemon: &Daemon,
    client: &Client,
    provider: &mut Provider,
    id: &str,
) -> (ReplyStream, ProviderCall, ProviderCall) {
    let (agent, previous) = delegate(daemon, client, provider, id, "Check Alder").await;
    let chat = ReplyStream::new(daemon.send(client, id, "Compare the two.").await);
    provider
        .next()
        .await
        .tools(&[
            ("hold", "wait", json!({"agent":agent})),
            (
                "new",
                "task",
                json!({"description":"Check Birch","prompt":"Check Birch"}),
            ),
        ])
        .await;
    let current = provider.next().await;
    assert!(current.last_message().to_string().contains("Check Birch"));
    (chat, previous, current)
}

#[tokio::test]
async fn current_and_awaited_delegations_reach_the_next_step_together() {
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let (daemon, _) = start(directory.path(), &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let (mut chat, previous, current) =
        compare_while_waiting(&daemon, &client, &mut provider, id).await;
    answer(current, "Birch 812").await;
    wait_for_commit(directory.path(), "Birch 812").await;
    answer(previous, "Alder 471").await;
    let step = tokio::time::timeout(std::time::Duration::from_secs(2), provider.next())
        .await
        .expect("report ends wait without a quiet period");
    let messages = step.body["messages"].to_string();
    for text in ["Alder 471", "Birch 812"] {
        assert_eq!(messages.matches(text).count(), 1, "{messages}");
    }
    assert!(
        step.chat_messages()
            .iter()
            .any(|message| message["tool_call_id"] == "hold")
    );
    chat_reply(step, &mut chat, "Birch has more.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn chat_releases_the_wait_but_the_delegation_completes_only_after_its_report() {
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let (daemon, _) = start(directory.path(), &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let (_compare, reader, other) =
        compare_while_waiting(&daemon, &client, &mut provider, id).await;
    let mut chat = ReplyStream::new(daemon.send(&client, id, "Give me a progress update.").await);
    let resumed = provider.next().await;
    super::bot_cards::expect_tool_result(&resumed, "hold", "new user message");
    assert!(
        resumed
            .last_message()
            .to_string()
            .contains("Give me a progress update.")
    );
    chat_reply(resumed, &mut chat, "Both checks are still running.").await;
    let alder_status = |snapshot: &Value| {
        timeline_items(snapshot)
            .iter()
            .find(|item| item["message"]["text"] == "Check Alder")
            .unwrap()["work"]["status"]
            .clone()
    };
    assert_eq!(alder_status(&daemon.snapshot(&client, id).await), "waiting");
    for (call, report) in [(reader, "Alder 471"), (other, "Birch 812")] {
        answer(call, report).await;
        wait_for_commit(directory.path(), report).await;
    }
    let mut next = ReplyStream::new(daemon.send(&client, id, "What did you find?").await);
    let call = provider.next().await;
    let history = call.body["messages"].to_string();
    for report in ["Alder 471", "Birch 812"] {
        assert_eq!(history.matches(report).count(), 1, "{history}");
    }
    chat_reply(call, &mut next, "Birch has more.").await;
    assert_eq!(
        alder_status(&daemon.snapshot(&client, id).await),
        "completed"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn scheduling_race_detached_reports_join_chat_only_after_the_queued_card_replies() {
    use super::bot_cards::{action_message, decisions, expect_tool_result, message_item};
    use super::bot_questions::{accepted, assert_delivered};

    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let (daemon, _) = start(directory.path(), &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut initial = ReplyStream::new(daemon.send(&client, id, "Show options.").await);
    let mut optional = decisions();
    for rule in optional["responses"].as_array_mut().unwrap() {
        rule["blocking"] = json!(false);
    }
    provider
        .next()
        .await
        .tools(&[("options", "show_card", optional)])
        .await;
    provider.next().await.finish().await;
    let options = initial.expect("committed").await;
    let surface = &options["cards"][0]["id"];
    let submission = json!({
        "requestId":uuid::Uuid::new_v4(), "card":{"messageId":options["id"],"cardId":surface},
        "action":action_message(surface, "ship", "deploy", json!({"project":"atlas"}), json!({}))
    });
    let (mut compare, alder, birch) =
        compare_while_waiting(&daemon, &client, &mut provider, id).await;
    let receipt = accepted(
        super::bot_questions::answer(&client, &daemon, id, SETTINGS_TOKEN, &submission)
            .send()
            .await
            .unwrap(),
    )
    .await;
    let card_status = |snapshot: &Value| {
        let item = message_item(snapshot, &receipt);
        assert_eq!(item["message"], receipt);
        item["work"]["status"].clone()
    };
    assert_eq!(card_status(&daemon.snapshot(&client, id).await), "queued");
    let mut steer = ReplyStream::new(daemon.send(&client, id, "Progress please.").await);
    let resumed = provider.next().await;
    expect_tool_result(&resumed, "hold", "new user message");
    let history = resumed.body["messages"].to_string();
    for text in ["Progress please.", "pending card submission"] {
        assert_eq!(history.matches(text).count(), 1, "{history}");
    }
    assert!(!history.contains("enteredValues"));
    chat_reply(resumed, &mut steer, "Both checks are running.").await;
    assert_eq!(
        compare.until("committed").await["text"],
        "Both checks are running."
    );

    let card = provider.next().await;
    assert_delivered(&card, &receipt);
    let mut events = daemon.events(&client, id, steer.cursor.unwrap()).await;
    for (child, text) in [(alder, "Alder 471"), (birch, "Birch 812")] {
        answer(child, text).await;
        wait_for_commit(directory.path(), text).await;
    }
    let mut chat = ReplyStream::new(daemon.send(&client, id, "Which is larger?").await);
    card.tools(&[("status", "work_status", json!({}))]).await;
    let step = provider.next().await;
    assert_eq!(step.last_message()["tool_call_id"], "status");
    assert!(
        serde_json::from_str::<Value>(latest_result(&step))
            .unwrap()
            .is_array()
    );
    let history = step.body["messages"].to_string();
    for text in ["Alder 471", "Birch 812", "Which is larger?"] {
        assert!(!history.contains(text), "{history}");
    }
    let snapshot = daemon.snapshot(&client, id).await;
    assert_eq!(work_status(&snapshot, "Which is larger?"), "queued");
    assert_eq!(card_status(&snapshot), "running");
    answer(step, "Deployment requested.").await;
    assert_eq!(
        events.until("committed").await["text"],
        "Deployment requested."
    );

    let next = provider.next().await;
    let history = next.body["messages"].to_string();
    for text in [
        "Alder 471",
        "Birch 812",
        "Which is larger?",
        "Deployment requested.",
    ] {
        assert_eq!(history.matches(text).count(), 1, "{history}");
    }
    let snapshot = daemon.snapshot(&client, id).await;
    assert_eq!(card_status(&snapshot), "completed");
    for prompt in ["Check Alder", "Compare the two."] {
        assert_eq!(work_status(&snapshot, prompt), "waiting");
    }
    chat_reply(next, &mut chat, "Birch is larger.").await;
    let snapshot = daemon.snapshot(&client, id).await;
    for prompt in [
        "Check Alder",
        "Compare the two.",
        "Progress please.",
        "Which is larger?",
    ] {
        assert_eq!(work_status(&snapshot, prompt), "completed", "{prompt}");
    }
    assert_eq!(
        super::transcript(&Daemon::conversation_from_snapshot(&snapshot)),
        [
            ("user", "Show options."),
            ("assistant", ""),
            ("user", "Check Alder"),
            ("assistant", "Checking."),
            ("user", "Compare the two."),
            ("user", receipt["text"].as_str().unwrap()),
            ("user", "Progress please."),
            ("assistant", "Both checks are running."),
            ("user", "Which is larger?"),
            ("assistant", "Deployment requested."),
            ("assistant", "Birch is larger."),
        ]
    );
    daemon.stop().await;
    assert!(provider.calls.try_recv().is_err());
}

#[tokio::test]
async fn quiet_reports_share_one_turn_after_the_foreground_reply() {
    use std::time::{Duration, Instant};
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let (daemon, _) = start(directory.path(), &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let (_, first) = delegate(&daemon, &client, &mut provider, id, "Check Alder").await;
    let (_, second) = delegate(&daemon, &client, &mut provider, id, "Check Birch").await;
    let mut chat = ReplyStream::new(daemon.send(&client, id, "What time is it?").await);
    let foreground = provider.next().await;
    answer(first, "Alder 471").await;
    wait_for_commit(directory.path(), "Alder 471").await;
    second.finish().await;
    let before_reply = Instant::now();
    chat_reply(foreground, &mut chat, "Noon.").await;
    let mut events = daemon.events(&client, id, chat.cursor.unwrap()).await;
    let next_model = "gpt-4.1-mini";
    let switched = client
        .put(format!("{}/settings?confirmSwitch=true", daemon.url))
        .bearer_auth(SETTINGS_TOKEN)
        .json(&json!({"provider":"openai", "model":next_model, "apiKey":super::REPLACEMENT_KEY}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        super::settings_json(switched, StatusCode::OK).await["active"]["model"],
        next_model
    );
    let report = tokio::time::timeout(Duration::from_secs(6), provider.next())
        .await
        .expect("quiet report turn");
    assert!(before_reply.elapsed() >= Duration::from_secs(3));
    report.assert_request("/v1/chat/completions", next_model, super::REPLACEMENT_KEY);
    let history = report.body["messages"].to_string();
    for text in ["Alder 471", "Failed:"] {
        assert_eq!(history.matches(text).count(), 1, "{history}");
    }
    answer(report, "Alder succeeded, Birch failed.").await;
    assert_eq!(
        events.until("committed").await["text"],
        "Alder succeeded, Birch failed."
    );
    let snapshot = daemon.snapshot(&client, id).await;
    for item in timeline_items(&snapshot)
        .iter()
        .filter(|item| item["work"].is_object())
    {
        assert_eq!(item["work"]["status"], "completed");
    }
    daemon.stop().await;
}

fn work_status<'a>(snapshot: &'a Value, prompt: &str) -> &'a str {
    let item = timeline_items(snapshot)
        .iter()
        .find(|item| item["message"]["text"] == prompt)
        .expect("prompt in timeline");
    item["work"]["status"].as_str().unwrap()
}

#[tokio::test]
async fn scheduling_race_restart_recovers_only_queued_chat_with_both_committed_reports() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut provider = Provider::start().await;
    let (daemon, _) = start(directory.path(), &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let (_, first) = delegate(&daemon, &client, &mut provider, id, "Check Alder").await;
    let (_, second) = delegate(&daemon, &client, &mut provider, id, "Check Birch").await;
    let active = daemon.send(&client, id, "Inspect the workspace.").await;
    let held = provider.next().await;
    let queued = daemon.send(&client, id, "Compare the results.").await;
    // Neither report can reach a model step before the crash.
    for (child, text) in [(first, "Alder 471"), (second, "Birch 812")] {
        answer(child, text).await;
        wait_for_commit(directory.path(), text).await;
    }
    let before = daemon.snapshot(&client, id).await;
    assert_eq!(work_status(&before, "Inspect the workspace."), "running");
    assert_eq!(work_status(&before, "Compare the results."), "queued");
    daemon.stop().await;
    drop((active, queued));
    held.cancelled().await;

    let daemon = Daemon::start(&db, &provider).await;
    let recovered = provider.next().await;
    let input = recovered.last_message().to_string();
    for text in [
        "Compare the results.",
        "previous task was interrupted and unfinished",
    ] {
        assert_eq!(input.matches(text).count(), 1, "{input}");
    }
    let history = recovered.body["messages"].to_string();
    assert!(!history.contains("Inspect the workspace."), "{history}");
    for text in ["Alder 471", "Birch 812"] {
        assert_eq!(history.matches(text).count(), 1, "{history}");
    }
    let snapshot = daemon.snapshot(&client, id).await;
    let mut events = daemon
        .events(
            &client,
            id,
            snapshot["cursor"].as_str().unwrap().parse().unwrap(),
        )
        .await;
    answer(recovered, "Inspection interrupted. Birch has more.").await;
    assert_eq!(
        events.until("committed").await["text"],
        "Inspection interrupted. Birch has more."
    );
    let after = daemon.snapshot(&client, id).await;
    for prompt in ["Check Alder", "Check Birch", "Inspect the workspace."] {
        assert_eq!(work_status(&after, prompt), "interrupted");
    }
    assert_eq!(work_status(&after, "Compare the results."), "completed");
    assert_eq!(
        super::transcript(&Daemon::conversation_from_snapshot(&after)),
        [
            ("user", "Check Alder"),
            ("assistant", "Checking."),
            ("user", "Check Birch"),
            ("assistant", "Checking."),
            ("user", "Inspect the workspace."),
            ("user", "Compare the results."),
            ("assistant", "Inspection interrupted. Birch has more."),
        ]
    );
    daemon.stop().await;
    assert!(provider.calls.try_recv().is_err());
}

#[tokio::test]
async fn shutdown_preserves_undelivered_history_and_deletion_discards_it() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut provider = Provider::start().await;
    let (mut daemon, _) = start(directory.path(), &provider).await;
    let kept = daemon.create(&client).await;
    let kept = bot_id(&kept);
    let gone = daemon.create(&client).await;
    let gone = bot_id(&gone);
    let (_, first) = delegate(&daemon, &client, &mut provider, kept, "Check Alder").await;
    let (_, second) = delegate(&daemon, &client, &mut provider, gone, "Check Birch").await;
    for (child, text) in [(first, "Alder 471"), (second, "Birch 812")] {
        answer(child, text).await;
        wait_for_commit(directory.path(), text).await;
    }
    let deleted = format!("{}/bots/{gone}", daemon.url);
    assert_eq!(
        client.delete(deleted).send().await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    let shutdown = client
        .post(format!("{}/internal/shutdown", daemon.url))
        .header("X-Metheus-Shutdown-Token", "fixture-shutdown-token")
        .send()
        .await
        .unwrap();
    assert_eq!(shutdown.status(), StatusCode::ACCEPTED);
    tokio::time::timeout(super::DEADLINE, async {
        while daemon.child.0.try_wait().unwrap().is_none() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("deferred reports must not hold shutdown open");
    daemon.stop().await;
    assert!(provider.calls.try_recv().is_err());
    let daemon = Daemon::start(&db, &provider).await;
    assert_eq!(
        client
            .get(format!("{}/bots/{gone}", daemon.url))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let snapshot = daemon.snapshot(&client, kept).await;
    assert_eq!(
        timeline_items(&snapshot)[0]["work"]["status"],
        "interrupted"
    );
    let mut chat = ReplyStream::new(daemon.send(&client, kept, "What's recorded?").await);
    let call = provider.next().await;
    let history = call.body["messages"].to_string();
    assert_eq!(history.matches("Alder 471").count(), 1, "{history}");
    assert!(!history.contains("Birch 812"));
    chat_reply(call, &mut chat, "Alder was recorded.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_failed_report_retry_protects_writes_completed_while_user_work_waited() {
    const TASK: &str = "Write the daily tally to tally.txt.";
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let (daemon, workspace) = start(directory.path(), &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut reply = ReplyStream::new(daemon.send(&client, id, TASK).await);
    provider
        .next()
        .await
        .tools(&[(
            "delegate",
            "task",
            json!({
                "description": "Record the daily tally", "prompt": TASK, "tools": ["write"],
            }),
        )])
        .await;
    let (root, child) = provider.delegated_calls(TASK).await;
    chat_reply(root, &mut reply, "The tally is underway.").await;
    let snapshot = daemon.snapshot(&client, id).await;
    let work = &timeline_items(&snapshot)[0]["work"];
    assert_eq!(work["status"], "waiting");
    let message = work["messageId"].as_i64().unwrap();
    let mut events = daemon.events(&client, id, reply.cursor.unwrap()).await;

    let write = json!({"target":"host", "path": "tally.txt", "content": "14"});
    child
        .tools(&[("write-tally", "write", write.clone())])
        .await;
    let child = provider.next().await;
    assert_eq!(
        fs::read_to_string(workspace.join("tally.txt")).unwrap(),
        "14"
    );
    answer(child, "Recorded the daily tally.").await;
    let report = provider.next().await;
    assert!(
        report
            .last_message()
            .to_string()
            .contains("Recorded the daily tally.")
    );
    report.exhaust_retries(&mut provider).await;
    assert_eq!(
        events.until("error").await["code"],
        "turn_provider_unavailable"
    );

    let retried = client
        .post(format!("{}/bots/{id}/work/{message}/retry", daemon.url))
        .bearer_auth(SETTINGS_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(retried.status(), StatusCode::ACCEPTED);
    let continuation = provider.next().await;
    assert!(
        continuation
            .last_message()
            .to_string()
            .contains("Completed external operations: write (Agent Daemon)")
    );
    fs::write(workspace.join("tally.txt"), "16").unwrap();
    continuation
        .tools(&[("repeat-tally", "write", write)])
        .await;
    let pending = loop {
        let item = events.until("item").await;
        if item["approval"]["status"] == "pending" {
            break item["approval"].clone();
        }
    };
    assert_eq!(pending["outcomeUnknown"], true);
    let approval = pending["id"].as_str().unwrap();
    let denied = client
        .post(format!("{}/bots/{id}/approvals/{approval}", daemon.url))
        .bearer_auth(SETTINGS_TOKEN)
        .json(&json!({"decision": "deny"}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::ACCEPTED);
    let call = provider.next().await;
    assert!(latest_result(&call).contains("denied"));
    answer(call, "The tally has already been recorded.").await;
    assert_eq!(
        events.until("committed").await["text"],
        "The tally has already been recorded."
    );
    assert_eq!(
        fs::read_to_string(workspace.join("tally.txt")).unwrap(),
        "16"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn an_interleaved_report_answers_the_redirect_and_leaves_its_follow_up_open() {
    const A1: &str = "Check the receipt at the north depot.";
    const B1: &str = "Count the crates in transit.";
    const A2: &str = "Use the south depot for the receipt instead.";
    const A3: &str = "Confirm who signed the receipt.";
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let (daemon, _) = start(directory.path(), &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut delegate = async |name: &str, prompt: &str| {
        let mut stream = ReplyStream::new(daemon.send(&client, id, prompt).await);
        provider
            .next()
            .await
            .tools(&[(
                "delegate",
                "task",
                json!({"description":name,"prompt":prompt}),
            )])
            .await;
        let (root, child) = provider.delegated_calls(prompt).await;
        let agent = root.started_agent().to_owned();
        chat_reply(root, &mut stream, "Checking.").await;
        (agent, child)
    };
    let (agent, receipt) = delegate("Receipt", A1).await;
    let (_, crates) = delegate("Crates", B1).await;
    let mut stream = ReplyStream::new(daemon.send(&client, id, A2).await);
    provider
        .next()
        .await
        .tools(&[(
            "redirect",
            "redirect_work",
            json!({"agent":agent,"text":A2,"evidence":A2}),
        )])
        .await;
    chat_reply(provider.next().await, &mut stream, "Updated.").await;
    let mut events = daemon.events(&client, id, stream.cursor.unwrap()).await;
    answer(receipt, "North depot report.").await;
    let redirected = provider.next().await;
    assert!(redirected.last_message().to_string().contains(A2));
    answer(redirected, "The south depot has the receipt.").await;
    let report = provider.next().await;
    assert!(
        report
            .last_message()
            .to_string()
            .contains("south depot has the receipt")
    );
    // The report names A2. Its report-only Turn sends A3 before A1 and A2 settle.
    report
        .tools(&[("follow-up", "message", json!({"agent":agent,"text":A3}))])
        .await;
    let (root, follow_up) = provider.delegated_calls(A3).await;
    answer(root, "Checking the signature.").await;
    assert_eq!(
        events.until("committed").await["text"],
        "Checking the signature."
    );
    let check_work = |snapshot: &Value, expected: [&str; 3]| {
        for (request, status) in [A1, B1, A2].into_iter().zip(expected) {
            let item = timeline_items(snapshot)
                .iter()
                .find(|item| item["message"]["text"] == request)
                .unwrap();
            assert_eq!(item["work"]["status"], status, "{request}");
        }
    };
    check_work(
        &daemon.snapshot(&client, id).await,
        ["completed", "waiting", "waiting"],
    );
    answer(follow_up, "Signed by Dana.").await;
    answer(provider.next().await, "Dana signed.").await;
    assert_eq!(events.until("committed").await["text"], "Dana signed.");
    check_work(
        &daemon.snapshot(&client, id).await,
        ["completed", "waiting", "completed"],
    );
    answer(crates, "Three crates.").await;
    answer(provider.next().await, "Three are in transit.").await;
    assert_eq!(
        events.until("committed").await["text"],
        "Three are in transit."
    );
    check_work(&daemon.snapshot(&client, id).await, ["completed"; 3]);
    daemon.stop().await;
}

#[tokio::test]
async fn interactive_subagent_failures_are_delivered_once_and_retired_from_history() {
    const BRIEF: &str = "Check the north depot and write the receipt.";
    const OTHER: &str = "Count the crates.";
    const CORRECTION: &str = "Use the south depot for the receipt instead.";
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let (daemon, workspace) = start(directory.path(), &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut initial = ReplyStream::new(
        daemon
            .send(&client, id, "Delegate both depot checks.")
            .await,
    );
    provider
        .next()
        .await
        .tools(&[
            (
                "receipt",
                "task",
                json!({"description": "Receipt", "prompt": BRIEF, "tools": ["write"]}),
            ),
            (
                "crates",
                "task",
                json!({"description": "Crates", "prompt": OTHER}),
            ),
        ])
        .await;
    let (mut root, mut receipt, mut crates) = (None, None, None);
    for _ in 0..3 {
        let call = provider.next().await;
        let message = call.last_message();
        if message["role"] == "tool" {
            root = Some(call);
        } else if message.to_string().contains(BRIEF) {
            receipt = Some(call);
        } else {
            assert!(message.to_string().contains(OTHER), "{message}");
            crates = Some(call);
        }
    }
    let root = root.expect("root can acknowledge both delegations");
    let receipt_id = root
        .chat_messages()
        .iter()
        .filter_map(|m| m["content"].as_str())
        .find(|text| text.contains("on \"Receipt\""))
        .and_then(|text| text.split('`').nth(1))
        .expect("Rig returned the Receipt Subagent ID")
        .to_owned();
    chat_reply(root, &mut initial, "Both checks are running.").await;

    let mut correction = ReplyStream::new(daemon.send(&client, id, CORRECTION).await);
    provider
        .next()
        .await
        .tools(&[(
            "correct",
            "redirect_work",
            json!({
                "agent": receipt_id, "text": CORRECTION, "evidence": CORRECTION,
            }),
        )])
        .await;
    chat_reply(
        provider.next().await,
        &mut correction,
        "The receipt now uses the south depot.",
    )
    .await;
    receipt
        .expect("Receipt Subagent started")
        .tools(&[(
            "record",
            "write",
            json!({
                "target":"host",
                "path": "receipt.txt", "content": "fixture receipt",
            }),
        )])
        .await;
    let receipt = provider.next().await;
    assert!(receipt.body["messages"].to_string().contains(CORRECTION));
    assert!(
        !workspace.join("receipt.txt").exists(),
        "obsolete write returned after redirect_work acceptance must be skipped under BS-08"
    );
    receipt
        .tools(&[(
            "record_corrected",
            "write",
            json!({
                "target":"host",
                "path": "receipt.txt", "content": "fixture receipt",
            }),
        )])
        .await;
    let receipt = provider.next().await;
    assert_eq!(
        fs::read_to_string(workspace.join("receipt.txt")).unwrap(),
        "fixture receipt"
    );
    let token = super::host_tools::pair(&daemon, &client, "Report desktop").await;
    let mut alerts = daemon.notifications(&client, &token).await;
    let mut reports = daemon.events(&client, id, correction.cursor.unwrap()).await;
    receipt.exhaust_retries(&mut provider).await;
    let report = provider.next().await;
    let messages = report.body["messages"].to_string();
    assert!(messages.contains("Failed:"));
    super::assert_secret_free(messages.as_bytes());
    answer(report, "The receipt check failed.").await;
    assert_eq!(
        reports.until("committed").await["text"],
        "The receipt check failed."
    );
    let snapshot = daemon.snapshot(&client, id).await;
    let items = timeline_items(&snapshot);
    assert_eq!(items[0]["work"]["status"], "waiting");
    let handled = items
        .iter()
        .find(|item| item["message"]["text"] == CORRECTION)
        .unwrap();
    assert_eq!(handled["work"]["status"], "completed");
    assert!(handled["work"]["problem"].is_null());
    let message = handled["work"]["messageId"].as_i64().unwrap();
    assert_eq!(
        daemon.retry_work(&client, id, message).await,
        StatusCode::CONFLICT
    );
    let notice = alerts.expect("device_notification").await;
    assert_eq!(notice["kind"], "background_result");
    assert_eq!(notice["bot"], id);
    assert_eq!(notice["destination"], "conversation");
    crates.expect("Crates Subagent started").finish().await;
    let report = provider.next().await;
    assert_eq!(
        report.body["messages"]
            .to_string()
            .matches("Failed:")
            .count(),
        1,
        "the earlier failure must not reappear in the second report's Turn"
    );
    answer(report, "The crate count failed.").await;

    assert_eq!(
        reports.until("committed").await["text"],
        "The crate count failed."
    );
    let snapshot = daemon.snapshot(&client, id).await;
    let items = timeline_items(&snapshot);
    assert!(items.iter().all(|item| {
        matches!(
            item["kind"].as_str(),
            Some("message" | "approval" | "credential_request")
        )
    }));
    let original = items
        .iter()
        .find(|item| item["message"]["text"] == "Delegate both depot checks.")
        .expect("the original delegation request is in the timeline");
    assert_eq!(original["work"]["status"], "completed");
    assert!(original["work"]["problem"].is_null());
    let message = original["work"]["messageId"].as_i64().unwrap();
    assert_eq!(
        daemon.retry_work(&client, id, message).await,
        StatusCode::CONFLICT
    );
    assert_eq!(
        alerts.expect("device_notification").await["kind"],
        "background_result"
    );
    let latest = items
        .last()
        .expect("the Bot's explanation is in the timeline");
    assert_eq!(latest["message"]["text"], "The crate count failed.");
    let page = timeline_page_before(&daemon, &client, id, timeline_position(latest) + 1).await;
    assert_eq!(timeline_items(&page), std::slice::from_ref(latest));

    let mut replay = daemon.events(&client, id, 0).await;
    loop {
        let (event, data) = replay.next().await.expect("Conversation replay");
        assert_ne!(event, "error");
        if event == "item" {
            assert!(matches!(
                data["kind"].as_str(),
                Some("message" | "approval" | "credential_request")
            ));
        }
        if event == "committed" && data["text"] == "The crate count failed." {
            break;
        }
    }
    daemon.stop().await;

    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let daemon = Daemon::start(&db, &provider).await;
    let mut stream = ReplyStream::new(daemon.send(&client, id, "What can I do next?").await);
    let next = provider.next().await;
    assert!(
        next.chat_messages().iter().all(|message| {
            message["role"] != "assistant" || !message["content"].to_string().contains("Failed:")
        }),
        "daemon-written failures must not be restored as assistant history"
    );
    chat_reply(next, &mut stream, "You can retry the crate count.").await;
    daemon.stop().await;
}
