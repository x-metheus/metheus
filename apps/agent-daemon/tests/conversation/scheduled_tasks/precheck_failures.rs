use std::path::PathBuf;

use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::time::{Duration, sleep, timeout};

use super::{assert_rerun_brief, brief_data, chat_tool, plans, reply, run_brief, scheduled_result};
use crate::host_tools;
use crate::subagent_retry::{confirm, offer};
use crate::{
    BOOTSTRAP_KEY, DEADLINE, Daemon, MODEL, Provider, ReplyStream, SETTINGS_TOKEN, bot_id,
    chat_reply, http_client, transcript,
};

const REQUEST: &str = "Use a webhook to check release.json and report on releases.";
const READY: &str = "The release webhook is ready.";
const REPORT: &str = "The release check could not read the file.";

struct ReleaseCheck {
    bot: String,
    source: PathBuf,
    webhook: Value,
}

impl ReleaseCheck {
    async fn schedule(
        daemon: &Daemon,
        client: &Client,
        provider: &mut Provider,
        source: PathBuf,
        reporting_mode: &str,
    ) -> Self {
        let bot = bot_id(&daemon.create(client).await).to_owned();
        let (mut stream, call, saved) = chat_tool(
            daemon,
            client,
            &bot,
            provider,
            REQUEST,
            json!({
                "action": "create", "name": "Releases", "instructions": "Report new versions.",
                "trigger": {"kind": "webhook"}, "evidence": REQUEST,
                "reportingMode": reporting_mode, "permissionMode": "read_only",
                "precheck": {
                    "kind": "script", "inputs": [{"path": "release.json", "format": "json"}],
                    "expression": r#"{"op":"input","source":0,"pointer":"/version"}"#,
                    "expectedJson": r#""1.0""#,
                },
            }),
        )
        .await;
        chat_reply(call, &mut stream, READY).await;
        let task = saved["plan"]["id"]
            .as_str()
            .expect("created Scheduled Task");
        let webhook = client
            .get(format!(
                "{}/bots/{bot}/scheduled-tasks/{task}/webhook",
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
        Self {
            bot,
            source,
            webhook,
        }
    }

    async fn trigger(&self, daemon: &Daemon, client: &Client) {
        let path = self.webhook["path"].as_str().unwrap();
        let response = client
            .post(format!("{}{path}", daemon.url))
            .bearer_auth(self.webhook["token"].as_str().unwrap())
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
    }
}

async fn wait_until_settled(daemon: &Daemon, client: &Client, bot: &str) {
    timeout(DEADLINE, async {
        while plans(daemon, client, bot).await[0]["running"] == true {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("Scheduled Task Run settles");
}

async fn precheck_failure(events: &mut ReplyStream) -> Value {
    timeout(DEADLINE, async {
        loop {
            let event = host_tools::next_tool_event(events).await;
            if event["kind"] == "precheck" && event["status"] == "failed" {
                assert!(event["retry"].is_object());
                return event;
            }
        }
    })
    .await
    .expect("failed Precheck activity")
}

#[tokio::test]
async fn failed_precheck_reaches_the_model_and_commits_only_its_reply() {
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let (daemon, workspace) = host_tools::start(directory.path(), &provider).await;
    let check = ReleaseCheck::schedule(
        &daemon,
        &client,
        &mut provider,
        workspace.join("release.json"),
        "every_action",
    )
    .await;
    // A script input is limited to 64 KiB. The limit must reach the model as a typed parameter.
    std::fs::write(&check.source, vec![b'x'; 65 * 1024]).unwrap();
    let mut events = daemon.events(&client, &check.bot, 0).await;
    check.trigger(&daemon, &client).await;
    let call = tokio::select! {
        call = provider.next() => call,
        early = scheduled_result(&mut events) => panic!("reply committed before the model call: {early}"),
    };
    let finding = brief_data(&call);
    assert_eq!(finding["kind"], "failure");
    assert_eq!(finding["problem"]["code"], "precheck_input_too_large");
    assert_eq!(finding["problem"]["params"], json!({"limit_kib": 64}));
    assert!(run_brief(&call).contains("Conversation's language"));
    reply(call, REPORT).await;
    assert_eq!(scheduled_result(&mut events).await["text"], REPORT);
    assert_eq!(
        transcript(&daemon.read(&client, &check.bot).await),
        [
            ("user", REQUEST),
            ("assistant", READY),
            ("assistant", REPORT)
        ]
    );
    daemon.stop().await;
}

#[tokio::test]
async fn restart_delivers_the_original_precheck_failure_after_the_input_recovers() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut provider = Provider::start().await;
    let (daemon, workspace) = host_tools::start(directory.path(), &provider).await;
    let check = ReleaseCheck::schedule(
        &daemon,
        &client,
        &mut provider,
        workspace.join("release.json"),
        "every_action",
    )
    .await;
    daemon.stop().await;
    // Keep the provider connection pending so no model handles the Action before restart.
    let stalled = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut command = Daemon::command(&db, &provider);
    command
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}/v1", stalled.local_addr().unwrap()),
        )
        .env("METHEUS_AGENT_MODEL", MODEL)
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY);
    let daemon = Daemon::launch(command).await;
    let mut events = daemon.events(&client, &check.bot, 0).await;
    check.trigger(&daemon, &client).await;
    let failed = precheck_failure(&mut events).await;
    daemon.stop().await;
    drop(stalled);
    std::fs::write(&check.source, r#"{"version":"2.0"}"#).unwrap();

    let mut provider = Provider::start().await;
    let daemon = Daemon::start(&db, &provider).await;
    let mut events = daemon.events(&client, &check.bot, 0).await;
    let call = provider.next().await;
    assert_rerun_brief(&call);
    assert_eq!(
        brief_data(&call),
        json!({"kind": "failure", "problem": failed["problem"]})
    );
    reply(call, REPORT).await;
    assert_eq!(scheduled_result(&mut events).await["text"], REPORT);
    assert_eq!(
        transcript(&daemon.read(&client, &check.bot).await),
        [
            ("user", REQUEST),
            ("assistant", READY),
            ("assistant", REPORT)
        ]
    );
    daemon.stop().await;
}

#[tokio::test]
async fn new_findings_reports_identical_precheck_failures_and_keeps_the_last_successful_baseline() {
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let (daemon, workspace) = host_tools::start(directory.path(), &provider).await;
    let check = ReleaseCheck::schedule(
        &daemon,
        &client,
        &mut provider,
        workspace.join("release.json"),
        "new_findings",
    )
    .await;
    let mut events = daemon.events(&client, &check.bot, 0).await;
    let version = r#"{"version":"2.0"}"#;
    std::fs::write(&check.source, version).unwrap();
    check.trigger(&daemon, &client).await;
    reply(
        provider.next().await,
        r#"{"findings":[{"key":"release:2.0","text":"Version 2.0 is out."}]}"#,
    )
    .await;
    assert_eq!(
        scheduled_result(&mut events).await["text"],
        "Version 2.0 is out."
    );

    std::fs::remove_file(&check.source).unwrap();
    for _ in 0..2 {
        check.trigger(&daemon, &client).await;
        let call = provider.next().await;
        assert_eq!(
            brief_data(&call)["problem"]["code"],
            "precheck_input_unreadable"
        );
        assert!(
            !call.body["messages"][0]
                .to_string()
                .contains("Return a JSON object as your final answer")
        );
        reply(call, REPORT).await;
        assert_eq!(scheduled_result(&mut events).await["text"], REPORT);
    }
    std::fs::write(&check.source, version).unwrap();
    check.trigger(&daemon, &client).await;
    wait_until_settled(&daemon, &client, &check.bot).await;
    assert!(provider.calls.try_recv().is_err());
    assert_eq!(
        transcript(&daemon.read(&client, &check.bot).await),
        [
            ("user", REQUEST),
            ("assistant", READY),
            ("assistant", "Version 2.0 is out."),
            ("assistant", REPORT),
            ("assistant", REPORT)
        ]
    );
    daemon.stop().await;
}

#[tokio::test]
async fn precheck_retry_is_rejected_until_the_run_settles() {
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let (daemon, workspace) = host_tools::start(directory.path(), &provider).await;
    let check = ReleaseCheck::schedule(
        &daemon,
        &client,
        &mut provider,
        workspace.join("release.json"),
        "every_action",
    )
    .await;
    let mut events = daemon.events(&client, &check.bot, 0).await;
    check.trigger(&daemon, &client).await;
    let failed = precheck_failure(&mut events).await;
    let call = provider.next().await;
    assert_eq!(
        confirm(&daemon, &client, &check.bot, &failed).await,
        StatusCode::CONFLICT
    );
    reply(call, REPORT).await;
    assert_eq!(scheduled_result(&mut events).await["text"], REPORT);

    std::fs::write(&check.source, r#"{"version":"2.0"}"#).unwrap();
    assert_eq!(
        confirm(&daemon, &client, &check.bot, &failed).await,
        StatusCode::ACCEPTED
    );
    let call = provider.next().await;
    assert_eq!(brief_data(&call)["current"], "2.0");
    reply(call, "Version 2.0 is out.").await;
    assert_eq!(
        scheduled_result(&mut events).await["text"],
        "Version 2.0 is out."
    );
    daemon.stop().await;
}

#[tokio::test]
async fn no_model_settles_the_failed_precheck_report_as_a_failed_action() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut provider = Provider::start().await;
    let (daemon, workspace) = host_tools::start(directory.path(), &provider).await;
    let check = ReleaseCheck::schedule(
        &daemon,
        &client,
        &mut provider,
        workspace.join("release.json"),
        "new_findings",
    )
    .await;
    daemon.stop().await;

    let daemon = Daemon::launch(Daemon::command(&db, &provider)).await;
    let token = host_tools::pair(&daemon, &client, "Scheduled Action desktop").await;
    let mut alerts = ReplyStream::new(
        client
            .get(format!("{}/conversations/events", daemon.url))
            .bearer_auth(token)
            .send()
            .await
            .unwrap(),
    );
    assert_eq!(alerts.expect("caught_up").await, Value::Null);
    let mut events = daemon.events(&client, &check.bot, 0).await;
    check.trigger(&daemon, &client).await;
    let failed = precheck_failure(&mut events).await;
    let action = offer(&mut events).await;
    assert_eq!(action["kind"], "scheduled_task");
    assert_eq!(action["status"], "failed");
    assert_eq!(
        action["problem"]["code"],
        "scheduled_action_provider_setup_required"
    );
    let notice = alerts.expect("device_notification").await;
    assert_eq!(notice["kind"], "actionable_failure");
    assert_eq!(notice["bot"], check.bot);
    assert_eq!(
        plans(&daemon, &client, &check.bot).await[0]["running"],
        false
    );
    assert_eq!(
        transcript(&daemon.read(&client, &check.bot).await),
        [("user", REQUEST), ("assistant", READY)]
    );
    daemon.stop().await;

    // Restoring the provider allows the Action Retry to report the saved failure in plain text.
    let daemon = Daemon::start(&db, &provider).await;
    let mut events = daemon.events(&client, &check.bot, 0).await;
    assert_eq!(
        confirm(&daemon, &client, &check.bot, &action).await,
        StatusCode::ACCEPTED
    );
    let call = provider.next().await;
    assert!(run_brief(&call).contains(failed["problem"]["code"].as_str().unwrap()));
    reply(call, REPORT).await;
    assert_eq!(scheduled_result(&mut events).await["text"], REPORT);
    assert_eq!(
        transcript(&daemon.read(&client, &check.bot).await),
        [
            ("user", REQUEST),
            ("assistant", READY),
            ("assistant", REPORT)
        ]
    );
    daemon.stop().await;
}
