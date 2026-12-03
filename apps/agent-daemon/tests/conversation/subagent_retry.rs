use std::fs;
use std::time::Duration;

use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::time::timeout;

use super::host_tools::{next_tool_event, start};
use super::{
    DEADLINE, Daemon, Provider, ProviderCall, ReplyStream, bot_id, chat_reply, http_client,
    transcript,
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
    receipt.finish().await;
    answer(provider.next().await, "The receipt check failed.").await;
    crates.expect("Crates Subagent started").finish().await;
    answer(provider.next().await, "The crate count failed.").await;

    // Reconnect to the event stream after both reports. A title and a stable ID identify
    // each eligible operation even though both failed for the same reason.
    let mut events = daemon.events(&client, id, 0).await;
    let receipt = offer(&mut events).await;
    let crates = offer(&mut events).await;
    assert_eq!(receipt["name"], "Receipt");
    assert_eq!(crates["name"], "Crates");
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

    let consumed = next_tool_event(&mut events).await;
    assert_eq!(consumed["id"], receipt["id"]);
    assert!(consumed.get("retry").is_none());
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
    assert!(
        transcript(&daemon.read(&client, id).await)
            .iter()
            .any(|(_, text)| text.contains(RESULT))
    );
    assert!(
        timeout(Duration::from_millis(200), provider.calls.recv())
            .await
            .is_err()
    );
    daemon.stop().await;
}
