use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::time::timeout;

use super::{
    DEADLINE, Daemon, Provider, ReplyStream, bot_id, chat_reply, http_client, settings_json,
    host_tools::latest_result, timeline_items,
};

async fn status_frame(stream: &mut ReplyStream) -> Value {
    timeout(DEADLINE, async {
        loop {
            let (event, data) = stream.next_frame().await.expect("Conversation stream is open");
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
    let phrase = format!("  Checking\r\nreports with {secret} {}  ", "🧪".repeat(100));
    call.tools(&[("show-phase", "set_status", json!({"text": phrase}))])
        .await;
    let continuation = provider.next().await;
    assert_eq!(latest_result(&continuation), "OK");

    let status = status_frame(&mut live).await;
    let text = status["text"].as_str().unwrap();
    assert!(text.starts_with("Checking reports with [redacted] "));
    assert_eq!(text.chars().count(), 80);
    let snapshot = daemon.snapshot(&client, bot).await;
    assert_eq!(snapshot["activityStatus"], status);
    assert_eq!(snapshot["cursor"], before["cursor"]);
    assert!(timeline_items(&snapshot)
        .iter()
        .all(|item| item["kind"] == "message"));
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
