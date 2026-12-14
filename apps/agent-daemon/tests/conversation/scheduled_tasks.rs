#[cfg(unix)]
#[path = "backup_restore.rs"]
mod backup_restore;
#[path = "scheduled_tasks/discovery.rs"]
pub(super) mod discovery;
#[path = "scheduled_tasks/precheck_failures.rs"]
mod precheck_failures;
#[path = "scheduled_tasks/questions.rs"]
mod questions;
#[path = "scheduled_tasks/settlement.rs"]
mod settlement;
#[path = "scheduled_tasks/webhooks.rs"]
pub(super) mod webhooks;

use chrono::{DateTime, Datelike, Duration as Span, Utc};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::time::{Duration, sleep, timeout};

use super::{
    DEADLINE, Daemon, MODEL, OPENAI_KEY, Provider, ProviderCall, ReplyStream, SETTINGS_TOKEN,
    bot_id, chat_reply, http_client, provision_settings, put_settings, settings, settings_command,
    settings_json, transcript,
};

pub(super) const DISCOVER_TOOL: &str = "discover_scheduled_tasks";
pub(super) const TOOL: &str = "scheduled_tasks";

pub(super) fn tool_definition<'a>(call: &'a ProviderCall, name: &str) -> Option<&'a Value> {
    call.body["tools"]
        .as_array()?
        .iter()
        .map(|tool| tool.get("function").unwrap_or(tool))
        .find(|tool| tool["name"] == name)
}

fn assert_discovery_offer(call: &ProviderCall) {
    assert!(tool_definition(call, "tool_search").is_some());
    assert!(tool_definition(call, DISCOVER_TOOL).is_none());
    assert!(tool_definition(call, TOOL).is_none());
}

async fn discover_in_chat(provider: &mut Provider, call: ProviderCall) -> ProviderCall {
    assert_discovery_offer(&call);
    call.tools(&[("discover", DISCOVER_TOOL, json!({}))]).await;
    let continued = provider.next().await;
    assert!(tool_definition(&continued, TOOL).is_some());
    continued
}

fn tool_json(call: &ProviderCall) -> Value {
    serde_json::from_str(call.last_message()["content"].as_str().unwrap()).unwrap()
}

pub(super) async fn plans(daemon: &Daemon, client: &Client, bot: &str) -> Vec<Value> {
    scheduled_tasks_list(daemon, client, bot).await["plans"]
        .as_array()
        .unwrap()
        .clone()
}

