use std::fs;

use reqwest::Client;
use serde_json::{Value, json};

use super::host_tools::start;
use super::{
    Daemon, Provider, ProviderCall, ReplyStream, SETTINGS_TOKEN, bot_id, chat_reply,
    http_client, timeline_items, timeline_position,
};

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
async fn interactive_subagent_failures_are_delivered_once_and_retired_from_history() {
    const BRIEF: &str = "Check the north depot and write the receipt.";
    const OTHER: &str = "Count the crates.";
    const CORRECTION: &str = "Use the south depot for the receipt instead.";
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let (daemon, workspace) = start(directory.path(), &provider).await;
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
                json!({"description": "Receipt", "prompt": BRIEF, "tools": ["write"]}),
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

    assert_eq!(reports.until("committed").await["text"], "The crate count failed.");
    let snapshot = daemon.snapshot(&client, id).await;
    let items = timeline_items(&snapshot);
    assert!(items.iter().all(|item| {
        matches!(item["kind"].as_str(), Some("message" | "approval" | "credential_request"))
    }));
    let original = items.iter()
        .find(|item| item["message"]["text"] == "Delegate both depot checks.")
        .expect("the original delegation request is in the timeline");
    assert_eq!(original["work"]["status"], "completed");
    let latest = items.last().expect("the Bot's explanation is in the timeline");
    assert_eq!(latest["message"]["text"], "The crate count failed.");
    let page = timeline_page_before(&daemon, &client, id, timeline_position(latest) + 1).await;
    assert_eq!(timeline_items(&page), std::slice::from_ref(latest));

    let mut replay = daemon.events(&client, id, 0).await;
    loop {
        let (event, data) = replay.next().await.expect("Conversation replay");
        if event == "item" {
            assert!(matches!(data["kind"].as_str(), Some("message" | "approval" | "credential_request")));
        }
        if event == "committed" && data["text"] == "The crate count failed." {
            break;
        }
    }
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
