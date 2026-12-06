use tempfile::TempDir;

use super::super::host_tools::{latest_result, pair};
use super::super::subagent_retry::{confirm, offer};
use super::webhooks::Webhook;
use super::{
    Client, DEADLINE, Daemon, Duration, Provider, ProviderCall, ReplyStream, StatusCode, Value,
    bot_id, chat_reply, chat_tool, http_client, json, reply, scheduled_result, timeout,
    tool_definition,
};

struct FindingsTask {
    daemon: Daemon,
    _directory: TempDir,
    client: Client,
    provider: Provider,
    bot: String,
    webhook: Webhook,
}

impl FindingsTask {
    async fn start() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let client = http_client();
        let mut provider = Provider::start().await;
        let daemon = Daemon::start(
            &directory.path().join("questions/.metheus/metheus.sqlite3"),
            &provider,
        )
        .await;
        let bot = bot_id(&daemon.create(&client).await).to_owned();
        let request = "Check the build when I send a webhook and report only new findings.";
        let (mut stream, call, saved) = chat_tool(
            &daemon,
            &client,
            &bot,
            &mut provider,
            request,
            json!({
                "action":"create", "name":"Build check", "instructions":"Check the build.",
                "trigger":{"kind":"webhook"}, "reportingMode":"new_findings",
                "permissionMode":"read_only", "evidence":request
            }),
        )
        .await;
        chat_reply(call, &mut stream, "The build webhook is ready.").await;
        let webhook = Webhook::from_plan(&daemon, &client, &bot, &saved["plan"]).await;
        Self {
            daemon,
            _directory: directory,
            client,
            provider,
            bot,
            webhook,
        }
    }

    async fn trigger(&self) {
        self.webhook
            .accept(&self.daemon, &self.client, &json!({}))
            .await;
    }

    async fn events(&self) -> ReplyStream {
        self.daemon.events(&self.client, &self.bot, 0).await
    }

    async fn alerts(&self, token: &str) -> ReplyStream {
        let response = self
            .client
            .get(format!("{}/conversations/events", self.daemon.url))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        let mut stream = ReplyStream::new(response);
        assert_eq!(stream.expect("caught_up").await, Value::Null);
        stream
    }

    async fn ask(&mut self, questions: Value) -> ProviderCall {
        let call = self.provider.next().await;
        assert!(tool_definition(&call, "ask_question").is_some());
        assert!(tool_definition(&call, "write").is_none());
        call.tools(&[("question", "ask_question", json!({"questions": questions}))])
            .await;
        let call = self.provider.next().await;
        let staged: Value = serde_json::from_str(latest_result(&call)).unwrap();
        assert!(
            staged["cardId"].is_string(),
            "Bot Question was staged: {staged}"
        );
        call
    }

    async fn ask_about_logs(&mut self) -> ProviderCall {
        self.ask(json!([{"id":"logs", "kind":"text", "prompt":"Where are the build logs?"}]))
            .await
    }
}

#[tokio::test]
async fn read_only_run_publishes_a_question_without_new_findings() {
    let mut task = FindingsTask::start().await;
    let online = pair(&task.daemon, &task.client, "Online desktop").await;
    let offline = pair(&task.daemon, &task.client, "Offline desktop").await;
    let mut alerts = task.alerts(&online).await;
    let mut items = task.events().await;
    let prompt = format!("Which build should I check? {}", "é".repeat(160));

    task.trigger().await;
    reply(
        task.ask(json!([
            {"id":"build", "kind":"text", "prompt": prompt},
            {"id":"logs", "kind":"text", "prompt":"Where are the build logs?"}
        ]))
        .await,
        r#"{"findings":[]}"#,
    )
    .await;

    let result = scheduled_result(&mut items).await;
    assert_eq!(
        result["text"].as_str().unwrap().trim(),
        "Scheduled task **Build check**"
    );
    assert_eq!(result["cards"][0]["questions"][0]["prompt"], prompt);
    let live_item = timeout(DEADLINE, async {
        loop {
            let item = items.until("item").await;
            if item["message"]["id"] == result["id"] {
                break item;
            }
        }
    })
    .await
    .expect("the per-Bot stream publishes the question as a Timeline item");
    assert_eq!(live_item["message"]["cards"], result["cards"]);
    let notification = alerts.expect("device_notification").await;
    assert_eq!(notification["kind"], "background_result");
    assert_eq!(notification["bot"], task.bot);
    assert_eq!(
        notification["summary"],
        format!("{}…", prompt.chars().take(159).collect::<String>())
    );

    let mut reconnect = task.alerts(&offline).await;
    let snapshot: Value = task
        .client
        .get(format!("{}/bots/{}", task.daemon.url, task.bot))
        .bearer_auth(&offline)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        snapshot["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["message"]["id"] == result["id"]),
        Some(&live_item)
    );
    assert!(
        timeout(Duration::from_millis(250), reconnect.next())
            .await
            .is_err(),
        "the offline desktop received a replayed event"
    );
    task.daemon.stop().await;
}