pub(super) async fn scheduled_tasks_list(daemon: &Daemon, client: &Client, bot: &str) -> Value {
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

pub(super) async fn wait_for_failures(
    daemon: &Daemon,
    client: &Client,
    bot: &str,
    count: usize,
) -> Vec<Value> {
    timeout(DEADLINE, async {
        loop {
            let list = scheduled_tasks_list(daemon, client, bot).await;
            let failures = list["failures"].as_array().unwrap();
            if failures.len() == count {
                return failures.clone();
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the drawer has the expected number of failures")
}

pub(super) async fn chat_tool(
    daemon: &Daemon,
    client: &Client,
    bot: &str,
    provider: &mut Provider,
    text: &str,
    args: Value,
) -> (ReplyStream, ProviderCall, Value) {
    let stream = ReplyStream::new(daemon.send(client, bot, text).await);
    let first = provider.next().await;
    let call = discover_in_chat(provider, first).await;
    call.tools(&[("plan", TOOL, args)]).await;
    let continued = provider.next().await;
    let output = tool_json(&continued);
    (stream, continued, output)
}

pub(super) fn create(evidence: &str, seconds: i64) -> Value {
    json!({"action": "create", "name": "Parcel check", "evidence": evidence,
        "instructions": "Look up the parcel status.", "timeZone": "Etc/UTC",
        "localTime": (Utc::now() + Span::seconds(seconds)).format("%Y-%m-%dT%H:%M:%S").to_string()
    })
}

pub(super) fn interval(evidence: &str, seconds: u32) -> Value {
    json!({"action": "create", "name": "Parcel check", "evidence": evidence,
        "instructions": "Look up the parcel status.", "timeZone": "Etc/UTC",
        "recurrence": {"kind": "interval", "seconds": seconds}})
}

pub(super) fn occurrence(plan: &Value) -> i64 {
    (plan["nextOccurrence"].as_f64().unwrap() * 1000.0).round() as i64
}

pub(super) async fn wait_for_occurrence(deadline: i64) {
    let wait = DateTime::from_timestamp_millis(deadline).unwrap() - Utc::now();
    sleep(wait.to_std().unwrap_or_default()).await;
}

fn run_brief(call: &ProviderCall) -> &str {
    call.last_message()["content"]
        .as_str()
        .expect("the provider receives a text brief")
}

pub(super) fn brief_data(call: &ProviderCall) -> Value {
    let brief = run_brief(call);
    let (_, data) = brief
        .rsplit_once('\n')
        .expect("the brief ends with JSON data");
    serde_json::from_str(data).unwrap_or_else(|error| panic!("invalid brief data: {error}"))
}

fn assert_rerun_brief(call: &ProviderCall) {
    let brief = run_brief(call);
    assert!(
        brief.contains("rerun after an Agent Daemon restart"),
        "{brief}"
    );
    assert!(
        brief.contains("partly completed external actions"),
        "{brief}"
    );
}

pub(super) async fn scheduled_result(stream: &mut ReplyStream) -> Value {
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
async fn scheduled_task_discovery_is_scoped_to_a_bot_turn() {
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let db = directory.path().join("plans/.metheus/metheus.sqlite3");
    let daemon = Daemon::start_with_model(&db, &provider, super::FULL_CONTEXT_MODEL).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let other = daemon.create(&client).await;
    let request = "Schedule a parcel check tomorrow at noon in Europe/Paris.";
    let mut stream = ReplyStream::new(daemon.send(&client, id, request).await);
    let first = provider.next().await;
    assert!(
        !first.body["messages"][0]
            .to_string()
            .contains("list_mcp_resources")
    );
    let call = discover_in_chat(&mut provider, first).await;
    let result = call.last_message()["content"].as_str().unwrap();
    assert!(result.contains(TOOL) && !result.contains("list_mcp_resources"));

    let mut ordinary = ReplyStream::new(daemon.send(&client, bot_id(&other), "Hello.").await);
    let unrelated = provider.next().await;
    assert_discovery_offer(&unrelated);
    chat_reply(unrelated, &mut ordinary, "Hello.").await;

    call.tools(&[(
        "list",
        TOOL,
        json!({"action":"list", "timeZone":"Europe/Paris"}),
    )])
    .await;
    let call = provider.next().await;
    assert!(tool_definition(&call, TOOL).is_some());
    let listed = tool_json(&call);
    assert_eq!(listed["plans"], json!([]));
    assert_eq!(listed["timeZone"], "Europe/Paris");
    let tomorrow = DateTime::parse_from_rfc3339(listed["localNow"].as_str().unwrap())
        .unwrap()
        .date_naive()
        .succ_opt()
        .unwrap();
    let noon = format!("{tomorrow}T12:00:00");
    let mut args = json!({"action":"create", "name":"Parcel check", "localTime": noon,
        "timeZone":"Europe/Paris", "instructions":"Look up the parcel status.",
        "evidence":"An earlier request does not authorize this plan."});
    call.tools(&[("unverified", TOOL, args.clone())]).await;
    let call = provider.next().await;
    assert!(plans(&daemon, &client, id).await.is_empty());
    args["evidence"] = json!(request);
    call.tools(&[("create", TOOL, args)]).await;
    let call = provider.next().await;
    assert!(tool_definition(&call, TOOL).is_some());
    let saved = tool_json(&call);
    assert_eq!(saved["plan"]["timeZone"], "Europe/Paris");
    assert!(
        saved["nextLocalOccurrence"]
            .as_str()
            .unwrap()
            .starts_with(&noon)
    );
    assert_eq!(plans(&daemon, &client, id).await, [saved["plan"].clone()]);
    chat_reply(
        call,
        &mut stream,
        "Scheduled for tomorrow at noon in Europe/Paris.",
    )
    .await;

    let mut ordinary = ReplyStream::new(daemon.send(&client, id, "What is 3 times 4?").await);
    let call = provider.next().await;
    assert_discovery_offer(&call);
    chat_reply(call, &mut ordinary, "12").await;
    daemon.stop().await;
}

pub(super) async fn messages_tool(call: ProviderCall, id: &str, name: &str, args: Value) {
    for frame in [
        json!({"type":"message_start", "message":{"id":"msg_discovery", "type":"message",
            "role":"assistant", "model":call.body["model"], "content":[], "stop_reason":null,
            "stop_sequence":null, "usage":{"input_tokens":3, "output_tokens":1}}}),
        json!({"type":"content_block_start", "index":0, "content_block":{
            "type":"tool_use", "id":id, "name":name, "input":{}}}),
    ] {
        call.frame(frame.to_string()).await;
    }
    if args != json!({}) {
        call.frame(
            json!({"type":"content_block_delta", "index":0, "delta":{
            "type":"input_json_delta", "partial_json":args.to_string()}})
            .to_string(),
        )
        .await;
    }
    for frame in [
        json!({"type":"content_block_stop", "index":0}),
        json!({"type":"message_delta", "delta":{"stop_reason":"tool_use", "stop_sequence":null},
            "usage":{"output_tokens":2}}),
        json!({"type":"message_stop"}),
    ] {
        call.frame(frame.to_string()).await;
    }
}

#[tokio::test]
async fn scheduled_task_discovery_offers_the_native_tool_in_anthropic_messages() {
    const MODEL: &str = "claude-haiku-4-5";
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let db = directory.path().join("plans/.metheus/metheus.sqlite3");
    let daemon = Daemon::start(&db, &provider).await;
    put_settings(
        &client,
        &daemon,
        json!({"provider":"anthropic", "model":MODEL, "apiKey":super::ANTHROPIC_KEY}),
        StatusCode::OK,
    )
    .await;
    let bot = daemon.create(&client).await;
    let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&bot), "List my tasks.").await);
    let call = provider.next().await;
    call.assert_request(super::MESSAGES_PATH, MODEL, super::ANTHROPIC_KEY);
    assert_discovery_offer(&call);
    messages_tool(call, "toolu_discovery", DISCOVER_TOOL, json!({})).await;
    let continued = provider.next().await;
    assert!(
        tool_definition(&continued, TOOL).unwrap()["input_schema"]["required"]
            .as_array()
            .unwrap()
            .contains(&json!("action"))
    );
    continued
        .messages_reply("Scheduled Tasks are available.")
        .await;
    assert_eq!(
        stream.expect("fragment").await["text"],
        "Scheduled Tasks are available."
    );
    assert_eq!(
        stream.expect("committed").await["text"],
        "Scheduled Tasks are available."
    );
    daemon.stop().await;
}

#[tokio::test]
async fn an_interrupted_precheck_action_reruns_with_the_original_finding() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut provider = Provider::start().await;
    let (daemon, workspace) = super::host_tools::start(directory.path(), &provider).await;
    let release = workspace.join("release.json");
    std::fs::write(&release, r#"{"version":"2.0"}"#).unwrap();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let request =
        "Use a webhook to check release.json and report only new versions with read-only access.";
    let precheck = json!({"kind":"script", "inputs":[{"path":"release.json", "format":"json"}],
        "expression":r#"{"op":"input","source":0,"pointer":"/version"}"#,
        "expectedJson":r#""1.0""#});
    let (mut stream, call, saved) = chat_tool(
        &daemon,
        &client,
        id,
        &mut provider,
        request,
        json!({
            "action":"create", "name":"Releases", "instructions":"Report new versions.",
            "trigger":{"kind":"webhook"}, "precheck":precheck, "reportingMode":"new_findings",
            "permissionMode":"read_only", "evidence":request,
        }),
    )
    .await;
    let plan = &saved["plan"];
    assert_eq!(plan["trigger"], json!({"kind":"webhook"}));
    assert_eq!(plan["precheck"], precheck);
    assert_eq!(plan["reportingMode"], "new_findings");
    assert_eq!(plan["permissionMode"], "read_only");
    chat_reply(call, &mut stream, "The release webhook is ready.").await;

    let task = plan["id"].as_str().unwrap();
    let setup: Value = client
        .get(format!(
            "{}/bots/{id}/scheduled-tasks/{task}/webhook",
            daemon.url
        ))
        .bearer_auth(SETTINGS_TOKEN)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let path = setup["path"].as_str().unwrap();
    let webhook = |daemon: &Daemon| {
        client
            .post(format!("{}{path}", daemon.url))
            .bearer_auth(setup["token"].as_str().unwrap())
            .json(&json!({"release":"2.0"}))
            .send()
    };
    let response = webhook(&daemon).await.unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let run = provider.next().await;
    let finding =
        json!({"kind":"script", "paths":["release.json"], "previous":"1.0", "current":"2.0"});
    assert_eq!(brief_data(&run), finding);
    assert!(tool_definition(&run, DISCOVER_TOOL).is_none());
    assert!(tool_definition(&run, TOOL).is_none());
    assert!(tool_definition(&run, "read").is_none());
    assert!(tool_definition(&run, "write").is_none());
    let initial = run.body["tools"].clone();
    let mut run = run;
    for (name, status) in [
        ("write", "no_match"),
        (TOOL, "no_match"),
        ("read", "summaries"),
    ] {
        let (next, result) = discovery::search(
            &mut provider,
            run,
            &format!("lookup_{name}"),
            json!({"query":name,"summaries_only":true}),
        )
        .await;
        assert_eq!(result["status"], status, "{result}");
        assert_eq!(next.body["tools"], initial);
        run = next;
    }
    let run = super::tool_discovery_search::load_native(&mut provider, run, "read").await;
    super::host_tools::tool(
        run,
        1,
        "read",
        json!({"target":"Laptop", "path":"Documents/release.json"}),
    )
    .await;
    let run = provider.next().await;
    assert!(super::host_tools::latest_result(&run).contains("Scheduled Task is read-only"));
    run.tools(&[(
        "write",
        "write",
        json!({"target":"host", "path":"forbidden.txt", "content":"should not be written"}),
    )])
    .await;
    let run = provider.next().await;
    assert!(super::host_tools::latest_result(&run).contains("Scheduled Task is read-only"));
    assert!(!workspace.join("forbidden.txt").exists());
    daemon.stop().await;
    drop(run);

    // A new Precheck would see 3.0 or compare against the already recorded 2.0.
    std::fs::write(&release, r#"{"version":"3.0"}"#).unwrap();
    let daemon = Daemon::start(&db, &provider).await;
    let rerun = provider.next().await;
    assert_rerun_brief(&rerun);
    assert_eq!(brief_data(&rerun), finding);
    let mut events = daemon.events(&client, id, 0).await;
    reply(
        rerun,
        r#"{"findings":[{"key":"release:2.0","text":"Version 2.0 is out."}]}"#,
    )
    .await;
    assert_eq!(
        scheduled_result(&mut events).await["text"],
        "Version 2.0 is out."
    );

    std::fs::write(&release, r#"{"version":"2.0"}"#).unwrap();
    assert_eq!(
        webhook(&daemon).await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    timeout(DEADLINE, async {
        while plans(&daemon, &client, id).await[0]["running"]
            .as_bool()
            .unwrap()
        {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the unchanged Precheck ends the Run");
    assert!(provider.calls.try_recv().is_err());

    std::fs::remove_file(&release).unwrap();
    assert_eq!(
        webhook(&daemon).await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    let failed = provider.next().await;
    assert_eq!(
        brief_data(&failed)["problem"]["code"],
        "precheck_input_unreadable"
    );
    reply(failed, "The release file could not be read.").await;
    assert_eq!(
        scheduled_result(&mut events).await["text"],
        "The release file could not be read."
    );
    assert_eq!(
        transcript(&daemon.read(&client, id).await)
            .iter()
            .filter(|(_, text)| text.contains("Version 2.0 is out."))
            .count(),
        1
    );
    daemon.stop().await;
}

#[tokio::test]
async fn scheduled_task_restores_at_deadline_and_publishes_one_final_report_during_chat() {
    const REQUEST: &str = "Schedule a parcel check in eight seconds in Etc/UTC.";
    const FINAL: &str = "The parcel arrived at the north depot.";
    const NEW_MODEL: &str = "new-model";
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("scheduled/.metheus/metheus.sqlite3");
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
    assert!(tool_definition(&scheduled, TOOL).is_none());
    assert!(tool_definition(&scheduled, DISCOVER_TOOL).is_none());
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
    assert!(tool_definition(&lookup, DISCOVER_TOOL).is_none());
    assert!(tool_definition(&lookup, TOOL).is_none());
    reply(continuation, "I have delegated the manifest lookup.").await;
    lookup
        .tools(&[("unavailable", DISCOVER_TOOL, json!({}))])
        .await;
    let lookup = provider.next().await;
    assert_eq!(lookup.last_message()["role"], "tool");
    assert!(
        lookup.last_message()["content"]
            .as_str()
            .unwrap()
            .contains("There is no tool named `discover_scheduled_tasks`")
    );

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
    assert_eq!(detached.expect("item").await["work"]["status"], "queued");
    let checkpoint = detached.cursor.unwrap();
    drop(detached);

    let mut events = daemon.events(&client, id, 0).await;
    let mut unrelated = ReplyStream::new(daemon.send(&client, id, "Tell me a short joke.").await);
    let root = provider.next().await;
    assert_eq!(root.body["model"], NEW_MODEL);
    assert_discovery_offer(&root);
    let task = tool_definition(&root, "task").unwrap();
    let characters = task["description"].as_str().unwrap().chars().count()
        + task["parameters"].to_string().chars().count();
    assert!(characters <= 2_000, "task uses {characters} characters");
    root.text("A short joke").await;
    assert_eq!(unrelated.expect("fragment").await["text"], "A short joke");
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
    assert_eq!(result["text"], FINAL);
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
    let db = directory.path().join("scheduled/.metheus/metheus.sqlite3");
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
        "Parcel delivered."
    );
    chat.finish().await;
    assert_eq!(held.expect("error").await["code"], "turn_empty_model_reply");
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
    let daemon = Daemon::start_with_model(
        &directory.path().join("plans/.metheus/metheus.sqlite3"),
        &provider,
        super::FULL_CONTEXT_MODEL,
    )
    .await;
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
    let stop = "Stop the active parcel check.";
    let mut stream = ReplyStream::new(daemon.send(&client, id, stop).await);
    let call = provider.next().await;
    assert_discovery_offer(&call);
    call.tools(&[("status", "work_status", json!({}))]).await;
    let call = provider.next().await;
    let work = tool_json(&call);
    assert_eq!(work[0]["scheduledTask"]["id"], output["plan"]["id"]);
    call.tools(&[(
        "stop",
        "stop_work",
        json!({"agent":work[0]["agent"], "evidence":stop}),
    )])
    .await;
    let call = provider.next().await;
    let guidance = super::host_tools::latest_result(&call);
    assert!(guidance.contains("tool_search") && guidance.contains(DISCOVER_TOOL));
    chat_reply(
        call,
        &mut stream,
        "Cancelling this Run also removes the one-time plan.",
    )
    .await;
    assert!(!run.frames.is_closed());
    let history = daemon.read(&client, id).await;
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
    assert_eq!(
        transcript(&daemon.read(&client, id).await),
        transcript(&history)
    );
    daemon.stop().await;
}

#[tokio::test]
async fn one_time_failure_notifies_without_timeline_items_and_can_be_dismissed_after_restart() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("failure/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let request = "Schedule the parcel check in three seconds in Etc/UTC.";
    let token = super::host_tools::pair(&daemon, &client, "Scheduled Action desktop").await;
    let mut alerts = ReplyStream::new(
        client
            .get(format!("{}/conversations/events", daemon.url))
            .bearer_auth(token)
            .send()
            .await
            .unwrap(),
    );
    alerts.expect("caught_up").await;
    let (mut stream, call, saved) = chat_tool(
        &daemon,
        &client,
        id,
        &mut provider,
        request,
        create(request, 3),
    )
    .await;
    chat_reply(call, &mut stream, "Scheduled.").await;
    let action = provider.next().await;
    let before = daemon.snapshot(&client, id).await;
    let mut events = daemon
        .events(
            &client,
            id,
            before["cursor"].as_str().unwrap().parse().unwrap(),
        )
        .await;
    action.finish().await;
    assert_eq!(events.until("scheduled_tasks").await, Value::Null);
    let notice = alerts.expect("device_notification").await;
    assert_eq!(notice["kind"], "actionable_failure");
    assert_eq!(notice["destination"], "scheduled_tasks");
    assert_eq!(notice["bot"], id);
    assert!(notice.get("toolId").is_none());
    assert_eq!(daemon.snapshot(&client, id).await["items"], before["items"]);
    let list = scheduled_tasks_list(&daemon, &client, id).await;
    let failure = &list["failures"][0];
    assert_eq!(list["plans"], json!([]));
    assert_eq!(failure["task"], saved["plan"]["id"]);
    assert_eq!(failure["taskName"], "Parcel check");
    assert_eq!(failure["problem"]["code"], "scheduled_action_failed");
    assert_eq!(failure["deletedOneTimePlan"], true);
    assert!(failure["failedAt"].is_number());
    assert!(failure["settingsShortcut"].is_null());
    daemon.stop().await;

    let daemon = Daemon::start(&db, &provider).await;
    assert_eq!(scheduled_tasks_list(&daemon, &client, id).await, list);
    let run = failure["run"].as_str().unwrap();
    let cursor = daemon.snapshot(&client, id).await["cursor"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let mut events = daemon.events(&client, id, cursor).await;
    let dismiss = || {
        client
            .delete(format!(
                "{}/bots/{id}/scheduled-tasks/failures/{run}",
                daemon.url
            ))
            .bearer_auth(SETTINGS_TOKEN)
            .send()
    };
    assert_eq!(dismiss().await.unwrap().status(), StatusCode::NO_CONTENT);
    assert_eq!(events.until("scheduled_tasks").await, Value::Null);
    assert_eq!(dismiss().await.unwrap().status(), StatusCode::NO_CONTENT);
    assert_eq!(
        scheduled_tasks_list(&daemon, &client, id).await,
        json!({"plans": [], "failures": []})
    );
    daemon.stop().await;
}

#[tokio::test]
async fn transient_action_retries_are_bounded_and_authentication_requires_provider_settings() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut provider = Provider::start().await;
    let (daemon, workspace) = super::host_tools::start(directory.path(), &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let webhook = webhooks::Webhook::create(&daemon, &client, id, &mut provider).await;
    webhook.accept(&daemon, &client, &json!({"build": 5})).await;
    let active_run_id = || {
        rusqlite::Connection::open(&db)
            .unwrap()
            .query_row("SELECT active_run FROM scheduled_tasks", [], |row| {
                row.get::<_, [u8; 16]>(0)
            })
            .unwrap()
    };
    let first = provider.next().await;
    let run = active_run_id();
    assert!(run_brief(&first).contains(r#"{"build":5}"#));
    assert!(!run_brief(&first).contains("Retry this Action"));
    first
        .tools(&[(
            "write",
            "write",
            json!({"target":"host", "path":"retry-marker.txt", "content":"saved"}),
        )])
        .await;
    let continued = provider.next().await;
    assert_eq!(
        std::fs::read_to_string(workspace.join("retry-marker.txt")).unwrap(),
        "saved"
    );
    let before_failure = daemon.snapshot(&client, id).await;
    continued.text("Partial Action output").await;
    drop(continued);

    for _ in 0..2 {
        let retry = provider.next().await;
        assert_eq!(active_run_id(), run);
        let brief = run_brief(&retry);
        assert!(brief.contains(r#"{"build":5}"#));
        assert!(brief.contains("Retry this Action"));
        assert!(brief.contains("Completed external operations for this Run: write (Agent Daemon)"));
        assert!(!brief.contains("retry-marker.txt"));
        retry.text("Partial Action output").await;
        drop(retry);
    }
    let [failure]: [Value; 1] = wait_for_failures(&daemon, &client, id, 1)
        .await
        .try_into()
        .unwrap();
    assert_eq!(failure["problem"]["code"], "turn_provider_unavailable");
    assert_eq!(failure["settingsShortcut"], "providers");
    assert_eq!(
        daemon.snapshot(&client, id).await["items"],
        before_failure["items"]
    );
    assert!(provider.calls.try_recv().is_err());

    put_settings(
        &client,
        &daemon,
        json!({"provider": "openai", "model": MODEL, "apiKey": super::REJECTED_API_KEY}),
        StatusCode::OK,
    )
    .await;
    webhook.accept(&daemon, &client, &json!({"build": 6})).await;
    drop(provider.next().await);
    let failures = wait_for_failures(&daemon, &client, id, 2).await;
    assert_eq!(
        failures[0]["problem"]["code"],
        "scheduled_action_provider_setup_required"
    );
    assert_eq!(failures[0]["settingsShortcut"], "providers");
    assert!(!failures[0].to_string().contains(super::REJECTED_API_KEY));
    assert_ne!(failures[0]["run"], failure["run"]);
    assert!(provider.calls.try_recv().is_err());

    let stale = failure["run"].as_str().unwrap();
    let dismiss = || {
        client
            .delete(format!(
                "{}/bots/{id}/scheduled-tasks/failures/{stale}",
                daemon.url
            ))
            .bearer_auth(SETTINGS_TOKEN)
            .send()
    };
    for _ in 0..2 {
        assert_eq!(dismiss().await.unwrap().status(), StatusCode::NO_CONTENT);
    }
    assert_eq!(
        scheduled_tasks_list(&daemon, &client, id).await["failures"],
        json!([&failures[0]])
    );

    put_settings(
        &client,
        &daemon,
        json!({"provider": "openai", "model": MODEL, "apiKey": OPENAI_KEY}),
        StatusCode::OK,
    )
    .await;
    webhook.accept(&daemon, &client, &json!({"build": 7})).await;
    reply(provider.next().await, "Build 7 passed.").await;
    wait_for_failures(&daemon, &client, id, 0).await;
    daemon.stop().await;
}

#[tokio::test]
async fn an_action_that_cannot_spawn_leaves_a_coded_failure() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("spawn-failure/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let request = "Schedule a parcel check when I send a webhook.";
    let args = json!({"action": "create", "name": "Parcel check", "evidence": request,
        "instructions": "Look up the parcel status.", "trigger": {"kind": "webhook"}});
    let (mut stream, call, saved) =
        chat_tool(&daemon, &client, id, &mut provider, request, args).await;
    chat_reply(call, &mut stream, "Scheduled.").await;
    let webhook = webhooks::Webhook::from_plan(&daemon, &client, id, &saved["plan"]).await;
    daemon.stop().await;

    // Inject an invalid saved title to make Rig refuse before calling the model.
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute("UPDATE scheduled_tasks SET name = ''", [])
        .unwrap();
    let daemon = Daemon::start(&db, &provider).await;
    webhook
        .accept(&daemon, &client, &json!({"parcel": 1}))
        .await;
    let [failure]: [Value; 1] = wait_for_failures(&daemon, &client, id, 1)
        .await
        .try_into()
        .unwrap();
    assert_eq!(failure["task"], saved["plan"]["id"]);
    assert_eq!(failure["problem"]["code"], "scheduled_action_failed");
    assert!(provider.calls.try_recv().is_err());
    assert_eq!(
        transcript(&daemon.read(&client, id).await),
        [("user", request), ("assistant", "Scheduled.")]
    );
    daemon.stop().await;
}

#[tokio::test]
async fn a_replacement_plan_with_the_same_name_keeps_the_original_failure_separate() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("retry/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = Daemon::start_with_model(&db, &provider, super::FULL_CONTEXT_MODEL).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let request = "Schedule the parcel check in three seconds in Etc/UTC.";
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
    provider.next().await.finish().await;
    let failures = wait_for_failures(&daemon, &client, id, 1).await;
    assert!(plans(&daemon, &client, id).await.is_empty());

    // A new plan may share the name of the removed one-time plan.
    let replacement = "Schedule a new parcel check for later with different instructions.";
    let mut args = create(replacement, 3600);
    args["instructions"] = json!("Read the replacement plan's records.");
    let (mut stream, call, output) =
        chat_tool(&daemon, &client, id, &mut provider, replacement, args).await;
    chat_reply(call, &mut stream, "The new plan is saved.").await;
    daemon.stop().await;

    let daemon = Daemon::start_with_model(&db, &provider, super::FULL_CONTEXT_MODEL).await;
    let list = scheduled_tasks_list(&daemon, &client, id).await;
    assert_eq!(list["plans"], json!([&output["plan"]]));
    assert_eq!(list["failures"], json!(failures));
    assert_eq!(list["failures"][0]["taskName"], list["plans"][0]["name"]);
    assert_ne!(list["failures"][0]["task"], list["plans"][0]["id"]);
    daemon.stop().await;
}

#[tokio::test]
async fn an_interrupted_one_time_task_reruns_and_is_removed_after_completion() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("restart/.metheus/metheus.sqlite3");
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
    wait_for_occurrence(occurrence(&output["plan"]) + 100).await;
    let daemon = Daemon::start(&db, &provider).await;
    assert!(plans(&daemon, &client, id).await.is_empty());
    let request = "Schedule another parcel check in three seconds in Etc/UTC.";
    let (mut stream, call, output) = chat_tool(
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
    let rerun = provider.next().await;
    assert_rerun_brief(&rerun);
    assert!(run_brief(&rerun).contains("Look up the parcel status."));
    assert_eq!(
        brief_data(&rerun),
        time_trigger(occurrence(&output["plan"]))
    );
    let running = plans(&daemon, &client, id).await;
    assert_eq!(running.len(), 1);
    assert_eq!(running[0]["id"], output["plan"]["id"]);
    assert_eq!(running[0]["running"], true);

    let mut events = daemon.events(&client, id, 0).await;
    reply(rerun, "The parcel arrived after restart.").await;
    assert_eq!(
        scheduled_result(&mut events).await["text"],
        "The parcel arrived after restart."
    );
    assert!(plans(&daemon, &client, id).await.is_empty());
    assert!(provider.calls.try_recv().is_err());
    daemon.stop().await;
}

#[tokio::test]
async fn recurring_action_retry_preserves_the_admitted_brief_when_the_plan_is_edited() {
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = Daemon::start_with_model(
        &directory
            .path()
            .join("recurring-retry/.metheus/metheus.sqlite3"),
        &provider,
        super::FULL_CONTEXT_MODEL,
    )
    .await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let request = "Check the parcel every five seconds.";
    let (mut stream, call, output) = chat_tool(
        &daemon,
        &client,
        id,
        &mut provider,
        request,
        interval(request, 5),
    )
    .await;
    chat_reply(call, &mut stream, "Scheduled.").await;
    let plan = &output["plan"]["id"];
    let action = provider.next().await;

    let correction = "For future checks, read only the replacement records and repeat hourly.";
    let (mut stream, call, _) = chat_tool(
        &daemon,
        &client,
        id,
        &mut provider,
        correction,
        json!({"action": "edit", "id": plan, "evidence": correction,
            "instructions": "Read only the replacement records.",
            "recurrence": {"kind": "interval", "seconds": 3600}}),
    )
    .await;
    chat_reply(call, &mut stream, "Future checks updated.").await;
    action.text("Partial result").await;
    drop(action);
    let attempt = provider.next().await;
    let brief = attempt.last_message().to_string();
    assert!(brief.contains("Look up the parcel status."), "{brief}");
    assert!(!brief.contains("replacement records"), "{brief}");
    reply(attempt, "The parcel arrived.").await;
    let plans = plans(&daemon, &client, id).await;
    assert_eq!(&plans[0]["id"], plan);
    assert_eq!(plans[0]["recurrence"]["seconds"], 3600);
    daemon.stop().await;
}

#[tokio::test]
async fn recurring_scheduled_task_can_edit_calendar_rules_and_keeps_its_zone() {
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = Daemon::start_with_model(
        &directory.path().join("calendar/.metheus/metheus.sqlite3"),
        &provider,
        super::FULL_CONTEXT_MODEL,
    )
    .await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let request = "Check parcels daily at noon in America/New_York.";
    let (mut stream, call, created) = chat_tool(
        &daemon,
        &client,
        id,
        &mut provider,
        request,
        json!({
            "action": "create", "name": "Parcel check", "instructions": "Look up parcels.",
            "timeZone": "America/New_York", "evidence": request,
            "recurrence": {"kind": "daily", "time": "12:00:00"},
        }),
    )
    .await;
    let task = &created["plan"]["id"];
    assert_eq!(created["plan"]["enabled"], true);
    assert_eq!(created["plan"]["recurrence"]["kind"], "daily");
    assert!(
        created["nextLocalOccurrence"]
            .as_str()
            .unwrap()
            .contains("T12:00:00")
    );
    chat_reply(call, &mut stream, "Scheduled daily in America/New_York.").await;

    let zone = "Remember Europe/Paris as my default time zone.";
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
    chat_reply(provider.next().await, &mut stream, "Saved Europe/Paris.").await;

    for (request, rule) in [
        (
            "Move the parcel check to Mondays and Thursdays at 9:30.",
            json!({"kind": "weekdays", "days": [1, 4], "time": "09:30:00"}),
        ),
        (
            "Move the parcel check to the 31st of each month at 9:30.",
            json!({"kind": "monthly", "day": 31, "time": "09:30:00"}),
        ),
    ] {
        let (mut stream, call, edited) = chat_tool(
            &daemon,
            &client,
            id,
            &mut provider,
            request,
            json!({
                "action": "edit", "id": task, "evidence": request, "recurrence": rule,
            }),
        )
        .await;
        let plan = &edited["plan"];
        assert_eq!(plan["recurrence"], rule);
        assert_eq!(plan["timeZone"], "America/New_York");
        let local = edited["nextLocalOccurrence"].as_str().unwrap();
        assert!(local.contains("T09:30:00"));
        let date = DateTime::parse_from_rfc3339(local).unwrap();
        if rule["kind"] == "monthly" {
            assert_eq!(date.day(), 31);
        } else {
            assert!([1, 4].contains(&date.weekday().number_from_monday()));
        }
        assert_eq!(plans(&daemon, &client, id).await, vec![plan.clone()]);
        chat_reply(
            call,
            &mut stream,
            "Updated the schedule in America/New_York.",
        )
        .await;
    }
    daemon.stop().await;
}

#[tokio::test]
async fn recurring_scheduled_task_edits_future_runs_and_toggles_from_chat_and_drawer() {
    const STEP: i64 = 4000;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = Daemon::start_with_model(
        &directory.path().join("toggle/.metheus/metheus.sqlite3"),
        &provider,
        super::FULL_CONTEXT_MODEL,
    )
    .await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    let request = "Check parcels every four seconds in Etc/UTC.";
    let before = Utc::now().timestamp_millis();
    let (mut stream, call, created) = chat_tool(
        &daemon,
        &client,
        id,
        &mut provider,
        request,
        interval(request, 4),
    )
    .await;
    let first = occurrence(&created["plan"]);
    assert!((before..=Utc::now().timestamp_millis()).contains(&(first - STEP)));
    let task = created["plan"]["id"].as_str().unwrap();
    chat_reply(call, &mut stream, "Scheduled every four seconds.").await;
    let active = provider.next().await;
    assert!(
        active
            .last_message()
            .to_string()
            .contains("Look up the parcel status.")
    );

    let edit = "On future parcel checks, inspect the sender.";
    let mut stream = ReplyStream::new(daemon.send(&client, id, edit).await);
    let first_call = provider.next().await;
    let call = discover_in_chat(&mut provider, first_call).await;
    call.tools(&[("list", TOOL, json!({"action":"list"}))])
        .await;
    let call = provider.next().await;
    let listed = tool_json(&call);
    let listed_plan = &listed["plans"][0];
    assert_eq!(listed_plan["id"], task);
    call.tools(&[(
        "edit",
        TOOL,
        json!({
            "action":"edit", "id":listed_plan["id"], "evidence":edit,
            "instructions":"Inspect the sender.",
        }),
    )])
    .await;
    let call = provider.next().await;
    let edited = tool_json(&call);
    assert_eq!(edited["plan"]["running"], true);
    assert_eq!(occurrence(&edited["plan"]), first + STEP);
    chat_reply(
        call,
        &mut stream,
        "Updated the instructions for future Runs.",
    )
    .await;
    reply(active, "Original parcel lookup finished.").await;
    assert!(
        scheduled_result(&mut events).await["text"]
            .as_str()
            .unwrap()
            .contains("Original parcel lookup finished.")
    );

    let active = provider.next().await;
    assert!(
        active
            .last_message()
            .to_string()
            .contains("Inspect the sender.")
    );
    let toggle = |bot: &str, enabled| {
        client
            .patch(format!("{}/bots/{bot}/scheduled-tasks/{task}", daemon.url))
            .json(&json!({"enabled": enabled}))
    };
    let other = daemon.create(&client).await;
    assert_eq!(
        toggle(bot_id(&other), false).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        toggle(id, false).send().await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    timeout(DEADLINE, active.frames.closed())
        .await
        .expect("the active Run stops");
    let disabled = &plans(&daemon, &client, id).await[0];
    assert_eq!(disabled["enabled"], false);
    assert_eq!(disabled["running"], false);
    assert_eq!(disabled["nextOccurrence"], Value::Null);
    wait_for_occurrence(first + 2 * STEP + 100).await;
    assert!(
        provider.calls.try_recv().is_err(),
        "disabled occurrence started"
    );

    let enable = "Enable the parcel check again.";
    let (mut stream, call, enabled) = chat_tool(
        &daemon,
        &client,
        id,
        &mut provider,
        enable,
        json!({
            "action": "enable", "id": task, "evidence": enable,
        }),
    )
    .await;
    let resumed = occurrence(&enabled["plan"]);
    assert_eq!(resumed, first + 3 * STEP);
    chat_reply(call, &mut stream, "Enabled the parcel check.").await;
    let active = provider.next().await;
    assert!(
        active
            .last_message()
            .to_string()
            .contains("Inspect the sender.")
    );

    let disable = "Disable the parcel check.";
    let (mut stream, call, output) = chat_tool(
        &daemon,
        &client,
        id,
        &mut provider,
        disable,
        json!({
            "action": "disable", "id": task, "evidence": disable,
        }),
    )
    .await;
    assert_eq!(output["plan"]["enabled"], false);
    assert_eq!(output["nextLocalOccurrence"], Value::Null);
    chat_reply(call, &mut stream, "Disabled the parcel check.").await;
    timeout(DEADLINE, active.frames.closed())
        .await
        .expect("chat also stops the Run");
    assert_eq!(
        toggle(id, true).send().await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        occurrence(&plans(&daemon, &client, id).await[0]),
        resumed + STEP
    );
    let history = daemon.read(&client, id).await;
    assert_eq!(
        transcript(&history)
            .iter()
            .filter(
                |(role, text)| *role == "assistant" && *text == "Original parcel lookup finished."
            )
            .count(),
        1
    );
    daemon.stop().await;
}

#[tokio::test]
async fn chat_controls_target_one_scheduled_run_and_leave_the_next_occurrence_enabled() {
    const PRIMARY: &str = "Check the Alder parcel in the north depot.";
    const INDEPENDENT: &str = "Count the Birch parcels.";
    const CORRECTION: &str = "Check Alder in the south depot for this Run.";
    const OBSOLETE: &str = "Alder north result GRN-807.";
    const CORRECTED: &str = "Alder south result BLU-159.";
    const STOPPED: &str = "Stopped Alder result RED-316.";
    const BIRCH: &str = "There are twelve Birch parcels.";
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = Daemon::start(
        &directory
            .path()
            .join("run-controls/.metheus/metheus.sqlite3"),
        &provider,
    )
    .await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let request = "Schedule an Alder check every eight seconds in Etc/UTC.";
    let mut args = interval(request, 8);
    args["name"] = json!("Alder check");
    args["instructions"] = json!(PRIMARY);
    let (mut stream, call, primary) =
        chat_tool(&daemon, &client, id, &mut provider, request, args).await;
    let task = &primary["plan"]["id"];
    chat_reply(call, &mut stream, "Alder check scheduled.").await;

    let request = "Schedule the Birch count every nine seconds in Etc/UTC.";
    let mut args = interval(request, 9);
    args["name"] = json!("Birch count");
    args["instructions"] = json!(INDEPENDENT);
    let (mut stream, call, independent) =
        chat_tool(&daemon, &client, id, &mut provider, request, args).await;
    chat_reply(call, &mut stream, "Birch count scheduled.").await;
    let (alder, birch) = scheduled_run_pair(&mut provider, PRIMARY, INDEPENDENT).await;

    for (prompt, response) in [
        (
            "How is the Alder check going?",
            "The Alder check is running.",
        ),
        (
            "How is that scheduled work going?",
            "Do you mean the Alder check or the Birch count?",
        ),
    ] {
        let mut stream = ReplyStream::new(daemon.send(&client, id, prompt).await);
        let call = provider.next().await;
        assert_eq!(call.last_message()["content"], prompt);
        call.tools(&[("status", "work_status", json!({}))]).await;
        let call = provider.next().await;
        let work: Vec<Value> =
            serde_json::from_str(call.last_message()["content"].as_str().unwrap()).unwrap();
        assert_eq!(work.len(), 2);
        assert!(
            work.iter()
                .any(|run| run["title"] == "Alder check" && run["state"] == "running")
        );
        assert!(work.iter().any(|run| run["title"] == "Birch count"
            && run["state"] == "running"
            && run["scheduledTask"]["id"] == independent["plan"]["id"]));
        chat_reply(call, &mut stream, response).await;
        assert!(!alder.frames.is_closed());
        assert!(!birch.frames.is_closed());
    }

    let mut stream = ReplyStream::new(daemon.send(&client, id, CORRECTION).await);
    let root = provider.next().await;
    root.tools(&[("status", "work_status", json!({}))]).await;
    let root = provider.next().await;
    let work: Vec<Value> =
        serde_json::from_str(root.last_message()["content"].as_str().unwrap()).unwrap();
    let run = work
        .iter()
        .find(|run| run["scheduledTask"]["id"] == *task)
        .unwrap();
    assert_eq!(run["scheduledTask"]["recurring"], true);
    let alder_id = run["agent"].as_str().unwrap();
    root.tools(&[(
        "correct",
        "redirect_work",
        json!({"agent": alder_id, "text": CORRECTION, "evidence": CORRECTION}),
    )])
    .await;
    let root = provider.next().await;
    assert!(
        root.last_message()
            .to_string()
            .contains("Correction sent to Alder check")
    );
    chat_reply(
        root,
        &mut stream,
        "I sent the correction to the active Alder Run.",
    )
    .await;
    assert_eq!(
        plans(&daemon, &client, id)
            .await
            .iter()
            .find(|plan| plan["id"] == *task)
            .unwrap()["instructions"],
        PRIMARY
    );

    let mut events = daemon.events(&client, id, 0).await;
    reply(alder, OBSOLETE).await;
    let revised = provider.next().await;
    assert!(revised.last_message().to_string().contains(CORRECTION));
    assert!(!birch.frames.is_closed());
    reply(revised, CORRECTED).await;
    assert!(
        scheduled_result(&mut events).await["text"]
            .as_str()
            .unwrap()
            .contains(CORRECTED)
    );

    let alder = provider.next().await;
    assert!(alder.last_message().to_string().contains(PRIMARY));
    assert!(!alder.body["messages"].to_string().contains(CORRECTION));
    let next = occurrence(
        plans(&daemon, &client, id)
            .await
            .iter()
            .find(|plan| plan["id"] == *task)
            .unwrap(),
    );
    // A partial answer already received from the provider must never become a final result.
    alder.text(STOPPED).await;
    let stop = "Stop only the current Alder check.";
    let mut stream = ReplyStream::new(daemon.send(&client, id, stop).await);
    provider
        .next()
        .await
        .tools(&[("status", "work_status", json!({}))])
        .await;
    let root = provider.next().await;
    let work: Vec<Value> =
        serde_json::from_str(root.last_message()["content"].as_str().unwrap()).unwrap();
    let new_run = work
        .iter()
        .find(|run| run["scheduledTask"]["id"] == *task)
        .unwrap()["agent"]
        .as_str()
        .unwrap();
    assert_ne!(new_run, alder_id);
    root.tools(&[(
        "old",
        "stop_work",
        json!({"agent": alder_id, "evidence": stop}),
    )])
    .await;
    let root = provider.next().await;
    assert!(
        !alder.frames.is_closed(),
        "a stale Run ID cannot stop the current occurrence"
    );
    root.tools(&[(
        "stop",
        "stop_work",
        json!({"agent": new_run, "evidence": stop}),
    )])
    .await;
    let root = provider.next().await;
    assert!(
        root.last_message()
            .to_string()
            .contains("Future occurrences remain enabled")
    );
    timeout(DEADLINE, alder.frames.closed())
        .await
        .expect("Alder's in-flight model call stops");
    chat_reply(
        root,
        &mut stream,
        "The current Alder Run stopped. Its schedule is still enabled.",
    )
    .await;
    let current = plans(&daemon, &client, id).await;
    let plan = current.iter().find(|plan| plan["id"] == *task).unwrap();
    assert_eq!(plan["enabled"], true);
    assert_eq!(plan["running"], false);
    assert_eq!(occurrence(plan), next);
    assert!(!birch.frames.is_closed());
    reply(birch, BIRCH).await;
    assert!(
        scheduled_result(&mut events).await["text"]
            .as_str()
            .unwrap()
            .contains(BIRCH)
    );

    let mut events = daemon.events(&client, id, events.cursor.unwrap()).await;
    let (alder, birch) = scheduled_run_pair(&mut provider, PRIMARY, INDEPENDENT).await;
    assert!(!birch.frames.is_closed());
    reply(alder, "Alder ran again on schedule.").await;
    assert!(
        scheduled_result(&mut events).await["text"]
            .as_str()
            .unwrap()
            .contains("Alder ran again on schedule.")
    );
    let history = daemon.read(&client, id).await;
    let replies = transcript(&history);
    assert!(
        replies
            .iter()
            .all(|(_, text)| !text.contains(OBSOLETE) && !text.contains(STOPPED))
    );
    assert_eq!(
        replies
            .iter()
            .filter(|(role, text)| *role == "assistant"
                && matches!(*text, CORRECTED | "Alder ran again on schedule."))
            .count(),
        2
    );
    daemon.stop().await;
}

async fn scheduled_run_pair(
    provider: &mut Provider,
    primary: &str,
    independent: &str,
) -> (ProviderCall, ProviderCall) {
    let first = provider.next().await;
    let second = provider.next().await;
    let (primary_call, independent_call) = if first.last_message().to_string().contains(primary) {
        (first, second)
    } else {
        (second, first)
    };
    assert!(primary_call.last_message().to_string().contains(primary));
    assert!(
        independent_call
            .last_message()
            .to_string()
            .contains(independent)
    );
    (primary_call, independent_call)
}

pub(super) fn time_trigger(deadline: i64) -> Value {
    json!({"kind": "time", "occurrence": DateTime::from_timestamp_millis(deadline).unwrap()})
}

async fn wait_for_held_time_trigger(daemon: &Daemon, client: &Client, bot: &str, next: i64) {
    timeout(DEADLINE, async {
        loop {
            let plan = &plans(daemon, client, bot).await[0];
            assert_eq!(plan["running"], true);
            if occurrence(plan) >= next {
                assert_eq!(occurrence(plan), next, "only one occurrence elapsed");
                break;
            }
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("the overlapping occurrence advances the schedule");
}

#[tokio::test]
async fn recurring_scheduled_task_restores_pending_overlap_and_skips_downtime() {
    const STEP: i64 = 3000;
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("recurring-restart/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let request = "Check parcels every three seconds in Etc/UTC.";
    let (mut stream, call, created) = chat_tool(
        &daemon,
        &client,
        id,
        &mut provider,
        request,
        interval(request, 3),
    )
    .await;
    let first = occurrence(&created["plan"]);
    chat_reply(call, &mut stream, "Scheduled every three seconds.").await;
    let active = provider.next().await;
    wait_for_held_time_trigger(&daemon, &client, id, first + 2 * STEP).await;
    assert!(
        provider.calls.try_recv().is_err(),
        "overlapping Run started"
    );
    daemon.stop().await;
    drop(active);

    wait_for_occurrence(first + 2 * STEP + 100).await;
    let daemon = Daemon::start(&db, &provider).await;
    // The interrupted occurrence reruns before the accepted overlap.
    let rerun = provider.next().await;
    assert_rerun_brief(&rerun);
    assert_eq!(brief_data(&rerun), time_trigger(first));
    assert!(
        provider.calls.try_recv().is_err(),
        "pending Run overlapped the rerun"
    );
    let mut events = daemon.events(&client, id, 0).await;
    reply(rerun, "Finished the interrupted parcel check.").await;
    assert!(
        scheduled_result(&mut events).await["text"]
            .as_str()
            .unwrap()
            .contains("Finished the interrupted parcel check.")
    );
    let pending = provider.next().await;
    assert_eq!(brief_data(&pending), time_trigger(first + STEP));
    let restored = &plans(&daemon, &client, id).await[0];
    assert_eq!(occurrence(restored), first + 3 * STEP);
    assert_eq!(restored["running"], true);
    reply(pending, "Handled the pending parcel check.").await;
    assert!(
        scheduled_result(&mut events).await["text"]
            .as_str()
            .unwrap()
            .contains("Handled the pending parcel check.")
    );
    assert!(
        timeout(Duration::from_millis(250), provider.calls.recv())
            .await
            .is_err()
    );
    let scheduled = provider.next().await;
    assert!(Utc::now().timestamp_millis() >= first + 3 * STEP);
    assert!(
        scheduled.last_message()["content"]
            .as_str()
            .unwrap()
            .ends_with("Look up the parcel status.")
    );
    // Hold the first future occurrence until another one is recorded, then finish it live.
    wait_for_held_time_trigger(&daemon, &client, id, first + 5 * STEP).await;
    assert!(
        provider.calls.try_recv().is_err(),
        "overlapping Run started"
    );
    reply(scheduled, "Parcel found after restart.").await;
    assert_eq!(
        scheduled_result(&mut events).await["text"],
        "Parcel found after restart."
    );
    let pending = provider.next().await;
    assert_eq!(brief_data(&pending), time_trigger(first + 4 * STEP));
    reply(pending, "Handled the live overlap.").await;
    assert_eq!(
        scheduled_result(&mut events).await["text"],
        "Handled the live overlap."
    );
    let plan = &plans(&daemon, &client, id).await[0];
    assert_eq!(occurrence(plan), first + 5 * STEP);
    assert_eq!(plan["running"], false);
    assert!(provider.calls.try_recv().is_err());
    daemon.stop().await;
}

#[tokio::test]
async fn scheduled_findings_publish_images_only_with_new_finding_text() {
    use super::host_tools::write_pixel;

    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, workspace) =
        super::host_tools::start_for_model(directory.path(), &provider, "gpt-4.1-mini").await;
    write_pixel(&workspace.join("chart.png"));
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let request = "Run a read-only check when I send a webhook and report only new findings.";
    let (mut stream, call, saved) = chat_tool(&daemon, &client, id, &mut provider, request, json!({
        "action":"create", "name":"Charts", "instructions":"Attach the chart when it is a finding.",
        "trigger":{"kind":"webhook"}, "reportingMode":"new_findings", "permissionMode":"read_only", "evidence":request,
    })).await;
    chat_reply(call, &mut stream, "The chart webhook is ready.").await;
    let task = saved["plan"]["id"].as_str().unwrap();
    let setup: Value = client
        .get(format!(
            "{}/bots/{id}/scheduled-tasks/{task}/webhook",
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
    let trigger = || {
        client
            .post(format!("{}{}", daemon.url, setup["path"].as_str().unwrap()))
            .bearer_auth(setup["token"].as_str().unwrap())
            .json(&json!({}))
            .send()
    };
    let mut events = daemon.events(&client, id, 0).await;

    assert_eq!(trigger().await.unwrap().status(), StatusCode::ACCEPTED);
    stage_chart(&mut provider, &daemon, id, &mut events)
        .await
        .finish()
        .await;
    timeout(DEADLINE, async {
        while plans(&daemon, &client, id).await[0]["running"] == true {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the image-only Run settles");
    assert_eq!(
        transcript(&daemon.read(&client, id).await),
        [
            ("user", request),
            ("assistant", "The chart webhook is ready.")
        ]
    );

    assert_eq!(trigger().await.unwrap().status(), StatusCode::ACCEPTED);
    reply(
        stage_chart(&mut provider, &daemon, id, &mut events).await,
        r#"{"findings":[{"key":"chart:1","text":"Chart one is ready."}]}"#,
    )
    .await;
    let result = scheduled_result(&mut events).await;
    assert_eq!(
        result["text"].as_str().unwrap().trim(),
        "Chart one is ready."
    );
    assert_eq!(result["attachments"][0]["name"], "chart.png");

    assert_eq!(trigger().await.unwrap().status(), StatusCode::ACCEPTED);
    reply(
        stage_chart(&mut provider, &daemon, id, &mut events).await,
        "Malformed findings",
    )
    .await;
    stage_chart(&mut provider, &daemon, id, &mut events)
        .await
        .finish()
        .await;
    timeout(DEADLINE, async {
        while plans(&daemon, &client, id).await[0]["running"] == true {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the image-only corrective attempt completes successfully");
    assert_eq!(
        scheduled_tasks_list(&daemon, &client, id).await["failures"],
        json!([])
    );
    let snapshot = daemon.read(&client, id).await;
    let last = snapshot["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(last["id"], result["id"]);

    assert_eq!(trigger().await.unwrap().status(), StatusCode::ACCEPTED);
    let cancelled = stage_chart(&mut provider, &daemon, id, &mut events).await;
    assert_eq!(
        client
            .delete(format!("{}/bots/{id}/scheduled-tasks/{task}", daemon.url))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    timeout(DEADLINE, cancelled.frames.closed())
        .await
        .expect("The cancelled Run stops its model call");
    let snapshot = daemon.read(&client, id).await;
    let committed_images: usize = snapshot["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["attachments"].as_array())
        .map(Vec::len)
        .sum();
    assert_eq!(committed_images, 1);
    daemon.stop().await;
}

async fn stage_chart(
    provider: &mut Provider,
    daemon: &Daemon,
    id: &str,
    events: &mut ReplyStream,
) -> ProviderCall {
    let run = provider.next().await;
    let run = super::tool_discovery_search::load_native(provider, run, "attach_images").await;
    assert!(tool_definition(&run, "write").is_none());
    run.text("I am collecting the chart for findings validation.")
        .await;
    run.tools(&[("attach", "attach_images", json!({"paths":["chart.png"]}))])
        .await;
    super::host_tools::decide_attachments(daemon, id, events, &json!(["chart.png"]), "approve")
        .await;
    let run = provider.next().await;
    assert!(super::host_tools::latest_result(&run).contains("Attached 1"));
    run
}
