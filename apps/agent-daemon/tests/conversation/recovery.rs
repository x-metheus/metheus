use super::{
    CHAT_PATH, Daemon, Provider, ProviderCall, REPLACEMENT_KEY, ReplyStream, bot_id, chat_reply,
    http_client, provision_settings, put_settings, settings_command, transcript,
};
use reqwest::StatusCode;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::timeout;

impl Daemon {
    pub(super) async fn restart(
        self,
        home: &super::steer::RecoveryHome,
        provider: &Provider,
    ) -> Self {
        self.stop().await;
        Self::start(&home.db, provider).await
    }
}

impl super::steer::DeviceSender {
    pub(super) async fn send_http(
        &self,
        daemon: &Daemon,
        client: &reqwest::Client,
        bot: &str,
        text: &str,
    ) -> reqwest::Response {
        daemon
            .send_as(client, bot, text, &self.token)
            .await
            .error_for_status()
            .unwrap()
    }
}

impl ReplyStream {
    pub(super) async fn expect_reply(&mut self, name: &str) -> Value {
        loop {
            let (event, data) = self.next().await.expect("expected a reply event");
            if event != "item" {
                assert_eq!(event, name);
                return data;
            }
        }
    }

    async fn expect_work(&mut self, message: i64, status: &str) -> Value {
        loop {
            let mut item = self.expect("item").await;
            if let Some(work) = item.get_mut("work") {
                assert_eq!(work["messageId"], message, "{work}");
                assert_eq!(work["status"], status, "{work}");
                return work.take();
            }
        }
    }
}

async fn delegate(provider: &mut Provider, prompt: &str) -> (ProviderCall, ProviderCall) {
    provider
        .next()
        .await
        .tools(&[(
            "delegate",
            "task",
            json!({"description": "Read first swatch", "prompt": prompt}),
        )])
        .await;
    provider.delegated_calls(prompt).await
}

impl Provider {
    pub(super) async fn delegated_calls(&mut self, prompt: &str) -> (ProviderCall, ProviderCall) {
        let first = self.next().await;
        let second = self.next().await;
        let (root, child) = if first.last_message()["role"] == "tool" {
            (first, second)
        } else {
            (second, first)
        };
        assert!(child.last_message().to_string().contains(prompt));
        (root, child)
    }
}

