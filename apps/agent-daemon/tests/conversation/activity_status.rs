use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::time::timeout;

use super::{
    DEADLINE, Daemon, Provider, ReplyStream, bot_id, chat_reply, host_tools::latest_result,
    http_client, settings_json, timeline_items, transcript, turn_id,
};

// Protocol 15 requires snapshot text and treats null live text as a matching clear.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyPhrase {
    turn_id: String,
    text: String,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacySnapshot {
    activity_status: Option<LegacyPhrase>,
}

impl LegacySnapshot {
    fn apply(&mut self, update: &Value) {
        if update["text"].is_string() {
            self.activity_status = Some(serde_json::from_value(update.clone()).unwrap());
        } else if self
            .activity_status
            .as_ref()
            .is_some_and(|phrase| phrase.turn_id == update["turnId"])
        {
            self.activity_status = None;
        }
    }

    fn label(&self) -> &str {
        self.activity_status
            .as_ref()
            .map_or("Working…", |phrase| phrase.text.as_str())
    }
}

pub(super) async fn status_frame(stream: &mut ReplyStream) -> Value {
    timeout(DEADLINE, async {
        loop {
            let (event, data) = stream
                .next_frame()
                .await
                .expect("Conversation stream is open");
            if event == "activity_status" {
                return data;
            }
        }
    })
    .await
    .expect("Activity Status frame")
}

