use chrono::{Duration as Span, Utc};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::time::{Duration, sleep, timeout};

use super::{
    DEADLINE, Daemon, MODEL, OPENAI_KEY, Provider, ProviderCall, ReplyStream, SETTINGS_TOKEN,
    bot_id, chat_reply, http_client, provision_settings, put_settings, settings, settings_command,
    settings_json, transcript,
};

async fn plans(daemon: &Daemon, client: &Client, bot: &str) -> Vec<Value> {
    client
        .get(format!("{}/bots/{bot}/scheduled-tasks", daemon.url))
        .bearer_auth(SETTINGS_TOKEN)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn chat_tool(
    daemon: &Daemon,
    client: &Client,
    bot: &str,
    provider: &mut Provider,
    text: &str,
    args: Value,
) -> (ReplyStream, ProviderCall, Value) {
    let stream = ReplyStream::new(daemon.send(client, bot, text).await);
    let call = provider.next().await;
    assert!(
        call.body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["function"]["name"] == "scheduled_tasks")
    );
    call.tools(&[("plan", "scheduled_tasks", args)]).await;
    let continued = provider.next().await;
    let output =
        serde_json::from_str(continued.last_message()["content"].as_str().unwrap()).unwrap();
    (stream, continued, output)
}

fn create(evidence: &str, seconds: i64) -> Value {
    json!({"action": "create", "name": "Parcel check", "evidence": evidence,
        "instructions": "Look up the parcel status.", "timeZone": "Etc/UTC",
        "localTime": (Utc::now() + Span::seconds(seconds)).format("%Y-%m-%dT%H:%M:%S").to_string()
    })
}

async fn scheduled_result(stream: &mut ReplyStream) -> Value {
    timeout(DEADLINE, async {
        loop {
            let (kind, value) = stream
                .next()
                .await
                .expect("Conversation event stream stays open");
            if kind == "committed" && value["background"] == true {
                break value;
            }
        }
    })
    .await
    .expect("scheduled result was committed")
}

async fn reply(call: ProviderCall, text: &str) {
    call.text(text).await;
    call.finish().await;
}

async fn switch_model_while_busy(daemon: &Daemon, client: &Client, model: &str) {
    let switch = |suffix| {
        client
            .put(format!("{}/settings{suffix}", daemon.url))
            .bearer_auth(SETTINGS_TOKEN)
            .json(&json!({"provider": "openai", "model": model, "apiKey": OPENAI_KEY}))
    };
    let denied = switch("").send().await.unwrap();
    assert_eq!(
        settings_json(denied, StatusCode::CONFLICT).await["code"],
        "provider_switch_confirmation_required"
    );
    assert_eq!(settings(client, daemon).await["active"]["model"], MODEL);
    let confirmed = switch("?confirmSwitch=true").send().await.unwrap();
    assert_eq!(
        settings_json(confirmed, StatusCode::OK).await["active"]["model"],
        model
    );
}

