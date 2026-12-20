#[path = "work_control_live.rs"]
mod live;

use super::{
    Daemon, Provider, ProviderCall, ReplyStream, bot_id, chat_reply, http_client, transcript,
};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::timeout;

/// A paired executor that hands each dispatched operation to a test-controlled future.
pub(super) struct ToolExecutor<'a> {
    client: &'a reqwest::Client,
    token: &'a str,
    session: String,
    events: ReplyStream,
}

impl<'a> ToolExecutor<'a> {
    pub(super) async fn connect(
        daemon: &Daemon,
        client: &'a reqwest::Client,
        token: &'a str,
    ) -> Self {
        let url = format!("{}/api/desktop-tools", daemon.url);
        let mut events =
            ReplyStream::new(client.get(&url).bearer_auth(token).send().await.unwrap());
        let ready = events.expect("ready").await;
        let session = format!("{url}/{}", ready["session"].as_str().unwrap());
        Self {
            client,
            token,
            session,
            events,
        }
    }

    pub(super) async fn execute_next(
        &mut self,
        tool: impl Future<Output = metheus_protocol::target_device::Execution>,
    ) -> Value {
        let request = self.events.expect("request").await;
        let id = request["id"].as_str().unwrap();
        let execution = tool.await;
        self.client
            .post(format!("{}/{id}", self.session))
            .bearer_auth(self.token)
            .json(&execution)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        request
    }
}

#[tokio::test]
async fn repeated_work_status_forces_one_summary_and_leaves_the_next_turn_unrestricted() {
    use super::bot_cards::expect_tool_result;
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, _) =
        super::host_tools::start_for_model(directory.path(), &provider, super::FULL_CONTEXT_MODEL)
            .await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut stream = ReplyStream::new(daemon.send(&client, id, "Check my work.").await);
    for call in ["first", "second", "third", "fourth", "fifth"] {
        provider
            .next()
            .await
            .tools(&[(call, "work_status", json!({}))])
            .await;
    }
    let summary = provider.next().await;
    expect_tool_result(&summary, "third", "repeated_tool_call");
    expect_tool_result(
        &summary,
        "fifth",
        "Summarize progress and check with the user",
    );
    assert_eq!(summary.body["tool_choice"], "none");
    assert!(super::scheduled_tasks::tool_definition(&summary, "tool_search").is_none());
    chat_reply(
        summary,
        &mut stream,
        "No active work. Should I start anything?",
    )
    .await;

    let mut stream = ReplyStream::new(daemon.send(&client, id, "Check once more.").await);
    let fresh = provider.next().await;
    assert_ne!(fresh.body["tool_choice"], "none");
    fresh.tools(&[("again", "work_status", json!({}))]).await;
    let done = provider.next().await;
    expect_tool_result(&done, "again", "[]");
    chat_reply(done, &mut stream, "Still no active work.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_paired_tool_stays_in_flight_until_released() {
    use super::{
        desktop_tools, host_tools, steer::tool_barrier, tool_discovery_search::load_native,
    };
    use metheus_protocol::target_device::Execution;

    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, _) = host_tools::start(directory.path(), &provider).await;
    let client = http_client();
    let token = desktop_tools::pair(&daemon, &client, "Laptop").await;
    let mut desktop = ToolExecutor::connect(&daemon, &client, &token).await;
    let bot = daemon.create(&client).await;
    let mut reply = ReplyStream::new(
        daemon
            .send_as(
                &client,
                bot_id(&bot),
                "Read Documents/build.txt on Laptop.",
                &token,
            )
            .await,
    );
    let first = provider.next().await;
    let call = load_native(&mut provider, first, "read").await;
    host_tools::tool(
        call,
        1,
        "read",
        json!({"target": "Laptop", "path": "Documents/build.txt"}),
    )
    .await;
    let (tool, entered) = tool_barrier();
    let executor = desktop.execute_next(tool);
    let controller = async {
        let release = entered.await;
        assert!(provider.calls.try_recv().is_err());
        release.send(Execution::Denied {}).unwrap();
    };
    let (request, ()) = tokio::join!(executor, controller);
    assert_eq!(request["name"], "read");
    let next = provider.next().await;
    assert!(host_tools::latest_result(&next).contains("denied"));
    chat_reply(next, &mut reply, "The read was denied.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_streaming_call_can_pause_after_a_frame_and_observe_disconnect() {
    let mut provider = Provider::start_with_observers(super::ObserverReplies::Scripted).await;
    let request = http_client()
        .post(format!("{}{}", provider.url, super::CHAT_PATH))
        .json(&json!({"model": super::MODEL, "stream": true, "messages": []}));
    let client = tokio::spawn(request.send());
    let call = provider.next_stream().await;
    let frames = call.sse().await;
    let prefix = "data: {\"choices\":[{\"delta\":{\"content\":\"blue\"}}]}\n\n";
    frames.send(Ok(prefix.to_owned())).await.unwrap();
    let mut response = client.await.unwrap().unwrap();
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    let mut received = Vec::new();
    while received.len() < prefix.len() {
        received.extend_from_slice(&response.chunk().await.unwrap().unwrap());
    }
    assert_eq!(received, prefix.as_bytes());
    assert!(!frames.is_closed());
    drop(response);
    timeout(super::DEADLINE, frames.closed()).await.unwrap();
}

