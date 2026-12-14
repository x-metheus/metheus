use reqwest::{Response, header};

use super::*;

pub(crate) struct Webhook {
    pub(crate) task: String,
    path: String,
    token: String,
}

impl Webhook {
    pub(crate) async fn create(
        daemon: &Daemon,
        client: &Client,
        bot: &str,
        provider: &mut Provider,
    ) -> Self {
        let request = "Report build results when I send a webhook.";
        let (mut stream, call, saved) = chat_tool(
            daemon,
            client,
            bot,
            provider,
            request,
            json!({"action":"create", "name":"Build results", "instructions":"Report build results.",
                "trigger":{"kind":"webhook"}, "evidence":request}),
        )
        .await;
        chat_reply(call, &mut stream, "The build webhook is ready.").await;
        Self::from_plan(daemon, client, bot, &saved["plan"]).await
    }

    pub(crate) async fn from_plan(
        daemon: &Daemon,
        client: &Client,
        bot: &str,
        plan: &Value,
    ) -> Self {
        let task = plan["id"].as_str().expect("webhook task ID");
        let setup: Value = client
            .get(format!(
                "{}/bots/{bot}/scheduled-tasks/{task}/webhook",
                daemon.url
            ))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        Self {
            task: task.to_owned(),
            path: setup["path"].as_str().expect("webhook path").to_owned(),
            token: setup["token"].as_str().expect("webhook token").to_owned(),
        }
    }

    pub(crate) async fn deliver(
        &self,
        daemon: &Daemon,
        client: &Client,
        payload: &Value,
    ) -> Response {
        client
            .post(format!("{}{}", daemon.url, self.path))
            .bearer_auth(&self.token)
            .json(payload)
            .send()
            .await
            .expect("deliver a webhook")
    }

    pub(crate) async fn accept(&self, daemon: &Daemon, client: &Client, payload: &Value) {
        let response = self.deliver(daemon, client, payload).await;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
    }
}