#[tokio::test]
async fn scheduled_task_restores_at_deadline_and_publishes_one_final_report_during_chat() {
    const REQUEST: &str = "Schedule a parcel check in eight seconds in Etc/UTC.";
    const FINAL: &str = "The parcel arrived at the north depot.";
    const NEW_MODEL: &str = "new-model";
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("scheduled.sqlite3");
    provision_settings(&db);
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = Daemon::launch(settings_command(&db, &provider)).await;
    put_settings(
        &client,
        &daemon,
        json!({"provider": "openai", "model": MODEL, "apiKey": OPENAI_KEY}),
        StatusCode::OK,
    )
    .await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let (mut stream, call, output) = chat_tool(
        &daemon,
        &client,
        id,
        &mut provider,
        REQUEST,
        create(REQUEST, 8),
    )
    .await;
    assert_eq!(output["plan"]["timeZone"], "Etc/UTC");
    assert!(
        output["nextLocalOccurrence"]
            .as_str()
            .unwrap()
            .ends_with("+00:00")
    );
    assert_eq!(
        plans(&daemon, &client, id).await,
        vec![output["plan"].clone()]
    );
    chat_reply(call, &mut stream, "Parcel check scheduled in Etc/UTC.").await;
    daemon.stop().await;

    let daemon = Daemon::launch(settings_command(&db, &provider)).await;
    // Reach the provider before opening the Conversation or sending another message.
    let scheduled = provider.next().await;
    assert!(
        scheduled
            .last_message()
            .to_string()
            .contains("Look up the parcel status.")
    );
    assert!(
        !scheduled.body["tools"]
            .to_string()
            .contains("scheduled_tasks")
    );
    scheduled
        .tools(&[(
            "lookup",
            "task",
            json!({"description": "Lookup", "prompt": "Check the depot manifest."}),
        )])
        .await;
    let first = provider.next().await;
    let second = provider.next().await;
    let (continuation, lookup) = if first.last_message()["role"] == "tool" {
        (first, second)
    } else {
        (second, first)
    };
    assert!(
        lookup
            .last_message()
            .to_string()
            .contains("Check the depot manifest.")
    );
    reply(continuation, "I have delegated the manifest lookup.").await;

    let mut ordinary = ReplyStream::new(daemon.send(&client, id, "Can we still chat?").await);
    let call = provider.next().await;
    assert_eq!(call.last_message()["content"], "Can we still chat?");
    chat_reply(call, &mut ordinary, "Yes, the lookup is still running.").await;
    assert_eq!(plans(&daemon, &client, id).await[0]["running"], true);
    assert!(
        transcript(&daemon.read(&client, id).await)
            .iter()
            .all(|(_, text)| !text.contains("delegated the manifest"))
    );

    switch_model_while_busy(&daemon, &client, NEW_MODEL).await;

    let mut detached = daemon.events(&client, id, 0).await;
    detached.expect("work").await;
    let checkpoint = detached.cursor.unwrap();
    drop(detached);

    let mut events = daemon.events(&client, id, 0).await;
    let mut unrelated = ReplyStream::new(daemon.send(&client, id, "Tell me a short joke.").await);
    let root = provider.next().await;
    assert_eq!(root.body["model"], NEW_MODEL);
    root.text("A short joke").await;
    assert_eq!(unrelated.expect("delta").await, "A short joke");
    reply(lookup, "Manifest lists the arrival.").await;
    let continuation = provider.next().await;
    assert_eq!(continuation.body["model"], MODEL);
    assert!(
        continuation
            .last_message()
            .to_string()
            .contains("Manifest lists the arrival.")
    );
    reply(continuation, FINAL).await;

    let result = scheduled_result(&mut events).await;
    assert_eq!(
        result["text"],
        format!("Scheduled task **Parcel check**\n\n{FINAL}")
    );
    assert!(plans(&daemon, &client, id).await.is_empty());
    let mut reopened = daemon.events(&client, id, checkpoint).await;
    assert_eq!(scheduled_result(&mut reopened).await, result);
    root.finish().await;
    assert_eq!(unrelated.expect("committed").await["text"], "A short joke");
    let history = daemon.read(&client, id).await;
    assert_eq!(
        transcript(&history)
            .iter()
            .filter(|(_, text)| text.contains(FINAL))
            .count(),
        1
    );
    daemon.stop().await;
}

#[tokio::test]
async fn a_run_admitted_after_a_switch_uses_the_new_model_even_during_older_chat() {
    const REQUEST: &str = "Schedule a parcel check in four seconds in Etc/UTC.";
    const NEW_MODEL: &str = "new-run-model";
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("scheduled.sqlite3");
    provision_settings(&db);
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = Daemon::launch(settings_command(&db, &provider)).await;
    put_settings(
        &client,
        &daemon,
        json!({"provider": "openai", "model": MODEL, "apiKey": OPENAI_KEY}),
        StatusCode::OK,
    )
    .await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let (mut stream, call, _) = chat_tool(
        &daemon,
        &client,
        id,
        &mut provider,
        REQUEST,
        create(REQUEST, 4),
    )
    .await;
    chat_reply(call, &mut stream, "Scheduled.").await;

    let mut held = ReplyStream::new(daemon.send(&client, id, "Hold this chat Turn.").await);
    let chat = provider.next().await;
    assert_eq!(chat.body["model"], MODEL);
    switch_model_while_busy(&daemon, &client, NEW_MODEL).await;

    let mut events = daemon.events(&client, id, 0).await;
    let run = provider.next().await;
    assert_eq!(run.body["model"], NEW_MODEL);
    assert!(
        run.last_message()["content"]
            .as_str()
            .unwrap()
            .ends_with("Look up the parcel status.")
    );
    reply(run, "Parcel delivered.").await;
    assert_eq!(
        scheduled_result(&mut events).await["text"],
        "Scheduled task **Parcel check**\n\nParcel delivered."
    );
    chat.finish().await;
    assert_eq!(held.expect("error").await["code"], "turn_failed");
    assert!(
        timeout(Duration::from_millis(250), provider.next())
            .await
            .is_err()
    );
    daemon.stop().await;
}