#[tokio::test]
async fn findings_only_run_publishes_a_question_with_empty_text() {
    let mut task = FindingsTask::start().await;
    let mut events = task.events().await;
    task.trigger().await;
    task.ask(json!([
        {"id":"logs", "kind":"text", "prompt":"Where are the build logs?"},
        {"id":"branch", "kind":"text", "prompt":"Which branch should I check?"}
    ]))
    .await
    .finish()
    .await;

    let result = scheduled_result(&mut events).await;
    assert_eq!(
        result["text"].as_str().unwrap().trim(),
        "Scheduled task **Build check**"
    );
    assert_eq!(
        result["cards"][0]["questions"][0]["prompt"],
        "Where are the build logs?"
    );

    let mut chat = ReplyStream::new(
        task.daemon
            .send(&task.client, &task.bot, "What did the scheduled task ask?")
            .await,
    );
    let root = task.provider.next().await;
    let messages = root.body["messages"].to_string();
    for expected in [
        "**Build check** asked for user input.",
        "Where are the build logs?",
        "Which branch should I check?",
    ] {
        assert!(
            messages.contains(expected),
            "missing {expected:?} in {messages}"
        );
    }
    chat_reply(root, &mut chat, "It asked for the logs and branch.").await;
    task.daemon.stop().await;
}

#[tokio::test]
async fn findings_only_action_retry_publishes_a_question_with_empty_text() {
    let mut task = FindingsTask::start().await;
    let mut events = task.events().await;
    task.trigger().await;
    task.provider.next().await.finish().await;
    let failed = offer(&mut events).await;
    assert_eq!(
        confirm(&task.daemon, &task.client, &task.bot, &failed).await,
        StatusCode::ACCEPTED
    );

    task.ask_about_logs().await.finish().await;
    let result = scheduled_result(&mut events).await;
    assert_eq!(
        result["text"].as_str().unwrap().trim(),
        "Retry of Subagent **Build check**"
    );
    assert_eq!(
        result["cards"][0]["questions"][0]["prompt"],
        "Where are the build logs?"
    );
    let snapshot = task.daemon.snapshot(&task.client, &task.bot).await;
    assert!(snapshot["items"].as_array().unwrap().iter().any(|item| {
        let tool = &item["tool"];
        tool["retryOf"] == failed["id"] && tool["status"] == "completed"
    }));
    task.daemon.stop().await;
}

