use std::fs;
use std::time::Duration;

use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::time::timeout;

use super::host_tools::{next_tool_event, pair, start};
use super::{
    DEADLINE, Daemon, Provider, ProviderCall, ReplyStream, SETTINGS_TOKEN, bot_id, chat_reply,
    http_client, timeline_items, timeline_position, transcript,
};

pub(super) async fn offer(events: &mut ReplyStream) -> Value {
    timeout(DEADLINE, async {
        loop {
            let event = next_tool_event(events).await;
            if event["subagent"] == true && event["retry"].is_object() {
                return event;
            }
        }
    })
    .await
    .expect("Subagent failure offers a retry")
}

pub(super) async fn confirm(
    daemon: &Daemon,
    client: &Client,
    bot: &str,
    offer: &Value,
) -> StatusCode {
    let operation = offer["id"]
        .as_str()
        .expect("retry offer has an operation ID");
    client
        .post(format!("{}/bots/{bot}/tools/{operation}/retry", daemon.url))
        .bearer_auth(super::SETTINGS_TOKEN)
        .send()
        .await
        .unwrap()
        .status()
}

async fn answer(call: ProviderCall, text: &str) {
    call.text(text).await;
    call.finish().await;
}

async fn timeline_page_before(daemon: &Daemon, client: &Client, bot: &str, before: i64) -> Value {
    client
        .get(format!(
            "{}/bots/{bot}/timeline?before={before}&limit=1",
            daemon.url
        ))
        .bearer_auth(SETTINGS_TOKEN)
        .send()
        .await
        .expect("fetch Conversation Timeline page")
        .error_for_status()
        .expect("Conversation Timeline page is available")
        .json()
        .await
        .expect("decode Conversation Timeline page")
}

