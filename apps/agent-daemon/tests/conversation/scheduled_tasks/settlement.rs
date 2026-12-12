use super::{
    Daemon, Provider, ReplyStream, StatusCode, bot_id, chat_reply, chat_tool, http_client, json,
    reply, scheduled_tasks_list, tool_json, transcript, webhooks,
};

enum Action {
    Quiet,
    InvalidAfterRetry,
    ProviderUnavailable,
    RefusedCredential,
}

#[tokio::test]
async fn a_quiet_success_completes_the_users_correction() {
    corrected_run(Action::Quiet).await;
}

#[tokio::test]
async fn a_terminal_failure_keeps_the_run_problem_and_fails_only_the_correction() {
    corrected_run(Action::InvalidAfterRetry).await;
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
    chat_reply(root, &mut stream, "Updated.").await;
    let history = daemon.read(&client, id).await;
    let source = history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["text"] == correction)
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let mut events = daemon.events(&client, id, stream.cursor.unwrap()).await;
    let token = super::super::host_tools::pair(&daemon, &client, "Run desktop").await;
    let mut alerts = daemon.notifications(&client, &token).await;
    reply(active, r#"{"findings":[]}"#).await;
    let revised = provider.next().await;
    assert!(revised.last_message().to_string().contains(correction));
    let problem = match action {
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
        Action::InvalidAfterRetry => {
            reply(revised, "Invalid findings.").await;
            let replacement = provider.next().await;
            assert!(replacement.last_message().to_string().contains(correction));
            assert_eq!(
                daemon.snapshot(&client, id).await["work"][0]["status"],
                "waiting"
            );
            reply(replacement, "Still invalid.").await;
            Some("scheduled_action_invalid_findings")
        }
    };
    if problem.is_some() {
        super::wait_for_failures(&daemon, &client, id, 1).await;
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
            assert_eq!(states, ["waiting", "failed"]);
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
    assert_eq!(
        transcript(&daemon.read(&client, id).await),
        [
            ("user", request),
            ("assistant", "Saved."),
            ("user", correction),
            ("assistant", "Updated.")
        ]
    );
    if problem.is_none() {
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