#[tokio::test]
async fn cancelled_run_discards_its_staged_question() {
    let mut task = FindingsTask::start().await;
    task.trigger().await;
    let cancelled = task.ask_about_logs().await;
    let response = task
        .client
        .delete(format!(
            "{}/bots/{}/scheduled-tasks/{}",
            task.daemon.url, task.bot, task.webhook.task
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    timeout(DEADLINE, cancelled.frames.closed())
        .await
        .expect("the cancelled model call stops");
    let messages = task.daemon.read(&task.client, &task.bot).await;
    assert_eq!(
        messages["messages"].as_array().unwrap().len(),
        2,
        "{messages}"
    );
    task.daemon.stop().await;
}

#[tokio::test]
async fn non_empty_malformed_findings_fail_even_with_a_question() {
    let mut task = FindingsTask::start().await;
    let mut events = task.events().await;
    task.trigger().await;
    reply(task.ask_about_logs().await, "Malformed findings").await;
    let result = scheduled_result(&mut events).await;
    assert!(
        result["text"]
            .as_str()
            .unwrap()
            .contains("invalid findings report")
    );
    assert!(result["cards"].is_null());
    let failed = offer(&mut events).await;
    assert_eq!(failed["retry"]["outcomeUnknown"], false);
    task.daemon.stop().await;
}

#[cfg(debug_assertions)]
mod cards {
    use super::*;

    fn display_card(summary: &str) -> Value {
        json!({"summary": summary, "data": {}, "components": [
            {"id": "root", "component": "Text", "properties": {"text": "The build passed."}}
        ]})
    }

    fn interactive_card() -> Value {
        json!({"summary": "Build logs available", "data": {}, "components": [
            {"id": "root", "component": "Button", "properties": {
                "child": "label", "action": {"event": {"name": "inspectLogs"}}
            }},
            {"id": "label", "component": "Text", "properties": {"text": "Inspect logs"}}
        ]})
    }

    async fn show(
        task: &mut FindingsTask,
        call: ProviderCall,
        id: &str,
        card: Value,
    ) -> ProviderCall {
        assert!(tool_definition(&call, "show_card").is_some());
        call.tools(&[(id, "show_card", card)]).await;
        let call = task.provider.next().await;
        let result = latest_result(&call);
        assert!(result.contains("Bot Card staged"), "{result}");
        call
    }

    #[tokio::test]
    async fn read_only_run_prefers_a_question_prompt_to_display_card_summaries() {
        let mut task = FindingsTask::start().await;
        let online = pair(&task.daemon, &task.client, "Online desktop").await;
        let mut alerts = task.alerts(&online).await;
        let mut events = task.events().await;
        task.trigger().await;
        let call = task.provider.next().await;
        assert!(tool_definition(&call, "card_components").is_some());
        call.tools(&[(
            "reference",
            "card_components",
            json!({"components": ["Text"]}),
        )])
        .await;
        let call = task.provider.next().await;
        let reference: Value = serde_json::from_str(latest_result(&call)).unwrap();
        assert!(reference["components"]["Text"].is_object(), "{reference}");
        let call = show(&mut task, call, "first", display_card("Build health")).await;
        call.tools(&[(
            "logs",
            "ask_question",
            json!({"questions": [{"id":"logs", "kind":"text", "prompt":"Where are the build logs?"}]}),
        )])
        .await;
        let call = task.provider.next().await;
        let call = show(&mut task, call, "second", display_card("Build duration")).await;
        reply(call, r#"{"findings":[]}"#).await;

        let result = scheduled_result(&mut events).await;
        assert_eq!(result["cards"][0]["summary"], "Build health");
        assert_eq!(result["cards"][1]["kind"], "question");
        assert_eq!(result["cards"][2]["summary"], "Build duration");
        let notification = alerts.expect("device_notification").await;
        assert_eq!(notification["kind"], "background_result");
        assert_eq!(notification["bot"], task.bot);
        assert_eq!(notification["summary"], "Where are the build logs?");

        let mut chat = ReplyStream::new(
            task.daemon
                .send(&task.client, &task.bot, "What did the task report?")
                .await,
        );
        let root = task.provider.next().await;
        let messages = root.body["messages"].to_string();
        assert!(
            messages.contains(
                "**Build check** asked for user input.\\n\\nBuild health\\nWhere are the build logs?\\nBuild duration"
            ),
            "{messages}"
        );
        chat_reply(
            root,
            &mut chat,
            "It reported build health and duration and asked for logs.",
        )
        .await;
        task.daemon.stop().await;
    }

    #[tokio::test]
    async fn findings_only_run_publishes_display_cards_with_empty_text() {
        let mut task = FindingsTask::start().await;
        let online = pair(&task.daemon, &task.client, "Online desktop").await;
        let mut alerts = task.alerts(&online).await;
        let mut events = task.events().await;
        task.trigger().await;
        let call = task.provider.next().await;
        assert!(tool_definition(&call, "write").is_none());
        let call = show(&mut task, call, "health", display_card("Build health")).await;
        show(&mut task, call, "duration", display_card("Build duration"))
            .await
            .finish()
            .await;

        let result = scheduled_result(&mut events).await;
        assert_eq!(
            result["text"].as_str().unwrap().trim(),
            "Scheduled task **Build check**"
        );
        assert_eq!(result["cards"][0]["summary"], "Build health");
        assert_eq!(result["cards"][1]["summary"], "Build duration");
        let notification = alerts.expect("device_notification").await;
        assert_eq!(notification["summary"], "Build health");

        let mut chat = ReplyStream::new(
            task.daemon
                .send(&task.client, &task.bot, "What did the task report?")
                .await,
        );
        let root = task.provider.next().await;
        let messages = root.body["messages"].to_string();
        assert!(
            messages.contains(
                "**Build check** published Bot Cards.\\n\\nBuild health\\nBuild duration"
            ),
            "{messages}"
        );
        chat_reply(root, &mut chat, "It reported build health and duration.").await;
        task.daemon.stop().await;
    }

    #[tokio::test]
    async fn findings_only_run_publishes_an_interactive_card_with_empty_text() {
        let mut task = FindingsTask::start().await;
        let online = pair(&task.daemon, &task.client, "Online desktop").await;
        let mut alerts = task.alerts(&online).await;
        let mut events = task.events().await;
        task.trigger().await;
        let call = task.provider.next().await;
        let call = show(&mut task, call, "health", display_card("Build health")).await;
        show(&mut task, call, "inspect", interactive_card())
            .await
            .finish()
            .await;

        let result = scheduled_result(&mut events).await;
        assert_eq!(result["cards"][0]["summary"], "Build health");
        assert_eq!(result["cards"][1]["summary"], "Build logs available");
        let notification = alerts.expect("device_notification").await;
        assert_eq!(notification["summary"], "Build logs available");
        let snapshot = task.daemon.snapshot(&task.client, &task.bot).await;
        let item = snapshot["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["message"]["id"] == result["id"])
            .expect("the Bot Card is in the Conversation Timeline");
        assert_eq!(
            item["cardStates"],
            json!([
                {"cardId": result["cards"][1]["id"], "outcome": "pending"}
            ])
        );

        let mut chat = ReplyStream::new(
            task.daemon
                .send(&task.client, &task.bot, "What did the task report?")
                .await,
        );
        let root = task.provider.next().await;
        let messages = root.body["messages"].to_string();
        assert!(
            messages.contains(
                "**Build check** asked for user input.\\n\\nBuild health\\nBuild logs available"
            ),
            "{messages}"
        );
        chat_reply(root, &mut chat, "It offered to inspect the logs.").await;
        task.daemon.stop().await;
    }

    #[tokio::test]
    async fn findings_only_action_retry_publishes_a_display_card_with_empty_text() {
        let mut task = FindingsTask::start().await;
        let mut events = task.events().await;
        task.trigger().await;
        task.provider.next().await.finish().await;
        let failed = offer(&mut events).await;
        assert_eq!(
            confirm(&task.daemon, &task.client, &task.bot, &failed).await,
            StatusCode::ACCEPTED
        );

        let call = task.provider.next().await;
        show(&mut task, call, "health", display_card("Build health"))
            .await
            .finish()
            .await;
        let result = scheduled_result(&mut events).await;
        assert_eq!(
            result["text"].as_str().unwrap().trim(),
            "Retry of Subagent **Build check**"
        );
        assert_eq!(result["cards"][0]["summary"], "Build health");
        let snapshot = task.daemon.snapshot(&task.client, &task.bot).await;
        assert!(snapshot["items"].as_array().unwrap().iter().any(|item| {
            let tool = &item["tool"];
            tool["retryOf"] == failed["id"] && tool["status"] == "completed"
        }));
        task.daemon.stop().await;
    }

    #[tokio::test]
    async fn cancelled_run_discards_its_staged_bot_card() {
        let mut task = FindingsTask::start().await;
        task.trigger().await;
        let call = task.provider.next().await;
        let cancelled = show(&mut task, call, "health", display_card("Build health")).await;
        let response = task
            .client
            .delete(format!(
                "{}/bots/{}/scheduled-tasks/{}",
                task.daemon.url, task.bot, task.webhook.task
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        timeout(DEADLINE, cancelled.frames.closed())
            .await
            .expect("the cancelled model call stops");
        let messages = task.daemon.read(&task.client, &task.bot).await;
        assert_eq!(
            messages["messages"].as_array().unwrap().len(),
            2,
            "{messages}"
        );
        task.daemon.stop().await;
    }

    #[tokio::test]
    async fn non_empty_malformed_findings_fail_even_with_a_bot_card() {
        let mut task = FindingsTask::start().await;
        let mut events = task.events().await;
        task.trigger().await;
        let call = task.provider.next().await;
        reply(
            show(&mut task, call, "health", display_card("Build health")).await,
            "Malformed findings",
        )
        .await;
        let result = scheduled_result(&mut events).await;
        assert!(
            result["text"]
                .as_str()
                .unwrap()
                .contains("invalid findings report")
        );
        assert!(result["cards"].is_null());
        let failed = offer(&mut events).await;
        assert_eq!(failed["retry"]["outcomeUnknown"], false);
        task.daemon.stop().await;
    }
}