#[tokio::test]
async fn a_run_retry_keeps_the_delegated_correction_for_this_occurrence_only() {
    const CORRECTION: &str = "Include the failing suite for this build only.";
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("webhooks/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let webhook = Webhook::create(&daemon, &client, id, &mut provider).await;
    webhook.accept(&daemon, &client, &json!({"build":1})).await;
    let action = provider.next().await;
    let mut stream = ReplyStream::new(daemon.send(&client, id, CORRECTION).await);
    provider
        .next()
        .await
        .tools(&[("status", "work_status", json!({}))])
        .await;
    let root = provider.next().await;
    let work = tool_json(&root);
    assert_eq!(work[0]["scheduledTask"]["id"], webhook.task);
    root.tools(&[(
        "correct",
        "redirect_work",
        json!({
            "agent": work[0]["agent"], "text": CORRECTION, "evidence": CORRECTION,
        }),
    )])
    .await;
    chat_reply(provider.next().await, &mut stream, "I sent the correction.").await;
    reply(action, "Build 1 failed.").await;
    let revised = provider.next().await;
    assert!(revised.last_message().to_string().contains(CORRECTION));
    revised.exhaust_retries(&mut provider).await;
    let retry = provider.next().await;
    assert!(run_brief(&retry).contains("Retry this Action"));
    assert!(run_brief(&retry).contains(CORRECTION));
    let correction_status = |snapshot: &Value| {
        super::super::timeline_items(snapshot)
            .iter()
            .find(|item| item["message"]["text"] == CORRECTION)
            .expect("the correction remains on the timeline")["work"]["status"]
            .as_str()
            .expect("the correction has a work status")
            .to_owned()
    };
    assert_eq!(
        correction_status(&daemon.snapshot(&client, id).await),
        "waiting"
    );
    let mut events = daemon.events(&client, id, stream.cursor.unwrap()).await;
    reply(retry, "The parser suite failed.").await;
    assert_eq!(
        scheduled_result(&mut events).await["text"],
        "The parser suite failed."
    );
    timeout(DEADLINE, async {
        while correction_status(&daemon.snapshot(&client, id).await) == "waiting" {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the replacement's report reaches the original correction");
    assert_eq!(
        correction_status(&daemon.snapshot(&client, id).await),
        "completed"
    );
    webhook.accept(&daemon, &client, &json!({"build":2})).await;
    let next = provider.next().await;
    assert!(!run_brief(&next).contains(CORRECTION));
    reply(next, "Build 2 passed.").await;
    assert_eq!(
        scheduled_result(&mut events).await["text"],
        "Build 2 passed."
    );
    daemon.stop().await;
}

#[tokio::test]
async fn overlapping_webhooks_run_once_with_both_payloads_in_arrival_order() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("webhooks/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let webhook = Webhook::create(&daemon, &client, id, &mut provider).await;
    let mut events = daemon.events(&client, id, 0).await;

    let delivery = || {
        client
            .post(format!("{}{}", daemon.url, webhook.path))
            .header(header::AUTHORIZATION, format!("bearer {}", webhook.token))
            .json(&json!({"build":1}))
    };
    let duplicate = delivery()
        .header(header::AUTHORIZATION, format!("bearer {}", webhook.token))
        .send()
        .await
        .unwrap();
    assert_eq!(duplicate.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        duplicate.json::<Value>().await.unwrap()["code"],
        "webhook_unauthorized"
    );
    let accepted = delivery().send().await.unwrap();
    assert_eq!(accepted.status(), StatusCode::ACCEPTED);
    let active = provider.next().await;
    let first = json!({"build":3,"status":"failed"});
    let second = json!({"build":2,"status":"passed"});
    webhook.accept(&daemon, &client, &first).await;
    webhook.accept(&daemon, &client, &second).await;
    assert!(
        provider.calls.try_recv().is_err(),
        "a pending webhook started early"
    );

    reply(active, "Build 1 finished.").await;
    assert_eq!(
        scheduled_result(&mut events).await["text"],
        "Build 1 finished."
    );
    let pending = provider.next().await;
    assert_eq!(brief_data(&pending), json!([first, second]));
    reply(pending, "Reported builds 3 and 2 together.").await;
    assert_eq!(
        scheduled_result(&mut events).await["text"],
        "Reported builds 3 and 2 together."
    );
    assert_eq!(plans(&daemon, &client, id).await[0]["running"], false);
    assert!(
        provider.calls.try_recv().is_err(),
        "a second pending Run started"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn a_webhook_above_the_pending_byte_limit_gets_a_retryable_error() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("webhook-limit/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let webhook = Webhook::create(&daemon, &client, id, &mut provider).await;
    let mut events = daemon.events(&client, id, 0).await;

    let malformed = client
        .post(format!("{}{}", daemon.url, webhook.path))
        .bearer_auth(&webhook.token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{")
        .send()
        .await
        .expect("deliver malformed webhook JSON");
    assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);
    let problem: Value = malformed.json().await.expect("coded JSON problem");
    assert_eq!(problem["code"], "webhook_body_invalid");
    assert_eq!(problem["field"], "body");
    assert!(problem["message"].as_str().unwrap().contains("valid JSON"));

    webhook.accept(&daemon, &client, &json!({"build":1})).await;
    let active = provider.next().await;
    // The JSON quotes make each delivery exactly 16 KiB, filling 64 KiB in four requests.
    let payload = json!("a".repeat(16 * 1024 - 2));
    for _ in 0..4 {
        webhook.accept(&daemon, &client, &payload).await;
    }
    let rejected = webhook.deliver(&daemon, &client, &json!(42)).await;
    assert_eq!(rejected.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(rejected.headers()[header::RETRY_AFTER], "60");
    assert_eq!(
        rejected.json::<Value>().await.unwrap()["code"],
        "webhook_pending_full"
    );

    reply(active, "Build 1 finished.").await;
    scheduled_result(&mut events).await;
    let pending = provider.next().await;
    let data = brief_data(&pending);
    let accepted = data.as_array().expect("the Bot receives a pending batch");
    assert_eq!(accepted.len(), 4);
    assert!(accepted.iter().all(|value| value == &payload));
    reply(pending, "Reported all four accepted deliveries.").await;
    assert_eq!(
        scheduled_result(&mut events).await["text"],
        "Reported all four accepted deliveries."
    );
    daemon.stop().await;
}

#[tokio::test]
async fn stopping_a_webhook_run_preserves_pending_payloads() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("webhook-stop/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let webhook = Webhook::create(&daemon, &client, id, &mut provider).await;
    let mut events = daemon.events(&client, id, 0).await;

    webhook.accept(&daemon, &client, &json!({"build":1})).await;
    let active = provider.next().await;
    webhook.accept(&daemon, &client, &json!({"build":2})).await;
    let stop = "Stop only the current build report.";
    let mut stream = ReplyStream::new(daemon.send(&client, id, stop).await);
    provider
        .next()
        .await
        .tools(&[("status", "work_status", json!({}))])
        .await;
    let root = provider.next().await;
    let work = tool_json(&root);
    assert_eq!(work[0]["scheduledTask"]["id"], webhook.task);
    root.tools(&[(
        "stop",
        "stop_work",
        json!({"agent":work[0]["agent"], "evidence":stop}),
    )])
    .await;
    timeout(DEADLINE, active.response.closed())
        .await
        .expect("the active Run stops");

    let first = provider.next().await;
    let second = provider.next().await;
    let (root, pending) = if first.last_message()["role"] == "tool" {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(brief_data(&pending), json!([{"build":2}]));
    chat_reply(root, &mut stream, "The active build report was stopped.").await;
    reply(pending, "Reported build 2.").await;
    assert_eq!(
        scheduled_result(&mut events).await["text"],
        "Reported build 2."
    );
    let history = daemon.read(&client, id).await;
    let messages = transcript(&history);
    assert_eq!(
        &messages[2..],
        &[
            ("user", stop),
            ("assistant", "The active build report was stopped."),
            ("assistant", "Reported build 2."),
        ]
    );
    daemon.stop().await;
}

#[tokio::test]
async fn disabling_or_deleting_a_webhook_task_clears_pending_payloads() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("webhook-controls/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let webhook = Webhook::create(&daemon, &client, id, &mut provider).await;
    let control = format!("{}/bots/{id}/scheduled-tasks/{}", daemon.url, webhook.task);

    webhook.accept(&daemon, &client, &json!({"build":1})).await;
    let active = provider.next().await;
    webhook.accept(&daemon, &client, &json!({"build":2})).await;
    let toggle = |enabled| {
        client
            .patch(&control)
            .json(&json!({"enabled":enabled}))
            .send()
    };
    assert_eq!(
        toggle(false).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    timeout(DEADLINE, active.response.closed())
        .await
        .expect("disabling stops the active Run");
    assert_eq!(toggle(true).await.unwrap().status(), StatusCode::NO_CONTENT);
    assert_eq!(plans(&daemon, &client, id).await[0]["running"], false);

    let mut events = daemon.events(&client, id, 0).await;
    webhook.accept(&daemon, &client, &json!({"build":3})).await;
    let fresh = provider.next().await;
    assert_eq!(
        brief_data(&fresh),
        json!({"kind":"webhook","payload":{"build":3}})
    );
    reply(fresh, "Reported build 3 after re-enabling.").await;
    let report = "Reported build 3 after re-enabling.";
    assert_eq!(scheduled_result(&mut events).await["text"], report);
    assert_eq!(plans(&daemon, &client, id).await[0]["running"], false);
    assert!(
        provider.calls.try_recv().is_err(),
        "a payload from before disabling started a Run"
    );

    webhook.accept(&daemon, &client, &json!({"build":4})).await;
    let active = provider.next().await;
    webhook.accept(&daemon, &client, &json!({"build":5})).await;
    assert_eq!(
        client.delete(&control).send().await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    timeout(DEADLINE, active.response.closed())
        .await
        .expect("deleting stops the active Run");
    assert!(plans(&daemon, &client, id).await.is_empty());
    assert!(
        provider.calls.try_recv().is_err(),
        "a cleared payload started a Run"
    );
    daemon.stop().await;

    let daemon = Daemon::start(&db, &provider).await;
    assert!(plans(&daemon, &client, id).await.is_empty());
    assert_eq!(
        webhook
            .deliver(&daemon, &client, &json!({"build":6}))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert!(
        timeout(Duration::from_millis(250), provider.calls.recv())
            .await
            .is_err(),
        "a deleted webhook task started after restart"
    );
    let history = daemon.read(&client, id).await;
    assert_eq!(
        transcript(&history),
        [
            ("user", "Report build results when I send a webhook."),
            ("assistant", "The build webhook is ready."),
            ("assistant", report),
        ]
    );
    daemon.stop().await;
}

#[tokio::test]
async fn a_second_webhook_interruption_reports_once_and_runs_pending_payloads() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("webhook-restart/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let webhook = Webhook::create(&daemon, &client, id, &mut provider).await;
    let original = json!({"build":1,"status":"failed"});
    webhook.accept(&daemon, &client, &original).await;
    let active = provider.next().await;
    let input = json!({"kind":"webhook","payload":original});
    assert_eq!(brief_data(&active), input);
    webhook.accept(&daemon, &client, &json!({"build":2})).await;
    daemon.stop().await;
    drop(active);

    let daemon = Daemon::start(&db, &provider).await;
    let rerun = provider.next().await;
    assert_rerun_brief(&rerun);
    assert_eq!(brief_data(&rerun), input);
    assert!(
        provider.calls.try_recv().is_err(),
        "pending Run overlapped the rerun"
    );
    daemon.stop().await;
    drop(rerun);

    let daemon = Daemon::start(&db, &provider).await;
    let pending = provider.next().await;
    assert_eq!(brief_data(&pending), json!([{"build":2}]));
    assert!(!run_brief(&pending).contains("rerun after an Agent Daemon restart"));
    let snapshot = daemon.snapshot(&client, id).await;
    assert_eq!(snapshot["items"].as_array().unwrap().len(), 2);
    let [interruption]: [Value; 1] = wait_for_failures(&daemon, &client, id, 1)
        .await
        .try_into()
        .unwrap();
    assert_eq!(interruption["task"], webhook.task);
    assert_eq!(interruption["taskName"], "Build results");
    assert_eq!(interruption["problem"]["code"], "scheduled_run_interrupted");
    assert_eq!(interruption["deletedOneTimePlan"], false);
    let mut events = daemon.events(&client, id, 0).await;
    reply(pending, "Reported build 2 after restart.").await;
    let report = "Reported build 2 after restart.";
    assert_eq!(scheduled_result(&mut events).await["text"], report);
    assert_eq!(plans(&daemon, &client, id).await[0]["running"], false);
    assert_eq!(
        scheduled_tasks_list(&daemon, &client, id).await["failures"],
        json!([])
    );
    assert!(
        provider.calls.try_recv().is_err(),
        "the interrupted rerun started again"
    );
    assert_eq!(
        transcript(&daemon.read(&client, id).await),
        [
            ("user", "Report build results when I send a webhook."),
            ("assistant", "The build webhook is ready."),
            ("assistant", report),
        ]
    );
    daemon.stop().await;
}