#[tokio::test]
async fn paired_senders_can_interrupt_an_open_call_and_reconnect_after_restart() {
    let mut provider = Provider::start().await;
    let home = super::steer::RecoveryHome::new();
    let store = home.open();
    let laptop = super::steer::DeviceSender::pair(&store, "Laptop").await;
    let phone = super::steer::DeviceSender::pair(&store, "Phone").await;
    assert_ne!(laptop.id, phone.id);
    drop(store);
    let client = http_client();
    let daemon = Daemon::start(&home.db, &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let first = laptop
        .send_http(&daemon, &client, id, "Read the label.")
        .await;
    let held = provider.next().await;
    let second = phone.send_http(&daemon, &client, id, "The blue one.").await;
    let history = daemon.read(&client, id).await;
    assert_eq!(
        transcript(&history),
        [("user", "Read the label."), ("user", "The blue one.")]
    );
    assert!(!held.response.is_closed());
    drop((first, second));
    let daemon = daemon.restart(&home, &provider).await;
    held.cancelled().await;
    assert_eq!(daemon.read(&client, id).await, history);
    let _follow_up = phone.send_http(&daemon, &client, id, "Thanks.").await;
}

#[tokio::test]
async fn restart_resumes_queued_work_and_requires_explicit_retry_of_unanswered_work() {
    let mut provider = Provider::start().await;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("conversation/.metheus/metheus.sqlite3");
    provision_settings(&db);
    let client = http_client();
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);

    let mut completed = ReplyStream::new(daemon.send(&client, id, "Remember teal.").await);
    chat_reply(provider.next().await, &mut completed, "Teal recorded.").await;
    let baseline = completed.cursor.unwrap();

    let active = daemon.send(&client, id, "Check the first swatch.").await;
    // Keep the root model request in flight across shutdown. An open wait would
    // release immediately and dispatch the second message before the restart.
    let (root, child) = delegate(&mut provider, "Inspect swatch A.").await;

    let token = super::host_tools::pair(&daemon, &client, "Swatches").await;
    let note = super::attachments::stage(
        &daemon,
        &client,
        id,
        &token,
        "swatch.txt",
        "Violet sample B.",
    )
    .await;
    // Stop the second database at the boundary after the main commit. Neither
    // cancellation nor startup cleanup can discard the queued turn's original.
    let knowledge = db.with_file_name("knowledge.db");
    rusqlite::Connection::open(&knowledge)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER stop_projection BEFORE INSERT ON document_messages
         BEGIN SELECT RAISE(ABORT, 'interrupted projection'); END;",
        )
        .unwrap();
    let queued = client
        .post(format!("{}/bots/{id}/messages", daemon.url))
        .json(&json!({"text":"Check the second swatch.", "attachments":[note]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    client
        .delete(format!(
            "{}/bots/{id}/uploads/{}",
            daemon.url,
            note["id"].as_str().unwrap()
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let before = daemon.read(&client, id).await;
    let active_id = before["messages"][2]["id"].as_i64().unwrap();
    let queued_id = before["messages"][3]["id"].as_i64().unwrap();
    let mut events = daemon.events(&client, id, baseline).await;
    let completed_id = before["messages"][0]["id"].as_i64().unwrap();
    events.expect_work(completed_id, "completed").await;
    events.expect_work(active_id, "queued").await;
    events.expect_work(active_id, "running").await;
    events.expect_work(queued_id, "queued").await;
    let before_restart = events.cursor.unwrap();
    daemon.stop().await;
    drop((active, queued, child, root, events));
    let pending = || {
        rusqlite::Connection::open(&db)
            .unwrap()
            .query_row(
                "SELECT count(*) FROM pending_library_submissions WHERE message_id=?1",
                [queued_id],
                |row| row.get::<_, usize>(0),
            )
            .unwrap()
    };
    assert_eq!(pending(), 1);
    {
        let index = rusqlite::Connection::open(&knowledge).unwrap();
        assert_eq!(
            index
                .query_row("SELECT count(*) FROM documents", [], |row| row
                    .get::<_, usize>(0))
                .unwrap(),
            0
        );
        index.execute_batch("DROP TRIGGER stop_projection").unwrap();
    }
    let daemon = Daemon::launch(settings_command(&db, &provider)).await;
    assert_eq!(pending(), 0);
    assert_eq!(
        rusqlite::Connection::open(&knowledge)
            .unwrap()
            .query_row("SELECT message_id FROM document_messages", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        queued_id
    );
    let mut events = daemon.events(&client, id, before_restart).await;
    events.expect_work(active_id, "interrupted").await;
    assert_eq!(
        events.expect_work(queued_id, "queued").await["reason"],
        "provider_unconfigured"
    );
    assert_eq!(daemon.read(&client, id).await, before);
    let awaiting = |message_id: i64| {
        rusqlite::Connection::open(&db)
            .unwrap()
            .query_row(
                "SELECT awaiting_first_dispatch FROM conversation_work WHERE message_id = ?1",
                [message_id],
                |row| row.get::<_, bool>(0),
            )
            .unwrap()
    };
    assert!(!awaiting(active_id));
    assert!(awaiting(queued_id));
    put_settings(
        &client,
        &daemon,
        json!({"provider": "openai", "model": "recovery-model", "apiKey": REPLACEMENT_KEY}),
        StatusCode::OK,
    )
    .await;
    let call = provider.next().await;
    call.assert_request(CHAT_PATH, "recovery-model", REPLACEMENT_KEY);
    let messages = call.chat_messages();
    let (note, history) = messages.split_last().unwrap();
    assert_eq!(
        note["content"][0]["text"], "Check the second swatch.",
        "{note}"
    );
    assert_eq!(note["content"][1]["text"], "Violet sample B.");
    super::attachments::inline_references(&note["content"][2], &["swatch.txt"]);
    assert!(
        note["content"][3]["text"]
            .as_str()
            .is_some_and(|text| text.contains("metheus-daemon")
                && text.contains("previous task was interrupted and unfinished")),
        "{note}"
    );
    assert_eq!(
        history,
        [
            json!({"role": "user", "content": "Remember teal."}),
            json!({"role": "assistant", "content": "Teal recorded."}),
        ]
    );
    events.expect_work(queued_id, "running").await;
    super::activity_status::expect_running_dispatch(&db, false).await;
    call.text("Second swatch is violet.").await;
    events.expect("committed").await;
    events.expect_work(queued_id, "completed").await;
    assert!(
        timeout(Duration::from_millis(100), provider.calls.recv())
            .await
            .is_err()
    );

    let retry = format!("{}/bots/{id}/work/{active_id}/retry", daemon.url);
    let retry_request = || {
        client
            .post(&retry)
            .bearer_auth(super::SETTINGS_TOKEN)
            .send()
    };
    let (first, second) = tokio::join!(retry_request(), retry_request());
    let mut statuses = [first.unwrap().status(), second.unwrap().status()];
    statuses.sort_unstable();
    assert_eq!(statuses, [StatusCode::ACCEPTED, StatusCode::CONFLICT]);
    let call = provider.next().await;
    call.assert_request(CHAT_PATH, "recovery-model", REPLACEMENT_KEY);
    assert_eq!(call.last_message()["content"], "Check the first swatch.");
    assert!(
        !call
            .body
            .to_string()
            .contains("previous task was interrupted")
    );
    events.expect_work(active_id, "queued").await;
    events.expect_work(active_id, "running").await;
    call.text("First swatch is amber.").await;
    events.expect("committed").await;
    events.expect_work(active_id, "completed").await;
    assert_eq!(
        transcript(&daemon.read(&client, id).await),
        [
            ("user", "Remember teal."),
            ("assistant", "Teal recorded."),
            ("user", "Check the first swatch."),
            ("user", "Check the second swatch."),
            ("assistant", "Second swatch is violet."),
            ("assistant", "First swatch is amber."),
        ]
    );
}

#[tokio::test]
async fn restart_preserves_detached_replies_and_interrupts_unfinished_delegation() {
    let mut provider = Provider::start().await;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("conversation/.metheus/metheus.sqlite3");
    let client = http_client();
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);

    let mut first = ReplyStream::new(daemon.send(&client, id, "Read the blue sample.").await);
    let (root, child) = delegate(&mut provider, "Read sample A.").await;
    chat_reply(root, &mut first, "The first check is underway.").await;
    let before_report = first.cursor.unwrap();
    let mut events = daemon.events(&client, id, before_report).await;
    let first_id = daemon.read(&client, id).await["messages"][0]["id"]
        .as_i64()
        .unwrap();
    events.expect_work(first_id, "waiting").await;

    child.text("Sample A returned blue.").await;
    let report = provider.next().await;
    assert!(
        report
            .last_message()
            .to_string()
            .contains("Sample A returned blue.")
    );
    report.text("The first sample is blue.").await;
    let detached = events.expect_reply("committed").await;
    let detached_cursor = events.cursor;
    events.expect_work(first_id, "completed").await;

    let mut later = ReplyStream::new(daemon.send(&client, id, "Read the yellow sample.").await);
    let (root, child) = delegate(&mut provider, "Read sample B.").await;
    chat_reply(root, &mut later, "The second check is underway.").await;
    let history = daemon.read(&client, id).await;
    let second_id = history["messages"][3]["id"].as_i64().unwrap();
    drop(events);
    daemon.stop().await;
    drop(child);

    let daemon = Daemon::start(&db, &provider).await;
    assert_eq!(daemon.read(&client, id).await, history);
    let mut replay = daemon.events(&client, id, before_report).await;
    replay.expect_work(first_id, "waiting").await;
    assert_eq!(replay.expect_reply("committed").await, detached);
    assert_eq!(replay.cursor, detached_cursor);
    replay.expect_work(first_id, "completed").await;
    replay.expect_work(second_id, "queued").await;
    replay.expect_work(second_id, "running").await;
    assert_eq!(
        replay.expect_reply("committed").await["text"],
        "The second check is underway."
    );
    replay.expect_work(second_id, "waiting").await;
    replay.expect_work(second_id, "interrupted").await;
    assert!(
        timeout(Duration::from_millis(100), provider.calls.recv())
            .await
            .is_err()
    );

    let retry = format!("{}/bots/{id}/work/{second_id}/retry", daemon.url);
    assert_eq!(
        client.post(&retry).send().await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    let call = provider.next().await;
    assert_eq!(call.last_message()["content"], "Read the yellow sample.");
    call.text("The second sample is yellow.").await;
    replay.expect_reply("committed").await;
    assert_eq!(
        transcript(&daemon.read(&client, id).await),
        [
            ("user", "Read the blue sample."),
            ("assistant", "The first check is underway."),
            ("assistant", "The first sample is blue."),
            ("user", "Read the yellow sample."),
            ("assistant", "The second check is underway."),
            ("assistant", "The second sample is yellow."),
        ]
    );
}
