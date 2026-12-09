use std::path::PathBuf;

use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::time::{Duration, sleep, timeout};

use super::{
    assert_rerun_brief, brief_data, chat_tool, plans, reply, run_brief, scheduled_result,
    scheduled_tasks_list, wait_for_failures,
};
use crate::host_tools;
use crate::{
    DEADLINE, Daemon, Provider, ReplyStream, SETTINGS_TOKEN, bot_id, chat_reply, http_client,
    transcript,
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
    let snapshot = daemon.snapshot(&client, &check.bot).await;
    assert_eq!(snapshot["items"].as_array().unwrap().len(), 3);
    assert!(
        snapshot["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["kind"] == "message")
    );
    assert_eq!(
        scheduled_tasks_list(&daemon, &client, &check.bot).await["failures"],
        json!([])
    );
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
    check.trigger(&daemon, &client).await;
    let original = provider.next().await;
    let finding = brief_data(&original);
    assert_eq!(finding["kind"], "failure");
    daemon.stop().await;
    drop(original);
    std::fs::write(&check.source, r#"{"version":"2.0"}"#).unwrap();
    let daemon = Daemon::start(&db, &provider).await;
    let mut events = daemon.events(&client, &check.bot, 0).await;
    let call = provider.next().await;
    assert_rerun_brief(&call);
    assert_eq!(brief_data(&call), finding);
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
async fn the_next_webhook_rechecks_a_recovered_source() {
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
    let call = provider.next().await;
    assert_eq!(brief_data(&call)["kind"], "failure");
    reply(call, REPORT).await;
    assert_eq!(scheduled_result(&mut events).await["text"], REPORT);

    std::fs::write(&check.source, r#"{"version":"2.0"}"#).unwrap();
    check.trigger(&daemon, &client).await;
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
    check.trigger(&daemon, &client).await;
    let notice = alerts.expect("device_notification").await;
    assert_eq!(notice["kind"], "actionable_failure");
    assert_eq!(notice["destination"], "scheduled_tasks");
    assert_eq!(notice["bot"], check.bot);
    let failures = wait_for_failures(&daemon, &client, &check.bot, 1).await;
    assert_eq!(
        failures[0]["problem"]["code"],
        "scheduled_action_provider_setup_required"
    );
    assert_eq!(failures[0]["settingsShortcut"], "providers");
    assert_eq!(
        daemon.snapshot(&client, &check.bot).await["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        plans(&daemon, &client, &check.bot).await[0]["running"],
        false
    );
    assert_eq!(
        transcript(&daemon.read(&client, &check.bot).await),
        [("user", REQUEST), ("assistant", READY)]
    );
    daemon.stop().await;

    // The next successful Precheck can clear the retained failure without a model call.
    std::fs::write(&check.source, r#"{"version":"1.0"}"#).unwrap();
    let daemon = Daemon::start(&db, &provider).await;
    check.trigger(&daemon, &client).await;
    wait_until_settled(&daemon, &client, &check.bot).await;
    assert_eq!(
        scheduled_tasks_list(&daemon, &client, &check.bot).await["failures"],
        json!([])
    );
    assert!(provider.calls.try_recv().is_err());
    daemon.stop().await;
}
