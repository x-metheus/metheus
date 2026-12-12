use super::{
    Daemon, Provider, ReplyStream, StatusCode, bot_id, chat_reply, chat_tool, http_client, json,
    reply, scheduled_tasks_list, tool_json, transcript, webhooks,
};

enum Action {
    Quiet,
    Stopped,
    InvalidAfterRetry,
    FailedBeforeAcknowledgement,
    Offline,
    ProviderUnavailable,
    RefusedCredential,
}

#[tokio::test]
async fn a_quiet_success_completes_the_users_correction() {
    corrected_run(Action::Quiet).await;
}

#[tokio::test]
async fn stopping_a_corrected_run_releases_the_correction_without_failure_or_retry() {
    corrected_run(Action::Stopped).await;
}

#[tokio::test]
async fn a_terminal_failure_keeps_the_run_problem_and_fails_only_the_correction() {
    corrected_run(Action::InvalidAfterRetry).await;
}

#[tokio::test]
async fn a_terminal_failure_before_acknowledgement_still_fails_the_correction() {
    corrected_run(Action::FailedBeforeAcknowledgement).await;
}

#[tokio::test]
async fn reconnect_after_failure_restores_the_run_without_reissuing_its_notification() {
    corrected_run(Action::Offline).await;
}

#[tokio::test]
async fn a_corrected_run_exhausts_provider_retries_and_notifies_the_reconnected_device() {
    corrected_run(Action::ProviderUnavailable).await;
}

#[tokio::test]
async fn a_credential_refusal_settles_the_correction_even_without_a_model_report() {
    corrected_run(Action::RefusedCredential).await;
}

