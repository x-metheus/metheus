use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::time::timeout;

use super::{
    DEADLINE, Daemon, Provider, ReplyStream, bot_id, chat_reply, host_tools::latest_result,
    http_client, settings_json, timeline_items, transcript, turn_id,
};

async fn status_frame(stream: &mut ReplyStream) -> Value {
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

#[tokio::test]
async fn set_status_is_scrubbed_and_synced_without_advancing_the_durable_cursor() {
    let mut provider = Provider::start().await;
    let profile = tempfile::tempdir().unwrap();
    let db = profile.path().join(".metheus/metheus.sqlite3");
    let daemon = Daemon::start(&db, &provider).await;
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
    let before = daemon.snapshot(&client, bot).await;
    let call = super::tool_discovery_search::load_native(&mut provider, call, "set_status").await;
    let phrase = format!("  Checking\r\nreports with {secret} {}  ", "🧪".repeat(100));
    call.tools(&[("show-phase", "set_status", json!({"text": phrase}))])
        .await;
    let continuation = provider.next().await;
    assert_eq!(latest_result(&continuation), "OK");

    // Observe the Daemon independently, before this subscriber consumes the update.
    let snapshot = daemon.snapshot(&client, bot).await;
    assert_eq!(snapshot["work"][0]["status"], "running");
    assert_eq!(timeline_items(&snapshot).len(), 1);
    assert_eq!(snapshot["provisional"], json!([]));
    let status = status_frame(&mut live).await;
    let text = status["text"].as_str().unwrap();
    assert!(text.starts_with("Checking reports with [redacted] "));
    assert_eq!(text.chars().count(), 80);
    assert_eq!(snapshot["activityStatus"], status);
    assert_eq!(snapshot["cursor"], before["cursor"]);
    assert!(
        timeline_items(&snapshot)
            .iter()
            .all(|item| item["kind"] == "message")
    );
    let cursor = snapshot["cursor"].as_str().unwrap().parse().unwrap();
    let mut joined = daemon.events(&client, bot, cursor).await;
    assert_eq!(status_frame(&mut joined).await, status);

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
    let progress = "I found two inconsistent totals.";
    call.text(progress).await;
    call.tools(&[
        (
            "phase-1",
            "set_status",
            json!({"text": "Checking the totals"}),
        ),
        (
            "phase-2",
            "set_status",
            json!({"text": "Checking the footnotes"}),
        ),
    ])
    .await;

    let status = status_frame(&mut live).await;
    let snapshot = daemon.snapshot(&client, bot).await;
    let fragment = reply.expect("fragment").await;
    let interim = reply.expect("committed").await;
    let interim_id = reply.cursor.expect("Interim Reply has a durable event ID");
    assert_eq!(interim["interim"], true);
    assert_eq!(interim["segment"], fragment["segment"]);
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
    assert_eq!(
        joined.expect("fragment_discarded").await,
        json!({
            "turnId": turn_id(&interim), "segment": 0
        })
    );

    let continuation = provider.next().await;
    assert_eq!(
        continuation.body["messages"]
            .to_string()
            .matches(progress)
            .count(),
        1
    );
    assert_eq!(latest_result(&continuation), "OK");
    continuation.text("Still working").await;
    continuation
        .tools(&[(
            "phase-3",
            "set_status",
            json!({"text": "Checking references"}),
        )])
        .await;
    let suppressed = reply.expect("fragment").await;
    assert_eq!(suppressed["segment"], 1);
    assert_eq!(turn_id(&suppressed), turn_id(&interim));
    let discarded = reply.expect("fragment_discarded").await;
    assert_eq!(joined.expect_reply("fragment").await, suppressed);
    assert_eq!(joined.expect_reply("fragment_discarded").await, discarded);
    assert_eq!(
        discarded,
        json!({"turnId": turn_id(&interim), "segment": 1})
    );

    let call = provider.next().await;
    call.text(" Checking quotations ").await;
    call.tools(&[
        (
            "phase-4",
            "set_status",
            json!({"text": "  Checking quotations"}),
        ),
        ("phase-5", "set_status", json!({"text": "Finishing"})),
    ])
    .await;
    assert_eq!(reply.expect("fragment").await["segment"], 2);
    assert_eq!(reply.expect("fragment_discarded").await["segment"], 2);
    provider.next().await.finish().await;
    let settled = reply.expect("settled").await;
    assert_eq!(turn_id(&settled), turn_id(&interim));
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
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER refuse_assistant_insert BEFORE INSERT ON messages
         WHEN NEW.role = 1 BEGIN SELECT RAISE(ABORT, 'test storage failure'); END;",
        )
        .unwrap();
    call.text("I have a finding.").await;
    call.tools(&[
        (
            "phase-1",
            "set_status",
            json!({"text": "This tool must not start"}),
        ),
        (
            "phase-2",
            "set_status",
            json!({"text": "Nor should its sibling"}),
        ),
    ])
    .await;
    let fragment = reply.expect("fragment").await;
    let error = reply.expect("error").await;
    assert_eq!(error["code"], "turn_result_unsaved");
    assert_eq!(turn_id(&error), turn_id(&fragment));
    assert!(reply.next().await.is_none());
    loop {
        let (event, data) = live.next_frame().await.unwrap();
        assert_ne!(
            event, "activity_status",
            "a sibling ran before the commit: {data}"
        );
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
    call.text("I have enough information to draft the summary.")
        .await;
    call.tools(&[
        (
            "phase-1",
            "set_status",
            json!({"text": "Preparing summary"}),
        ),
        (
            "phase-2",
            "set_status",
            json!({"text": "Preparing question"}),
        ),
    ])
    .await;
    reply.expect("fragment").await;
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