// First dispatch is durable but not yet part of the conversation protocol.
// The provider can receive a request before its Started observer commits.
pub(super) async fn expect_running_dispatch(db: &std::path::Path, awaiting: bool) {
    let db = rusqlite::Connection::open(db).unwrap();
    timeout(DEADLINE, async {
        loop {
            let matches: bool = db
                .query_row(
                    "SELECT status = 'running' AND awaiting_first_dispatch = ?1
                 FROM conversation_work ORDER BY message_id DESC LIMIT 1",
                    [awaiting],
                    |row| row.get(0),
                )
                .unwrap();
            if matches {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("running work reached its expected dispatch state");
}

#[tokio::test]
async fn a_provider_retry_never_reopens_first_dispatch() {
    let mut provider = Provider::start().await;
    let profile = tempfile::tempdir().unwrap();
    let db = profile.path().join(".metheus/metheus.sqlite3");
    let daemon = Daemon::start(&db, &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let mut reply = ReplyStream::new(
        daemon
            .send(&client, bot_id(&bot), "Review the draft.")
            .await,
    );
    let first = provider.next().await;
    expect_running_dispatch(&db, false).await;
    rusqlite::Connection::open(&db).unwrap().execute_batch(
        "CREATE TRIGGER reject_second_dispatch_update BEFORE UPDATE OF awaiting_first_dispatch ON conversation_work
         WHEN NEW.status = 'running' BEGIN SELECT RAISE(ABORT, 'duplicate acknowledgment'); END;",
    ).unwrap();
    first.server_error().await;
    let retry = provider.next().await;
    expect_running_dispatch(&db, false).await;
    chat_reply(retry, &mut reply, "Reviewed.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_failed_dispatch_write_fails_the_turn_without_publishing_a_reply() {
    let provider = Provider::start().await;
    let profile = tempfile::tempdir().unwrap();
    let db = profile.path().join(".metheus/metheus.sqlite3");
    let daemon = Daemon::start(&db, &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    rusqlite::Connection::open(&db).unwrap().execute_batch(
        "CREATE TRIGGER refuse_dispatch BEFORE UPDATE OF awaiting_first_dispatch ON conversation_work
         WHEN NEW.status = 'running' BEGIN SELECT RAISE(ABORT, 'test storage failure'); END;",
    ).unwrap();
    let mut reply = ReplyStream::new(daemon.send(&client, bot, "Review the draft.").await);
    let error = reply.expect("error").await;
    assert_eq!(error["code"], "turn_result_unsaved");
    assert_eq!(
        timeline_items(&daemon.snapshot(&client, bot).await).len(),
        1
    );
    daemon.stop().await;
}

#[tokio::test]
async fn thinking_and_scrubbed_search_sync_without_advancing_the_durable_cursor() {
    let mut provider = Provider::start().await;
    let profile = tempfile::tempdir().unwrap();
    let db = profile.path().join(".metheus/metheus.sqlite3");
    let daemon = super::web_search::configured(&db, &provider).await;
    super::host_tools::set_permissions(
        &daemon,
        json!({"mode":"run_all", "alwaysAsk":["Ask before Web Search"], "allowWithoutAsking":[]}),
    )
    .await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let secret = "activity-fixture-token";
    settings_json(
        client
            .post(format!("{}/settings/credential-vault", daemon.url))
            .json(&json!({
                "kind": "api_token", "name": "Reports token", "allowedHosts": ["example.com"],
                "fields": [{"name": "token", "value": secret}],
            }))
            .send()
            .await
            .unwrap(),
        StatusCode::CREATED,
    )
    .await;

    let mut live = daemon.events(&client, bot, 0).await;
    assert!(status_frame(&mut live).await.is_null());
    let mut reply = ReplyStream::new(daemon.send(&client, bot, "Check the report.").await);
    let call = provider.next().await;
    let thinking = status_frame(&mut live).await;
    let before = daemon.snapshot(&client, bot).await;
    assert_eq!(
        thinking,
        json!({"turnId":thinking["turnId"],"text":null,"kind":"thinking"})
    );
    assert_eq!(before["activityStatus"], Value::Null);
    let mut legacy: LegacySnapshot = serde_json::from_value(before.clone()).unwrap();
    assert_eq!(legacy.label(), "Working…");
    assert_eq!(
        before["activityStep"],
        json!({"turnId":thinking["turnId"],"kind":"thinking"})
    );
    let mut initial = daemon.events(&client, bot, 0).await;
    assert_eq!(status_frame(&mut initial).await, thinking);
    let call = super::tool_discovery_search::load_native(&mut provider, call, "web_search").await;
    let phrase = format!("  Checking\r\nreports with {secret} {}  ", "🧪".repeat(100));
    call.tools(&[(
        "search",
        "web_search",
        json!({"query":"reports", "purpose": phrase}),
    )])
    .await;
    assert_eq!(
        status_frame(&mut live).await,
        json!({"turnId":thinking["turnId"],"kind":"searching","text":null})
    );

    // The search kind precedes asynchronous scrubbing. Observe the phrase in a
    // separate snapshot before this subscriber consumes the corresponding update.
    let snapshot = timeout(DEADLINE, async {
        loop {
            let snapshot = daemon.snapshot(&client, bot).await;
            if snapshot["activityStatus"]["text"].is_string() {
                break snapshot;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("scrubbed Activity Status in the Conversation Snapshot");
    assert_eq!(snapshot["work"][0]["status"], "running");
    assert_eq!(timeline_items(&snapshot).len(), 1);
    assert_eq!(snapshot["provisional"], json!([]));
    let status = status_frame(&mut live).await;
    let text = status["text"].as_str().unwrap();
    assert!(text.starts_with("Checking reports with [redacted] "));
    assert_eq!(text.chars().count(), 80);
    assert_eq!(snapshot["activityStatus"], status);
    legacy.apply(&status);
    assert_eq!(legacy.label(), text);
    let mut restored: LegacySnapshot = serde_json::from_value(snapshot.clone()).unwrap();
    assert_eq!(restored.label(), text);
    assert_eq!(snapshot["cursor"], before["cursor"]);
    assert!(
        timeline_items(&snapshot)
            .iter()
            .all(|item| item["kind"] == "message")
    );
    let cursor = snapshot["cursor"].as_str().unwrap().parse().unwrap();
    let mut joined = daemon.events(&client, bot, cursor).await;
    assert_eq!(status_frame(&mut joined).await, status);

    let review = super::host_tools::review(
        &mut provider,
        r#"{"always_ask":"match","allow_without_asking":"no_match"}"#,
    )
    .await;
    assert_eq!(
        review["proposed_call"]["arguments"],
        json!({"query":"reports","provider":"brave"})
    );
    let approval = super::host_tools::approval(&mut live).await;
    let id = approval["id"].as_str().unwrap();
    let response = client
        .post(format!("{}/bots/{bot}/approvals/{id}", daemon.url))
        .bearer_auth(super::SETTINGS_TOKEN)
        .json(&json!({"decision":"deny"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let continuation = provider.next().await;
    assert!(latest_result(&continuation).contains("denied"));
    let resumed = status_frame(&mut live).await;
    assert_eq!(resumed, thinking);
    assert_eq!(status_frame(&mut joined).await, thinking);
    restored.apply(&resumed);
    assert_eq!(restored.label(), "Working…");
    chat_reply(continuation, &mut reply, "The report is ready.").await;
    let cleared = json!({"turnId": status["turnId"], "text": null});
    assert_eq!(status_frame(&mut live).await, cleared);
    assert_eq!(status_frame(&mut joined).await, cleared);
    let done = daemon.snapshot(&client, bot).await;
    assert!(done["activityStatus"].is_null());
    assert!(!done.to_string().contains("Checking reports"));
    let mut reopened = daemon.events(&client, bot, 0).await;
    assert!(status_frame(&mut reopened).await.is_null());
    daemon.stop().await;

    let db = rusqlite::Connection::open(db).unwrap();
    let persisted: i64 = db
        .query_row(
            "SELECT (SELECT count(*) FROM conversation_events WHERE name = 'activity_status' OR data LIKE ?1)
                  + (SELECT count(*) FROM conversation_timeline WHERE data LIKE ?1)",
            [format!("%{secret}%")],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(persisted, 0);
}

#[tokio::test]
async fn an_interim_reply_is_durable_before_fast_siblings_and_an_empty_final_step_settles() {
    let mut provider = Provider::start().await;
    let profile = tempfile::tempdir().unwrap();
    let db = profile.path().join(".metheus/metheus.sqlite3");
    let daemon = Daemon::start(&db, &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let mut live = daemon.events(&client, bot, 0).await;
    assert!(status_frame(&mut live).await.is_null());
    let mut reply = ReplyStream::new(daemon.send(&client, bot, "Review the draft.").await);
    let call = provider.next().await;
    assert_eq!(status_frame(&mut live).await["kind"], "thinking");
    let progress = "I found two inconsistent totals.";
    call.text_and_tools(
        progress,
        &[
            ("unmapped", "vault_list", json!({})),
            // No query. Rig refuses this call before Started.
            ("refused", "web_search", json!({"purpose":"Must not win"})),
            (
                "phase-1",
                "web_fetch",
                json!({"url": "invalid", "purpose": "Checking the totals"}),
            ),
            (
                "phase-2",
                "web_fetch",
                json!({"url": "invalid", "purpose": "Checking the footnotes"}),
            ),
        ],
    )
    .await;

    let status = status_frame(&mut live).await;
    assert_eq!(status["kind"], "reading");
    let snapshot = daemon.snapshot(&client, bot).await;
    let interim = reply.expect("committed").await;
    let interim_id = reply.cursor.expect("Interim Reply has a durable event ID");
    assert_eq!(interim["interim"], true);
    assert_eq!(interim["segment"], 0);
    assert_eq!(interim["text"], progress);
    assert_eq!(turn_id(&interim), turn_id(&status));
    let [_, message] = timeline_items(&snapshot) else {
        panic!("expected one Interim Reply")
    };
    assert_eq!(message["kind"], "message");
    assert_eq!(message["settled"], true);
    assert_eq!(message["message"]["id"], interim["id"]);
    assert_eq!(message["message"]["text"], progress);
    assert_eq!(snapshot["provisional"], json!([]));
    assert_eq!(snapshot["work"][0]["status"], "running");
    let cursor = snapshot["cursor"].as_str().unwrap().parse().unwrap();
    let mut joined = daemon.events(&client, bot, cursor).await;

    let continuation = provider.next().await;
    assert_eq!(
        continuation.body["messages"]
            .to_string()
            .matches(progress)
            .count(),
        1
    );
    continuation
        .text_and_tools(
            "Still working",
            &[(
                "phase-3",
                "web_fetch",
                json!({"url":"invalid", "purpose": "Still working"}),
            )],
        )
        .await;

    let call = provider.next().await;
    call.text_and_tools(
        " Checking quotations ",
        &[
            (
                "phase-4",
                "web_fetch",
                json!({"url":"invalid", "purpose": "Finishing"}),
            ),
            (
                "phase-5",
                "web_fetch",
                json!({"url":"invalid", "purpose": "  Checking quotations"}),
            ),
        ],
    )
    .await;
    provider.next().await.finish().await;
    let settled = reply.expect("settled").await;
    assert_eq!(turn_id(&settled), turn_id(&interim));
    assert_eq!(joined.expect_reply("settled").await, settled);
    assert!(reply.next().await.is_none());
    let snapshot = daemon.snapshot(&client, bot).await;
    assert_eq!(snapshot["items"][0]["work"]["status"], "completed");
    assert!(snapshot["activityStatus"].is_null());
    assert_eq!(
        transcript(&daemon.read(&client, bot).await),
        [("user", "Review the draft."), ("assistant", progress)]
    );
    daemon.stop().await;

    let daemon = Daemon::start(&db, &provider).await;
    let mut replay = daemon.events(&client, bot, 0).await;
    assert!(status_frame(&mut replay).await.is_null());
    assert_eq!(replay.expect_reply("committed").await, interim);
    assert_eq!(replay.cursor, Some(interim_id));
    let mut reply = ReplyStream::new(daemon.send(&client, bot, "What did you find?").await);
    let call = provider.next().await;
    assert_eq!(
        call.body["messages"].to_string().matches(progress).count(),
        1
    );
    chat_reply(call, &mut reply, "Two inconsistent totals.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn steer_keeps_an_accepted_interim_reply_but_never_publishes_a_plain_draft() {
    let mut provider = Provider::start().await;
    let profile = tempfile::tempdir().unwrap();
    let db = profile.path().join(".metheus/metheus.sqlite3");
    let daemon = Daemon::start(&db, &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let mut first = ReplyStream::new(daemon.send(&client, bot, "Review the totals.").await);
    let call = provider.next().await;
    let mut second = ReplyStream::new(daemon.send(&client, bot, "Include tax.").await);
    call.text_and_tools("Checking tax.", &[("list", "vault_list", json!({}))])
        .await;
    let interim = first.expect("committed").await;
    assert_eq!(interim["interim"], true);
    assert_eq!(interim["text"], "Checking tax.");

    let call = provider.next().await;
    let mut third = ReplyStream::new(daemon.send(&client, bot, "Exclude shipping.").await);
    call.text("Total is 15.").await;
    let continuation = provider.next().await;
    let messages = continuation.chat_messages();
    let replies = messages
        .iter()
        .filter(|item| item["role"] == "assistant")
        .collect::<Vec<_>>();
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0]["content"], "Checking tax.");
    assert_eq!(replies[0]["tool_calls"][0]["id"], "list");
    assert!(messages.iter().any(|item| item["tool_call_id"] == "list"));
    assert_eq!(
        replies[1]["content"],
        "[Unsent draft. The user never saw this reply.]\nTotal is 15."
    );
    continuation.text("Total is 12.").await;
    for stream in [&mut first, &mut second, &mut third] {
        let reply = stream.expect("committed").await;
        assert_eq!(reply["text"], "Total is 12.");
        assert_eq!(turn_id(&reply), turn_id(&interim));
        assert!(stream.next().await.is_none());
    }
    assert_eq!(
        transcript(&daemon.read(&client, bot).await),
        [
            ("user", "Review the totals."),
            ("user", "Include tax."),
            ("assistant", "Checking tax."),
            ("user", "Exclude shipping."),
            ("assistant", "Total is 12.")
        ]
    );
    daemon.stop().await;
}

#[tokio::test]
async fn a_failed_interim_write_stops_the_turn_before_sibling_tools_run() {
    let mut provider = Provider::start().await;
    let profile = tempfile::tempdir().unwrap();
    let db = profile.path().join(".metheus/metheus.sqlite3");
    let daemon = Daemon::start(&db, &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let mut live = daemon.events(&client, bot, 0).await;
    assert!(status_frame(&mut live).await.is_null());
    let mut reply = ReplyStream::new(daemon.send(&client, bot, "Review the draft.").await);
    let call = provider.next().await;
    let thinking = status_frame(&mut live).await;
    assert_eq!(thinking["kind"], "thinking");
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER refuse_assistant_insert BEFORE INSERT ON messages
         WHEN NEW.role = 1 BEGIN SELECT RAISE(ABORT, 'test storage failure'); END;",
        )
        .unwrap();
    call.text_and_tools(
        "I have a finding.",
        &[
            (
                "phase-1",
                "web_fetch",
                json!({"url":"invalid", "purpose": "This tool must not start"}),
            ),
            (
                "phase-2",
                "web_fetch",
                json!({"url":"invalid", "purpose": "Nor should its sibling"}),
            ),
        ],
    )
    .await;
    let error = reply.expect("error").await;
    assert_eq!(error["code"], "turn_result_unsaved");
    assert!(reply.next().await.is_none());
    loop {
        let (event, data) = live.next_frame().await.unwrap();
        if event == "activity_status" {
            assert_eq!(
                data,
                json!({"turnId":thinking["turnId"],"text":null}),
                "a sibling ran before the commit"
            );
        }
        if event == "error" {
            assert_eq!(data, error);
            break;
        }
    }
    assert_eq!(
        timeline_items(&daemon.snapshot(&client, bot).await).len(),
        1
    );
    assert!(provider.calls.try_recv().is_err());
    daemon.stop().await;
}

#[tokio::test]
async fn a_question_stays_staged_through_an_interim_reply_and_commits_without_final_text() {
    let mut provider = Provider::start().await;
    let profile = tempfile::tempdir().unwrap();
    let db = profile.path().join(".metheus/metheus.sqlite3");
    let daemon = Daemon::start(&db, &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let mut reply = ReplyStream::new(daemon.send(&client, bot, "Ask me about the draft.").await);
    provider
        .next()
        .await
        .tools(&[(
            "question",
            "ask_question",
            json!({"questions": [
                {"id": "title", "prompt": "What is the title?", "kind": "text"}
            ]}),
        )])
        .await;
    let call = provider.next().await;
    call.text_and_tools(
        "I have enough information to draft the summary.",
        &[
            (
                "phase-1",
                "web_fetch",
                json!({"url":"invalid", "purpose": "Preparing summary"}),
            ),
            (
                "phase-2",
                "web_fetch",
                json!({"url":"invalid", "purpose": "Preparing question"}),
            ),
        ],
    )
    .await;
    let interim = reply.expect("committed").await;
    assert_eq!(interim["interim"], true);
    assert_eq!(interim["segment"], 1);
    assert!(interim.get("cards").is_none());
    let waiting = daemon.snapshot(&client, bot).await;
    assert_eq!(timeline_items(&waiting).len(), 2);
    assert!(
        timeline_items(&waiting)[1]["message"]
            .get("cards")
            .is_none()
    );

    provider.next().await.finish().await;
    let terminal = reply.expect("committed").await;
    assert_eq!(turn_id(&terminal), turn_id(&interim));
    assert!(terminal.get("interim").is_none());
    assert_eq!(terminal["text"], "");
    assert_eq!(
        terminal["cards"][0]["questions"][0]["prompt"],
        "What is the title?"
    );
    assert!(reply.next().await.is_none());
    daemon.stop().await;
}