async fn corrected_run(action: Action) {
    let dir = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let db = dir.path().join("quiet/.metheus/metheus.sqlite3");
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let request = "Check Alder on webhook, report only new findings.";
    let (mut stream, call, saved) = chat_tool(
        &daemon,
        &client,
        id,
        &mut provider,
        request,
        json!({
            "action":"create", "name":"Alder", "instructions":"Check the north depot.",
            "trigger":{"kind":"webhook"}, "reportingMode":"new_findings", "evidence":request,
        }),
    )
    .await;
    chat_reply(call, &mut stream, "Saved.").await;
    let hook = webhooks::Webhook::from_plan(&daemon, &client, id, &saved["plan"]).await;
    hook.accept(&daemon, &client, &json!({})).await;
    let active = provider.next().await;
    let correction = "Check the south depot instead for this Run.";
    let mut stream = ReplyStream::new(daemon.send(&client, id, correction).await);
    provider
        .next()
        .await
        .tools(&[("status", "work_status", json!({}))])
        .await;
    let root = provider.next().await;
    let work = tool_json(&root);
    root.tools(&[(
        "correct",
        "redirect_work",
        json!({"agent":work[0]["agent"], "text":correction, "evidence":correction}),
    )])
    .await;
    let root = provider.next().await;
    assert!(root.last_message().to_string().contains("Correction sent"));
    let pending = if matches!(action, Action::FailedBeforeAcknowledgement) {
        Some(root)
    } else {
        chat_reply(root, &mut stream, "Updated.").await;
        None
    };
    let history = daemon.read(&client, id).await;
    let source = history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["text"] == correction)
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let cursor = if pending.is_some() {
        daemon.snapshot(&client, id).await["cursor"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap()
    } else {
        stream.cursor.unwrap()
    };
    let mut events = daemon.events(&client, id, cursor).await;
    let token = super::super::host_tools::pair(&daemon, &client, "Run desktop").await;
    let mut alerts = daemon.notifications(&client, &token).await;
    reply(active, r#"{"findings":[]}"#).await;
    let revised = provider.next().await;
    assert!(revised.last_message().to_string().contains(correction));
    let problem = match action {
        Action::Stopped => {
            let stop = "Stop only this Run.";
            let mut stream = ReplyStream::new(daemon.send(&client, id, stop).await);
            provider
                .next()
                .await
                .tools(&[(
                    "stop",
                    "stop_work",
                    json!({"agent":work[0]["agent"], "evidence":stop}),
                )])
                .await;
            let root = provider.next().await;
            assert!(
                root.last_message()
                    .to_string()
                    .contains("Stopped the current Run")
            );
            chat_reply(root, &mut stream, "Stopped.").await;
            assert_eq!(daemon.snapshot(&client, id).await["work"], json!([]));
            None
        }
        Action::Quiet => {
            reply(revised, r#"{"findings":[]}"#).await;
            None
        }
        Action::RefusedCredential => {
            revised.tools(&[("credential", "request_credential", json!({
                "kind":"api_token", "persistence":"vault", "label":"Reports", "reason":"Read reports",
                "fields":[{"name":"token", "label":"Access token"}]
            }))]).await;
            Some("tool_credential_request_needs_conversation")
        }
        Action::ProviderUnavailable => {
            let mut attempt = revised;
            for _ in 0..2 {
                attempt.text("Unpublished Action output").await;
                attempt.server_error().await;
                attempt = provider.next().await;
                assert!(attempt.last_message().to_string().contains(correction));
                assert_eq!(
                    daemon.snapshot(&client, id).await["work"][0]["status"],
                    "waiting"
                );
            }
            // Conversation Sync delivers live alerts to a device that reconnects mid-Run.
            drop(alerts);
            alerts = daemon.notifications(&client, &token).await;
            attempt.text("Unpublished Action output").await;
            attempt.server_error().await;
            Some("turn_provider_unavailable")
        }
        Action::InvalidAfterRetry | Action::FailedBeforeAcknowledgement | Action::Offline => {
            reply(revised, "Invalid findings.").await;
            let replacement = provider.next().await;
            assert!(replacement.last_message().to_string().contains(correction));
            assert_eq!(
                daemon.snapshot(&client, id).await["work"][0]["status"],
                if pending.is_some() {
                    "running"
                } else {
                    "waiting"
                }
            );
            if matches!(action, Action::Offline) {
                drop(alerts);
                reply(replacement, "Still invalid.").await;
                super::wait_for_failures(&daemon, &client, id, 1).await;
                alerts = daemon.notifications(&client, &token).await;
            } else {
                reply(replacement, "Still invalid.").await;
            }
            Some("scheduled_action_invalid_findings")
        }
    };
    if problem.is_some() {
        super::wait_for_failures(&daemon, &client, id, 1).await;
        if let Some(root) = pending {
            chat_reply(root, &mut stream, "Updated.").await;
        }
        assert_eq!(daemon.snapshot(&client, id).await["work"], json!([]));
    }
    let mut states = Vec::new();
    let terminal = loop {
        let data = events.until("item").await;
        if data["work"]["messageId"] == source {
            let status = data["work"]["status"].as_str().unwrap();
            states.push(status.to_owned());
            if status != "waiting" {
                break data;
            }
        }
    };
    let list = scheduled_tasks_list(&daemon, &client, id).await;
    super::super::assert_secret_free(list.to_string().as_bytes());
    match problem {
        None => {
            assert_eq!(states, ["waiting", "completed"]);
            assert!(terminal["work"]["problem"].is_null());
            assert_eq!(list["failures"], json!([]));
        }
        Some(problem) => {
            if matches!(action, Action::FailedBeforeAcknowledgement) {
                assert_eq!(states, ["failed"]);
            } else {
                assert_eq!(states, ["waiting", "failed"]);
            }
            assert_eq!(terminal["work"]["problem"]["code"], "turn_bot_failed");
            assert_eq!(list["failures"].as_array().unwrap().len(), 1);
            assert_eq!(list["failures"][0]["problem"]["code"], problem);
        }
    }
    assert_eq!(list["plans"][0]["running"], false);
    assert_eq!(
        daemon.retry_work(&client, id, source).await,
        StatusCode::CONFLICT
    );
    let mut expected = vec![
        ("user", request),
        ("assistant", "Saved."),
        ("user", correction),
        ("assistant", "Updated."),
    ];
    if matches!(action, Action::Stopped) {
        expected.extend([("user", "Stop only this Run."), ("assistant", "Stopped.")]);
    }
    assert_eq!(transcript(&daemon.read(&client, id).await), expected);
    if matches!(action, Action::Offline) {
        // Paired devices restore the drawer over HTTP. Conversation Sync starts
        // live at caught_up, even though the original notification is durable.
        let restored: serde_json::Value = client
            .get(format!("{}/bots/{id}/scheduled-tasks", daemon.url))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(restored["failures"], list["failures"]);
    }
    if problem.is_none() || matches!(action, Action::Offline) {
        // The next published finding bounds the quiet interval without a timing assertion.
        let after_quiet = daemon.snapshot(&client, id).await["cursor"]
            .as_str()
            .unwrap()
            .parse::<i64>()
            .unwrap();
        hook.accept(&daemon, &client, &json!({})).await;
        reply(
            provider.next().await,
            r#"{"findings":[{"key":"crate","text":"A crate arrived."}]}"#,
        )
        .await;
        let next = alerts.expect("device_notification").await;
        assert_eq!(next["kind"], "background_result");
        assert_eq!(next["bot"], id);
        assert!(next["sequence"].as_str().unwrap().parse::<i64>().unwrap() > after_quiet);
    } else {
        let notice = alerts.expect("device_notification").await;
        assert_eq!(notice["kind"], "actionable_failure");
        assert_eq!(notice["destination"], "scheduled_tasks");
        assert_eq!(notice["bot"], id);
    }
    daemon.stop().await;
    if matches!(action, Action::Offline) {
        use metheus_daemon_core::store::{Store, notifications::LiveEvent};
        let saved = async || {
            let store = Store::open(&db).unwrap();
            let events = store.live_events_after(cursor).await.unwrap();
            let [
                LiveEvent::Notification(failure),
                LiveEvent::Notification(next),
            ] = events.as_slice()
            else {
                panic!("expected exactly one failure and the subsequent finding");
            };
            assert_eq!(json!(next)["kind"], "background_result");
            json!(failure)
        };
        let original = saved().await;
        assert_eq!(original["bot"], id);
        assert_eq!(original["kind"], "actionable_failure");
        assert_eq!(original["destination"], "scheduled_tasks");
        assert!(
            original["sequence"]
                .as_str()
                .unwrap()
                .parse::<i64>()
                .unwrap()
                > cursor
        );
        let daemon = Daemon::start(&db, &provider).await;
        daemon.stop().await;
        assert_eq!(saved().await, original);
    }
    if matches!(action, Action::ProviderUnavailable) {
        let daemon = Daemon::start(&db, &provider).await;
        let restored = scheduled_tasks_list(&daemon, &client, id).await;
        assert_eq!(restored["failures"], list["failures"]);
        assert_eq!(
            daemon.retry_work(&client, id, source).await,
            StatusCode::CONFLICT
        );
        daemon.stop().await;
    }
}