#[tokio::test]
async fn replacing_thinking_disconnects_each_stream_and_records_unknown_usage_once() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let mut command = Daemon::command(&db, &provider);
    command
        .arg("--file-logs")
        .env("METHEUS_AGENT_MODEL", super::MODEL)
        .env("OPENAI_API_KEY", super::BOOTSTRAP_KEY);
    let daemon = Daemon::launch(command).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut replies = vec![ReplyStream::new(
        daemon.send(&client, id, "Read the label.").await,
    )];
    let mut call = provider.next_stream().await;
    for chat in ["The blue one.", "On the left."] {
        let frames = call.sse().await;
        frames
            .send(Ok(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Obsolete\"}}]}\n\n"
                    .into(),
            ))
            .await
            .unwrap();
        replies.push(ReplyStream::new(daemon.send(&client, id, chat).await));
        call = provider.next_stream().await;
        timeout(super::DEADLINE, frames.closed())
            .await
            .expect("old transport canceled");
        assert!(call.body.to_string().contains(chat));
        assert!(!call.body.to_string().contains("Obsolete"));
    }
    call.text("Blue, left.").await;
    for mut stream in replies {
        assert_eq!(stream.expect("committed").await["text"], "Blue, left.");
        assert!(stream.next().await.is_none());
    }
    daemon.stop().await;
    let logs =
        std::fs::read_to_string(super::daemon_home(&db).join("logs/agent-daemon.log")).unwrap();
    let attempts: Vec<_> = logs
        .lines()
        .filter(|line| line.contains("model_attempt_cancelled"))
        .collect();
    assert_eq!(attempts.len(), 2);
    let mut ids = std::collections::HashSet::new();
    for attempt in attempts {
        let receipt: Value =
            serde_json::from_str(attempt.split_once("receipt=").unwrap().1).unwrap();
        assert!(ids.insert(receipt["request_id"].as_str().unwrap().to_owned()));
        assert_eq!(receipt["provider"], "openai");
        assert_eq!(receipt.get("usage"), Some(&Value::Null));
        assert!(attempt.contains("unknown"));
        assert!(!attempt.contains("tokens"));
    }
}

const PRIMARY: &str = "Look up parcel Alder in the north depot.";
const INDEPENDENT: &str = "Check the count for parcel Birch.";

fn task(title: &str, prompt: &str) -> Value {
    json!({"description": title, "prompt": prompt})
}

async fn pair(provider: &mut Provider) -> (ProviderCall, ProviderCall, ProviderCall) {
    provider
        .next()
        .await
        .tools(&[
            ("alder", "task", task("Locate parcel Alder", PRIMARY)),
            ("birch", "task", task("Count parcel Birch", INDEPENDENT)),
        ])
        .await;
    let (mut root, mut primary, mut independent) = (None, None, None);
    for _ in 0..3 {
        let call = provider.next().await;
        let last = call.last_message();
        let slot = if last["role"] == "tool" {
            &mut root
        } else if last.to_string().contains(PRIMARY) {
            &mut primary
        } else {
            assert!(last.to_string().contains(INDEPENDENT), "{last}");
            &mut independent
        };
        assert!(slot.replace(call).is_none(), "duplicate fixture call");
    }
    (root.unwrap(), primary.unwrap(), independent.unwrap())
}