#[tokio::test]
async fn ordinary_subagent_retry_uses_delivered_corrections_and_selects_one_failure() {
    const BRIEF: &str = "Check the north depot and write the receipt.";
    const OTHER: &str = "Count the crates.";
    const CORRECTION: &str = "Use the south depot for the receipt instead.";
    const RESULT: &str = "The south depot receipt is verified.";
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let (daemon, workspace) = start(directory.path(), &provider).await;
    super::host_tools::write_pixel(&workspace.join("receipt.png"));
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut initial = ReplyStream::new(
        daemon
            .send(&client, id, "Delegate both depot checks.")
            .await,
    );
    provider
        .next()
        .await
        .tools(&[
            (
                "receipt",
                "task",
                json!({"description": "Receipt", "prompt": BRIEF, "tools": ["write", "attach_images"]}),
            ),
            (
                "crates",
                "task",
                json!({"description": "Crates", "prompt": OTHER}),
            ),
        ])
        .await;
    let (mut root, mut receipt, mut crates) = (None, None, None);
    for _ in 0..3 {
        let call = provider.next().await;
        let message = call.last_message();
        if message["role"] == "tool" {
            root = Some(call);
        } else if message.to_string().contains(BRIEF) {
            receipt = Some(call);
        } else {
            assert!(message.to_string().contains(OTHER), "{message}");
            crates = Some(call);
        }
    }
    let root = root.expect("root can acknowledge both delegations");
    let receipt_id = root
        .chat_messages()
        .iter()
        .filter_map(|m| m["content"].as_str())
        .find(|text| text.contains("on \"Receipt\""))
        .and_then(|text| text.split('`').nth(1))
        .expect("Rig returned the Receipt Subagent ID")
        .to_owned();
    chat_reply(root, &mut initial, "Both checks are running.").await;

    let mut correction = ReplyStream::new(daemon.send(&client, id, CORRECTION).await);
    provider
        .next()
        .await
        .tools(&[(
            "correct",
            "redirect_work",
            json!({
                "agent": receipt_id, "text": CORRECTION, "evidence": CORRECTION,
            }),
        )])
        .await;
    chat_reply(
        provider.next().await,
        &mut correction,
        "The receipt now uses the south depot.",
    )
    .await;
    receipt
        .expect("Receipt Subagent started")
        .tools(&[(
            "record",
            "write",
            json!({
                "path": "receipt.txt", "content": "fixture receipt",
            }),
        )])
        .await;
    let receipt = provider.next().await;
    assert!(receipt.body["messages"].to_string().contains(CORRECTION));
    assert_eq!(
        fs::read_to_string(workspace.join("receipt.txt")).unwrap(),
        "fixture receipt"
    );
    let mut reports = daemon.events(&client, id, correction.cursor.unwrap()).await;
    receipt.finish().await;
    let report = provider.next().await;
    assert!(report.body["messages"].to_string().contains("Failed:"));
    answer(report, "The receipt check failed.").await;
    assert_eq!(
        reports.until("committed").await["text"],
        "The receipt check failed."
    );
    crates.expect("Crates Subagent started").finish().await;
    let report = provider.next().await;
    assert_eq!(
        report.body["messages"]
            .to_string()
            .matches("Failed:")
            .count(),
        1,
        "the earlier failure must not reappear in the second report's Turn"
    );
    answer(report, "The crate count failed.").await;

    // Reconnect to the event stream after both reports. A title and a stable ID identify
    // each eligible operation even though both failed for the same reason.
    let mut events = daemon.events(&client, id, 0).await;
    let receipt = offer(&mut events).await;
    let crates = offer(&mut events).await;
    assert_eq!(receipt["name"], "Receipt");
    assert_eq!(crates["name"], "Crates");
    assert_eq!(receipt["problem"]["code"], "tool_subagent_failed");
    assert!(receipt["problem"].get("output").is_none());
    assert_eq!(receipt["retry"]["outcomeUnknown"], true);
    assert_eq!(crates["retry"]["outcomeUnknown"], false);
    assert!(!receipt.to_string().contains(CORRECTION));
    let other_bot = daemon.create(&client).await;
    assert_eq!(
        confirm(&daemon, &client, bot_id(&other_bot), &receipt).await,
        StatusCode::CONFLICT
    );
    assert_eq!(
        confirm(&daemon, &client, id, &receipt).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        confirm(&daemon, &client, id, &receipt).await,
        StatusCode::CONFLICT
    );
    let attempted = provider.next().await;
    let brief = attempted.last_message().to_string();
    assert!(
        brief.contains(BRIEF) && brief.contains(CORRECTION),
        "{brief}"
    );
    assert!(!brief.contains(OTHER), "{brief}");
    assert!(super::scheduled_tasks::tool_definition(&attempted, "read").is_none());
    assert!(super::scheduled_tasks::tool_definition(&attempted, "attach_images").is_none());
    super::host_tools::tool(
        attempted,
        1,
        "attach_images",
        json!({"paths": ["receipt.png"]}),
    )
    .await;
    let attempted = provider.next().await;
    assert!(super::host_tools::latest_result(&attempted).contains("require Daemon-host reads"));
    answer(attempted, RESULT).await;

    let running = next_tool_event(&mut events).await;
    assert_eq!(running["retryOf"], receipt["id"]);
    let completed = loop {
        let event = next_tool_event(&mut events).await;
        if event["id"] == running["id"] {
            break event;
        }
        assert_eq!(event["name"], "attach_images");
        assert!(event["retry"].is_null());
    };
    assert_eq!(completed["status"], "completed", "{completed}");
    let snapshot = daemon.snapshot(&client, id).await;
    let reply = timeline_items(&snapshot)
        .last()
        .expect("the retry reply is the latest Conversation Timeline item");
    assert_eq!(
        reply["message"]["role"], "assistant",
        "expected an assistant reply in the Conversation Snapshot, got {reply}"
    );
    let before = timeline_position(reply) + 1;
    let page = timeline_page_before(&daemon, &client, id, before).await;
    let [paged_reply] = timeline_items(&page) else {
        panic!("expected one retry reply in the Conversation Timeline page, got {page}");
    };
    assert_eq!(
        [
            reply["message"]["text"].as_str(),
            paged_reply["message"]["text"].as_str(),
        ],
        [Some(RESULT), Some(RESULT)],
        "retry reply text in the Conversation Snapshot and Conversation Timeline page"
    );
    assert!(
        timeout(Duration::from_millis(200), provider.calls.recv())
            .await
            .is_err()
    );
    daemon.stop().await;

    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let daemon = Daemon::start(&db, &provider).await;
    let mut stream = ReplyStream::new(daemon.send(&client, id, "What can I do next?").await);
    let next = provider.next().await;
    assert!(
        next.chat_messages().iter().all(|message| {
            message["role"] != "assistant" || !message["content"].to_string().contains("Failed:")
        }),
        "daemon-written failures must not be restored as assistant history"
    );
    chat_reply(next, &mut stream, "You can retry the crate count.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_failed_confirmed_chat_subagent_retry_only_settles_activity() {
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = Daemon::start(
        &directory.path().join("retry/.metheus/metheus.sqlite3"),
        &provider,
    )
    .await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    let prompt = "Count parcels at the north depot.";
    let mut stream = ReplyStream::new(daemon.send(&client, id, "Delegate the parcel count.").await);
    provider
        .next()
        .await
        .tools(&[(
            "parcel",
            "task",
            json!({"description": "Parcel count", "prompt": prompt}),
        )])
        .await;
    let (root, child) = provider.delegated_calls(prompt).await;
    chat_reply(root, &mut stream, "The count is running.").await;
    assert_eq!(
        events.until("committed").await["text"],
        "The count is running."
    );
    child.finish().await;
    let initial = offer(&mut events).await;
    answer(provider.next().await, "I couldn’t count the parcels.").await;
    assert_eq!(
        events.until("committed").await["text"],
        "I couldn’t count the parcels."
    );
    let history = daemon.read(&client, id).await;

    let token = pair(&daemon, &client, "Retry desktop").await;
    let mut alerts = ReplyStream::new(
        client
            .get(format!("{}/conversations/events", daemon.url))
            .bearer_auth(token)
            .send()
            .await
            .unwrap(),
    );
    assert_eq!(alerts.expect("caught_up").await, Value::Null);
    assert_eq!(
        confirm(&daemon, &client, id, &initial).await,
        StatusCode::ACCEPTED
    );
    provider.next().await.finish().await;
    let retry = offer(&mut events).await;
    assert_eq!(retry["retryOf"], initial["id"]);
    assert_eq!(retry["status"], "failed");
    assert_eq!(retry["problem"]["code"], "tool_subagent_failed");
    let notice = alerts.expect("device_notification").await;
    assert_eq!(notice["kind"], "actionable_failure");
    assert_eq!(notice["bot"], id);
    assert_eq!(
        transcript(&daemon.read(&client, id).await),
        transcript(&history)
    );

    let mut later = ReplyStream::new(daemon.send(&client, id, "Thanks.").await);
    chat_reply(provider.next().await, &mut later, "You’re welcome.").await;
    let snapshot = daemon.snapshot(&client, id).await;
    let retry_item = timeline_items(&snapshot)
        .iter()
        .find(|item| item["tool"] == retry)
        .expect("the failed retry is in the Conversation Snapshot");
    let later_message = timeline_items(&snapshot)
        .iter()
        .find(|item| item["message"]["text"] == "Thanks.")
        .unwrap();
    let before = timeline_position(later_message);
    let older = timeline_page_before(&daemon, &client, id, before).await;
    assert_eq!(timeline_items(&older), std::slice::from_ref(retry_item));
    daemon.stop().await;
}