#[tokio::test]
async fn scheduled_tasks_validate_zone_edit_and_cancel_in_chat_and_protocol() {
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = Daemon::start(&directory.path().join("plans.sqlite3"), &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let request = "Run the parcel check in the future.";
    for zone in [None, Some("Not/A_Zone")] {
        let mut args = create(request, 60);
        args["timeZone"] = json!(zone);
        let (mut stream, call, output) =
            chat_tool(&daemon, &client, id, &mut provider, request, args).await;
        assert!(
            output["error"]
                .as_str()
                .unwrap()
                .contains("Ask the user which IANA time zone")
        );
        chat_reply(call, &mut stream, "Which time zone should I use?").await;
    }
    assert!(plans(&daemon, &client, id).await.is_empty());

    let zone = "My time zone is Europe/Paris.";
    let mut stream = ReplyStream::new(daemon.send(&client, id, zone).await);
    provider
        .next()
        .await
        .tools(&[(
            "remember-zone",
            "remember_user_memory",
            json!({
                "key": "profile.time_zone", "value": "Europe/Paris", "evidence": zone,
            }),
        )])
        .await;
    chat_reply(provider.next().await, &mut stream, "Saved your time zone.").await;
    let request = "Schedule the parcel check at noon on November 2, 2099.";
    let mut args = create(request, 0);
    args["timeZone"] = Value::Null;
    args["localTime"] = json!("2099-11-02T12:00:00");
    let (mut stream, call, actual) =
        chat_tool(&daemon, &client, id, &mut provider, request, args).await;
    let plan = &actual["plan"];
    assert_eq!(plan["timeZone"], "Europe/Paris");
    assert_eq!(actual["nextLocalOccurrence"], "2099-11-02T12:00:00+01:00");
    chat_reply(
        call,
        &mut stream,
        "Parcel check scheduled for noon in Europe/Paris.",
    )
    .await;
    let (mut stream, call, output) = chat_tool(
        &daemon,
        &client,
        id,
        &mut provider,
        "List my tasks.",
        json!({"action": "list"}),
    )
    .await;
    assert_eq!(output["plans"], json!([plan]));
    chat_reply(call, &mut stream, "One plan is scheduled.").await;
    let edit = "Adjust the parcel check to inspect the sender.";
    let (mut stream, call, output) = chat_tool(&daemon, &client, id, &mut provider, edit, json!({
        "action": "edit", "id": plan["id"], "instructions": "Inspect the sender.", "evidence": edit,
    })).await;
    assert_eq!(output["plan"]["nextOccurrence"], plan["nextOccurrence"]);
    assert_eq!(output["plan"]["instructions"], "Inspect the sender.");
    chat_reply(
        call,
        &mut stream,
        "The parcel check now inspects the sender.",
    )
    .await;
    let cancel = "Cancel the parcel check.";
    let (mut stream, call, output) = chat_tool(
        &daemon,
        &client,
        id,
        &mut provider,
        cancel,
        json!({
            "action": "cancel", "id": plan["id"], "evidence": cancel,
        }),
    )
    .await;
    assert_eq!(output["cancelled"], plan["id"]);
    chat_reply(call, &mut stream, "Cancelled the parcel check.").await;
    assert!(plans(&daemon, &client, id).await.is_empty());

    let request = "Schedule a parcel check in two seconds in Etc/UTC.";
    let (mut stream, call, output) = chat_tool(
        &daemon,
        &client,
        id,
        &mut provider,
        request,
        create(request, 3),
    )
    .await;
    chat_reply(call, &mut stream, "Scheduled.").await;
    let run = provider.next().await;
    assert_eq!(plans(&daemon, &client, id).await[0]["running"], true);
    let other_bot = daemon.create(&client).await;
    let task = output["plan"]["id"].as_str().unwrap();
    let cancel =
        |bot: &str| client.delete(format!("{}/bots/{bot}/scheduled-tasks/{task}", daemon.url));
    assert_eq!(
        cancel(bot_id(&other_bot)).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        cancel(id).send().await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    timeout(DEADLINE, run.frames.closed())
        .await
        .expect("Rig drops the cancelled provider call");
    assert!(plans(&daemon, &client, id).await.is_empty());
    assert!(
        transcript(&daemon.read(&client, id).await)
            .iter()
            .all(|(_, text)| !text.contains("Scheduled task **"))
    );
    daemon.stop().await;
}

#[tokio::test]
async fn a_failed_scheduled_run_publishes_its_reason_and_leaves_the_list() {
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = Daemon::start(&directory.path().join("failure.sqlite3"), &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let request = "Schedule the parcel check in three seconds in Etc/UTC.";
    let mut events = daemon.events(&client, id, 0).await;
    for reason in ["without a message", "model provider rejected the request"] {
        let (mut stream, call, _) = chat_tool(
            &daemon,
            &client,
            id,
            &mut provider,
            request,
            create(request, 3),
        )
        .await;
        chat_reply(call, &mut stream, "Scheduled.").await;
        let run = provider.next().await;
        if reason == "without a message" {
            run.finish().await;
        } else {
            run.frame(json!({"error": {"message": "private provider response body", "type": "invalid_request_error"}}).to_string()).await;
            drop(run);
        }
        let result = scheduled_result(&mut events).await;
        let text = result["text"].as_str().unwrap();
        assert!(text.contains("Failed: ") && text.contains(reason), "{text}");
        assert!(!text.contains("private provider response body"));
        assert!(plans(&daemon, &client, id).await.is_empty());
    }
    daemon.stop().await;
}

#[tokio::test]
async fn scheduled_tasks_expire_offline_and_running_work_is_interrupted_on_restart() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("restart.sqlite3");
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let request = "Schedule a parcel check in three seconds in Etc/UTC.";
    let (mut stream, call, output) = chat_tool(
        &daemon,
        &client,
        id,
        &mut provider,
        request,
        create(request, 3),
    )
    .await;
    chat_reply(call, &mut stream, "Scheduled.").await;
    daemon.stop().await;
    let deadline = output["plan"]["nextOccurrence"].as_i64().unwrap();
    let wait = chrono::DateTime::from_timestamp_secs(deadline).unwrap() - Utc::now();
    sleep(wait.to_std().unwrap_or_default() + Duration::from_millis(30)).await;
    let daemon = Daemon::start(&db, &provider).await;
    assert!(plans(&daemon, &client, id).await.is_empty());
    let request = "Schedule another parcel check in three seconds in Etc/UTC.";
    let (mut stream, call, _) = chat_tool(
        &daemon,
        &client,
        id,
        &mut provider,
        request,
        create(request, 3),
    )
    .await;
    chat_reply(call, &mut stream, "Scheduled again.").await;
    let call = provider.next().await;
    assert!(
        call.last_message()
            .to_string()
            .contains("Look up the parcel status.")
    );
    daemon.stop().await;
    drop(call);

    let daemon = Daemon::start(&db, &provider).await;
    assert!(plans(&daemon, &client, id).await.is_empty());
    let mut events = daemon.events(&client, id, 0).await;
    assert!(
        scheduled_result(&mut events).await["text"]
            .as_str()
            .unwrap()
            .contains("interrupted")
    );
    assert!(
        timeout(Duration::from_millis(250), provider.calls.recv())
            .await
            .is_err()
    );
    daemon.stop().await;
}