pub(super) fn task_id<'a>(call: &'a ProviderCall, title: &str) -> &'a str {
    call.chat_messages()
        .iter()
        .filter(|m| m["role"] == "tool")
        .filter_map(|m| m["content"].as_str())
        .find(|text| text.contains(title))
        .and_then(|text| text.split('`').nth(1))
        .expect("Rig returned the delegated task ID")
}

async fn lookup(provider: &mut Provider, call: ProviderCall, prompt: &str) -> ProviderCall {
    call.tools(&[("lookup", "task", task("Read parcel label", prompt))])
        .await;
    let one = provider.next().await;
    let two = provider.next().await;
    let (continued, reader) = if one.last_message()["role"] == "tool" {
        (one, two)
    } else {
        (two, one)
    };
    assert!(reader.last_message().to_string().contains(prompt));
    let args = json!({"agent": continued.started_agent()});
    continued.tools(&[("hold", "wait", args)]).await;
    reader
}

async fn reply(call: ProviderCall, text: &str) {
    call.text(text).await;
}

async fn wait_for_reply(daemon: &Daemon, client: &reqwest::Client, bot: &str, text: &str) -> Value {
    timeout(super::DEADLINE, async {
        loop {
            let history = daemon.read(client, bot).await;
            if transcript(&history).contains(&("assistant", text)) {
                return history;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("detached report committed in the original Conversation")
}

#[tokio::test]
async fn only_the_corrected_subagent_step_can_write_the_label() {
    const TASK: &str = "Log the job in job.txt, then save the north label in north.txt.";
    const CORRECTION: &str = "Use south.txt instead and leave north.txt untouched.";
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, workspace) = super::host_tools::start(directory.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut initial = ReplyStream::new(daemon.send(&client, id, TASK).await);
    provider
        .next()
        .await
        .tools(&[(
            "label",
            "task",
            json!({"description": "Save label", "prompt": TASK, "tools": ["write"]}),
        )])
        .await;
    let (root, log) = provider.delegated_calls(TASK).await;
    let target = task_id(&root, "Save label").to_owned();
    chat_reply(root, &mut initial, "Saving the label.").await;
    let write = |path| json!({"target": "bot_computer", "path": path, "content": "label"});
    log.tools(&[("logged", "write", write("job.txt"))]).await;
    let old = provider.next().await;
    assert_eq!(
        std::fs::read_to_string(workspace.join("job.txt")).unwrap(),
        "label"
    );

    let mut correction = ReplyStream::new(daemon.send(&client, id, CORRECTION).await);
    provider
        .next()
        .await
        .tools(&[(
            "change",
            "redirect_work",
            json!({"agent": target, "text": CORRECTION, "evidence": CORRECTION}),
        )])
        .await;
    chat_reply(
        provider.next().await,
        &mut correction,
        "Switched to south.txt.",
    )
    .await;
    old.tools(&[("obsolete", "write", write("north.txt"))])
        .await;
    let corrected = provider.next().await;
    assert!(corrected.body["messages"].to_string().contains(CORRECTION));
    for (call, receipt) in [
        ("logged", "Executed. write completed"),
        ("obsolete", "Not executed. write did not run"),
    ] {
        assert!(
            corrected.chat_messages().iter().any(|message| {
                message["role"] == "tool"
                    && message["tool_call_id"] == call
                    && message["content"]
                        .as_str()
                        .is_some_and(|text| text.contains(receipt))
            }),
            "missing {receipt} in {}",
            corrected.body["messages"]
        );
    }
    assert!(!workspace.join("north.txt").try_exists().unwrap());
    corrected
        .tools(&[("current", "write", write("south.txt"))])
        .await;
    let done = provider.next().await;
    assert_eq!(
        std::fs::read_to_string(workspace.join("south.txt")).unwrap(),
        "label"
    );
    reply(done, "Saved south.txt.").await;
    reply(provider.next().await, "Saved the new label.").await;
    daemon.stop().await;
    assert!(!workspace.join("north.txt").try_exists().unwrap());
}

#[tokio::test]
async fn a_correction_updates_one_lookup_when_the_obsolete_result_returns_late() {
    const START: &str = "Locate Alder in the north depot and count Birch.";
    const CORRECTION: &str = "Look for Alder in the south depot instead.";
    const OBSOLETE: &str = "North depot label: GRN-807";
    const CURRENT: &str = "South depot label: BLU-159";
    const BIRCH: &str = "Birch count: 12";
    const FINAL: &str = "Alder is BLU-159 in the south depot. Birch count is 12.";
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let daemon = Daemon::start(
        &directory
            .path()
            .join("conversation/.metheus/metheus.sqlite3"),
        &provider,
    )
    .await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut started = ReplyStream::new(daemon.send(&client, id, START).await);
    let (root, alder, birch) = pair(&mut provider).await;
    let alder_id = task_id(&root, "Locate parcel Alder").to_owned();
    let old_lookup = lookup(&mut provider, alder, "Read Alder in the north depot.").await;
    chat_reply(root, &mut started, "Both checks are underway.").await;

    let mut correction = ReplyStream::new(daemon.send(&client, id, CORRECTION).await);
    let call = provider.next().await;
    assert_eq!(call.last_message()["content"], CORRECTION);
    call.tools(&[(
        "redirect",
        "redirect_work",
        json!({"agent": alder_id, "text": CORRECTION, "evidence": CORRECTION}),
    )])
    .await;
    // The correction releases Alder immediately, while its old lookup is still running.
    let first = provider.next().await;
    let second = provider.next().await;
    let (root, resumed) = if first.last_message()["role"] == "tool" {
        (first, second)
    } else {
        (second, first)
    };
    assert!(
        root.last_message()
            .to_string()
            .contains("for its next step")
    );
    assert!(resumed.last_message().to_string().contains(CORRECTION));
    super::bot_cards::expect_tool_result(&resumed, "hold", "parent correction");
    chat_reply(root, &mut correction, "Alder now uses the south depot.").await;
    // A deliberate new wait after reading the correction must still receive
    // the late report, with the stale result masked by redirect_work.
    let old = task_id(&resumed, "Read parcel label").to_owned();
    resumed
        .tools(&[("late", "wait", json!({"agent": old}))])
        .await;

    reply(birch, BIRCH).await;
    let root = provider.next().await;
    let birch_report = root.last_message().to_string();
    assert!(birch_report.contains(BIRCH), "{birch_report}");
    reply(root, BIRCH).await;

    reply(old_lookup, OBSOLETE).await;
    let alder = provider.next().await;
    let history = alder.body["messages"].to_string();
    assert!(
        history.contains(PRIMARY),
        "Alder owns the continuation: {history}"
    );
    assert!(
        !history.contains(INDEPENDENT),
        "Birch receives no correction: {history}"
    );
    let corrected_at = history.find(CORRECTION).unwrap_or_else(|| {
        panic!("the running Alder Subagent must receive the correction: {history}")
    });
    let superseded_at = history
        .find("Result superseded by the user's correction.")
        .expect("the returned north lookup is identified as superseded");
    assert!(
        corrected_at < superseded_at,
        "the north report arrived after the correction"
    );
    assert!(
        !history.contains(OBSOLETE),
        "the obsolete report cannot supply active evidence"
    );
    assert!(
        !task_id(&alder, "Read parcel label").is_empty(),
        "the old task result still identifies the coordinating Subagent"
    );
    assert!(
        alder
            .chat_messages()
            .iter()
            .any(|message| { message["role"] == "tool" && message["tool_call_id"] == "late" }),
        "the new wait has a paired result"
    );
    let new_lookup = lookup(&mut provider, alder, "Read Alder in the south depot.").await;
    reply(new_lookup, CURRENT).await;
    let alder = provider.next().await;
    assert!(alder.last_message().to_string().contains(CURRENT));
    reply(alder, CURRENT).await;
    let root = provider.next().await;
    assert!(root.last_message().to_string().contains(CURRENT));
    let history = root.body["messages"].to_string();
    assert!(history.contains(BIRCH));
    assert!(!history.contains(OBSOLETE));
    reply(root, FINAL).await;

    let history = wait_for_reply(&daemon, &client, id, FINAL).await;
    assert!(
        transcript(&history)
            .iter()
            .all(|(_, text)| !text.contains("GRN-807"))
    );
    let correction_id = history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "user" && message["text"] == CORRECTION)
        .expect("the correction is in Message History")["id"]
        .as_i64()
        .unwrap();
    let mut events = daemon.events(&client, id, correction.cursor.unwrap()).await;
    let mut states = Vec::new();
    while let Some((name, event)) = events.next().await {
        let work = &event["work"];
        if name == "item" && work["messageId"] == correction_id {
            let state = work["status"].as_str().expect("work status");
            states.push(state.to_owned());
            if state == "completed" {
                break;
            }
        }
    }
    assert_eq!(states, ["waiting", "completed"]);
    daemon.stop().await;

    let daemon = Daemon::start(
        &directory
            .path()
            .join("conversation/.metheus/metheus.sqlite3"),
        &provider,
    )
    .await;
    let mut follow_up =
        ReplyStream::new(daemon.send(&client, id, "Who checked the parcels?").await);
    let root = provider.next().await;
    let history = root.body["messages"].to_string();
    assert!(
        history.contains("Subagent report from Locate parcel Alder: South depot label: BLU-159"),
        "{history}"
    );
    assert!(history.contains("Subagent report from Count parcel Birch: Birch count: 12"));
    assert!(!history.contains(OBSOLETE));
    chat_reply(root, &mut follow_up, "Two parcel reviewers.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn progress_and_ambiguity_preserve_work_until_a_targeted_cancel() {
    const PROGRESS: &str = "How are the parcel checks going?";
    const CANCEL: &str = "Cancel the Alder lookup and keep the Birch count going.";
    const FINAL: &str = "The Birch count is 12.";
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let daemon = Daemon::start(
        &directory
            .path()
            .join("conversation/.metheus/metheus.sqlite3"),
        &provider,
    )
    .await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut started = ReplyStream::new(daemon.send(&client, id, "Check Alder and Birch.").await);
    let (root, alder, birch) = pair(&mut provider).await;
    let alder_id = task_id(&root, "Locate parcel Alder").to_owned();
    let birch_id = task_id(&root, "Count parcel Birch").to_owned();
    let alder_lookup = lookup(&mut provider, alder, "Read the Alder label.").await;
    chat_reply(root, &mut started, "Both checks are underway.").await;

    let mut progress = ReplyStream::new(daemon.send(&client, id, PROGRESS).await);
    let root = provider.next().await;
    assert_eq!(root.last_message()["content"], PROGRESS);
    root.tools(&[("status", "work_status", json!({}))]).await;
    let root = provider.next().await;
    let active = root.last_message()["content"].as_str().unwrap();
    let work: Value = serde_json::from_str(active).expect("the Agent receives both live statuses");
    assert_eq!(work.as_array().unwrap().len(), 2);
    for (id, title) in [
        (&alder_id, "Locate parcel Alder"),
        (&birch_id, "Count parcel Birch"),
    ] {
        assert!(
            work.as_array().unwrap().iter().any(|item| {
                item["agent"].as_str().unwrap().starts_with(id)
                    && item["title"] == title
                    && item["state"] == "running"
            }),
            "missing live status for {title}: {work}"
        );
    }
    chat_reply(root, &mut progress, "Alder and Birch are both in progress.").await;

    for (ambiguous, question) in [
        (
            "Use Tuesday's record for that check.",
            "Which check should use Tuesday's record, Alder or Birch?",
        ),
        (
            "Cancel that check.",
            "Which check should I cancel, Alder or Birch?",
        ),
    ] {
        let mut stream = ReplyStream::new(daemon.send(&client, id, ambiguous).await);
        let root = provider.next().await;
        assert_eq!(root.last_message()["content"], ambiguous);
        chat_reply(root, &mut stream, question).await;
        assert!(
            !alder_lookup.response.is_closed(),
            "Alder is still in progress"
        );
        assert!(!birch.response.is_closed(), "Birch is still in progress");
    }

    let mut cancel = ReplyStream::new(daemon.send(&client, id, CANCEL).await);
    let root = provider.next().await;
    assert_eq!(root.last_message()["content"], CANCEL);
    root.tools(&[(
        "stop",
        "stop_work",
        json!({"agent": alder_id, "evidence": CANCEL}),
    )])
    .await;
    let root = provider.next().await;
    assert!(
        root.body["messages"]
            .to_string()
            .contains("Stop requested for Locate parcel Alder")
    );
    timeout(super::DEADLINE, alder_lookup.response.closed())
        .await
        .expect("Rig closed the cancelled lookup's in-flight model stream");
    assert!(
        !birch.response.is_closed(),
        "the independent lookup is still running"
    );
    chat_reply(
        root,
        &mut cancel,
        "I stopped Alder. Birch is still running.",
    )
    .await;

    reply(birch, "Birch tally: 12.").await;
    let root = provider.next().await;
    assert!(root.last_message().to_string().contains("Birch tally: 12."));
    reply(root, FINAL).await;
    wait_for_reply(&daemon, &client, id, FINAL).await;
    daemon.stop().await;
}
