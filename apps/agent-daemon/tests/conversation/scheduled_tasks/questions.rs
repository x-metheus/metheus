use tempfile::TempDir;

use super::super::host_tools::{latest_result, pair};
use super::super::tool_discovery_search::load_native;
use super::webhooks::Webhook;
use super::{
    Client, DEADLINE, Daemon, Duration, Provider, ProviderCall, ReplyStream, StatusCode, Value,
    bot_id, chat_reply, chat_tool, http_client, json, reply, scheduled_result, timeout,
    tool_definition, wait_for_failures,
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
        Self::with_reporting("new_findings", "report only new findings").await
    }

    async fn with_reporting(mode: &str, instruction: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let client = http_client();
        let mut provider = Provider::start().await;
        let daemon = Daemon::start(
            &directory.path().join("questions/.metheus/metheus.sqlite3"),
            &provider,
        )
        .await;
        let bot = bot_id(&daemon.create(&client).await).to_owned();
        let request = format!("Check the build when I send a webhook and {instruction}.");
        let (mut stream, call, saved) = chat_tool(
            &daemon,
            &client,
            &bot,
            &mut provider,
            &request,
            json!({
                "action":"create", "name":"Build check", "instructions":"Check the build.",
                "trigger":{"kind":"webhook"}, "reportingMode":mode,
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

    async fn wait_for_success(&self) {
        timeout(DEADLINE, async {
            while super::plans(&self.daemon, &self.client, &self.bot).await[0]["running"] == true {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the Run settles");
        let list = super::scheduled_tasks_list(&self.daemon, &self.client, &self.bot).await;
        assert_eq!(list["failures"], json!([]));
    }

    async fn events(&self) -> ReplyStream {
        self.daemon.events(&self.client, &self.bot, 0).await
    }

    async fn alerts(&self, token: &str) -> ReplyStream {
        self.daemon.notifications(&self.client, token).await
    }

    async fn paired_snapshot(&self, token: &str) -> Value {
        self.client
            .get(format!("{}/bots/{}", self.daemon.url, self.bot))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn ask(&mut self, questions: Value) -> ProviderCall {
        let call = self.provider.next().await;
        let call = load_native(&mut self.provider, call, "ask_question").await;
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
    assert_eq!(result["text"], "");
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
    let snapshot = task.paired_snapshot(&offline).await;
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
    assert_eq!(result["text"], "");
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
    reply(task.provider.next().await, "Malformed findings").await;
    task.ask_about_logs().await.finish().await;
    let result = scheduled_result(&mut events).await;
    assert_eq!(result["text"], "");
    assert_eq!(
        result["cards"][0]["questions"][0]["prompt"],
        "Where are the build logs?"
    );
    let snapshot = task.daemon.snapshot(&task.client, &task.bot).await;
    assert_eq!(snapshot["items"].as_array().unwrap().len(), 3);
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
    timeout(DEADLINE, cancelled.response.closed())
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
    task.trigger().await;
    // A native question cannot stand in for the missing finding content.
    for invalid in ["Malformed findings", r#"{"findings":[{"key":"build:42"}]}"#] {
        reply(task.ask_about_logs().await, invalid).await;
    }
    let [failed]: [Value; 1] = wait_for_failures(&task.daemon, &task.client, &task.bot, 1)
        .await
        .try_into()
        .unwrap();
    assert_eq!(
        failed["problem"]["code"],
        "scheduled_action_invalid_findings"
    );
    let messages = task.daemon.read(&task.client, &task.bot).await;
    assert_eq!(
        messages["messages"].as_array().unwrap().len(),
        2,
        "{messages}"
    );
    task.daemon.stop().await;
}

mod cards {
    use super::*;

    fn display_card(summary: &str) -> Value {
        json!({"summary": summary, "data": {}, "components": [
            {"id": "root", "component": "Text", "properties": {"text": "The build passed."}}
        ]})
    }

    fn logs_card(blocking: bool) -> Value {
        let summary = if blocking {
            "Which logs should I use?"
        } else {
            "Build logs available"
        };
        json!({"summary": summary, "data": {},
            "responses":[{"componentId":"root","groupId":"logs","blocking":blocking,"lifetime":"single_use"}], "components": [
            {"id": "root", "component": "Button", "properties": {
                "child": "label", "action": {"event": {"name": "inspectLogs"}}
            }},
            {"id": "label", "component": "Text", "properties": {"text": "Use build 42 logs"}}
        ]})
    }

    async fn show(
        task: &mut FindingsTask,
        call: ProviderCall,
        id: &str,
        card: Value,
    ) -> ProviderCall {
        let call = if tool_definition(&call, "show_card").is_none() {
            load_native(&mut task.provider, call, "show_card").await
        } else {
            call
        };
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
        let call = load_native(&mut task.provider, call, "card_components").await;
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
        let call = load_native(&mut task.provider, call, "ask_question").await;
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
    async fn unchanged_displays_and_optional_requests_stay_quiet_until_input_is_needed() {
        let mut task = FindingsTask::start().await;
        let online = pair(&task.daemon, &task.client, "Online desktop").await;
        let mut alerts = task.alerts(&online).await;
        let mut events = task.events().await;
        let before = task.daemon.snapshot(&task.client, &task.bot).await;

        task.trigger().await;
        let call = task.provider.next().await;
        assert!(
            call.body["messages"][0]["content"]
                .to_string()
                .contains("<replies>")
        );
        let mut call = call;
        for name in ["ask_question", "show_card", "card_components"] {
            call = load_native(&mut task.provider, call, name).await;
            assert!(tool_definition(&call, name).is_some());
        }
        for name in [
            "write",
            "set_bot_duties",
            "remember_user_memory",
            "set_status",
        ] {
            assert!(tool_definition(&call, name).is_none());
        }
        show(&mut task, call, "health", display_card("No change"))
            .await
            .finish()
            .await;
        task.wait_for_success().await;

        task.trigger().await;
        let call = task.provider.next().await;
        let call = show(&mut task, call, "inspect", logs_card(false)).await;
        let call = load_native(&mut task.provider, call, "ask_question").await;
        call.tools(&[("optional", "ask_question", json!({
            "blocking":false, "questions":[{"id":"extra", "kind":"text", "prompt":"Any feedback?"}]
        }))]).await;
        let call = task.provider.next().await;
        assert!(latest_result(&call).contains("cardId"));
        reply(call, r#"{"findings":[]}"#).await;
        task.wait_for_success().await;
        let after = task.daemon.snapshot(&task.client, &task.bot).await;
        assert_eq!(after["items"], before["items"]);

        // Bound both live streams with the next real request.
        task.trigger().await;
        task.ask_about_logs().await.finish().await;
        let result = scheduled_result(&mut events).await;
        assert_eq!(result["cards"][0]["questions"][0]["id"], "logs");
        let notice = alerts.expect("device_notification").await;
        assert_eq!(notice["summary"], "Where are the build logs?");
        task.daemon.stop().await;
    }

    #[tokio::test]
    async fn every_action_run_publishes_display_cards_with_empty_text() {
        let mut task = FindingsTask::with_reporting("every_action", "report every result").await;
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
        assert_eq!(result["text"], "");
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
    async fn findings_only_run_publishes_a_blocking_card_with_empty_text() {
        let mut task = FindingsTask::start().await;
        let online = pair(&task.daemon, &task.client, "Online desktop").await;
        let mut alerts = task.alerts(&online).await;
        let mut events = task.events().await;
        task.trigger().await;
        let call = task.provider.next().await;
        let call = show(&mut task, call, "health", display_card("Build health")).await;
        show(&mut task, call, "inspect", logs_card(true))
            .await
            .finish()
            .await;

        let result = scheduled_result(&mut events).await;
        assert_eq!(result["cards"][0]["summary"], "Build health");
        assert_eq!(result["cards"][1]["summary"], "Which logs should I use?");
        let notification = alerts.expect("device_notification").await;
        assert_eq!(notification["summary"], "Which logs should I use?");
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
                {"cardId": result["cards"][1]["id"], "groupId": "logs", "outcome": "pending"}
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
                "**Build check** asked for user input.\\n\\nBuild health\\nWhich logs should I use?"
            ),
            "{messages}"
        );
        chat_reply(root, &mut chat, "It asked which logs to use.").await;
        task.daemon.stop().await;
    }

    #[tokio::test]
    async fn card_only_findings_deduplicate_across_retry_presentation_and_reconnect() {
        let mut task = FindingsTask::start().await;
        let online = pair(&task.daemon, &task.client, "Online desktop").await;
        let offline = pair(&task.daemon, &task.client, "Offline desktop").await;
        let mut alerts = task.alerts(&online).await;
        let mut events = task.events().await;
        let finding = r#"{"findings":[{"key":"build:42"}]}"#;

        task.trigger().await;
        let call = task.provider.next().await;
        let call = show(&mut task, call, "draft", display_card("Discard me")).await;
        reply(call, r#"{"findings":[{"key":"build:42"},{"key":" "}]}"#).await;
        let call = task.provider.next().await;
        let call = show(&mut task, call, "health", display_card("Build 42 passed")).await;
        reply(call, finding).await;
        task.wait_for_success().await;
        let result = scheduled_result(&mut events).await;
        assert_eq!(result["text"], "");
        assert_eq!(result["cards"].as_array().unwrap().len(), 1);
        assert_eq!(result["cards"][0]["summary"], "Build 42 passed");
        assert_eq!(
            alerts.expect("device_notification").await["summary"],
            "Build 42 passed"
        );

        task.trigger().await;
        let call = task.provider.next().await;
        let call = show(&mut task, call, "logs", logs_card(false)).await;
        reply(call, finding).await;
        task.wait_for_success().await;

        let mut reconnect = task.alerts(&offline).await;
        let snapshot = task.paired_snapshot(&offline).await;
        let items = snapshot["items"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[2]["message"]["cards"], result["cards"]);

        // Text and card findings share source keys. Only the new text belongs in Markdown.
        task.trigger().await;
        let call = task.provider.next().await;
        let call = show(&mut task, call, "next", display_card("Build 43 passed")).await;
        reply(
            call,
            r#"{"findings":[
            {"key":"build:42","text":"Repeated"},
            {"key":"build:43"},
            {"key":"build:44","text":"Build 44 failed"}
        ]}"#,
        )
        .await;
        assert_eq!(
            scheduled_result(&mut events).await["text"],
            "Build 44 failed"
        );
        for stream in [&mut alerts, &mut reconnect] {
            let notice = stream.expect("device_notification").await;
            assert_eq!(notice["kind"], "background_result");
            assert_eq!(notice["summary"], "Build 43 passed");
        }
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
        timeout(DEADLINE, cancelled.response.closed())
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
        task.trigger().await;
        for _ in 0..2 {
            let call = task.provider.next().await;
            reply(
                show(&mut task, call, "health", display_card("Build health")).await,
                "Malformed findings",
            )
            .await;
        }
        let [failed]: [Value; 1] = wait_for_failures(&task.daemon, &task.client, &task.bot, 1)
            .await
            .try_into()
            .unwrap();
        assert_eq!(
            failed["problem"]["code"],
            "scheduled_action_invalid_findings"
        );
        let messages = task.daemon.read(&task.client, &task.bot).await;
        assert_eq!(
            messages["messages"].as_array().unwrap().len(),
            2,
            "{messages}"
        );
        task.daemon.stop().await;
    }
}
