use std::time::{Duration, Instant};
use std::{fs, future::Future};

use metheus_daemon_instance::{
    DaemonHome, LockedDaemonHome, PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER,
};
use reqwest::{Client, Response};
use rig_core::message::{ToolFunction, ToolName};
use rig_harness::prelude::{App, Entity, Running, ToolRequest, With};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::time::{sleep, timeout};

use super::*;
use crate::agent::AgentCommand;
use crate::conversation_writer::{self, ConversationCommand, ConversationStartup};
use crate::store::{ToolDestination, ToolInput, ToolProgress, ToolStatus};
use crate::{random_secret, token_digest};
use rig_harness::prelude::Wake;

const DEADLINE: Duration = Duration::from_secs(5);

struct Fixture {
    url: String,
    operator: String,
    client: Client,
    store: Store,
    desktops: Desktops,
    recall: Recall,
    diagnostics: metheus_logging::Diagnostics,
    outgoing: ConversationWriter,
    commands: Option<mpsc::UnboundedReceiver<ConversationCommand>>,
    bot: Uuid,
    _home: LockedDaemonHome,
    directory: tempfile::TempDir,
}

impl Fixture {
    async fn start() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let mut home = DaemonHome::at(directory.path()).unwrap().lock().unwrap();
        let instance = home.initialize(random_secret::<32>).unwrap();
        let store = Store::open(&home.database()).unwrap();
        let (outgoing, commands) = conversation_writer::channel();
        let desktops = Desktops::new(store.clone());
        let recall = Recall::start(&tokio::runtime::Handle::current(), None, store.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let diagnostics = metheus_logging::Diagnostics::new(Some(directory.path()));
        let app = router(
            store.clone(),
            outgoing.clone(),
            token_digest(&instance.token),
            instance.id,
            recall.clone(),
            desktops.clone(),
            DiagnosticsSource {
                started_at: Instant::now() - Duration::from_secs(90),
                diagnostics: diagnostics.clone(),
            },
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let url = format!("http://{address}");
        let client = Client::builder()
            .no_proxy()
            .timeout(DEADLINE)
            .build()
            .unwrap();
        let bot = client
            .post(format!("{url}/bots"))
            .bearer_auth(instance.token.as_str())
            .json(&json!({"name":"Fixture"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        Self {
            url,
            operator: instance.token.to_string(),
            client,
            store,
            desktops,
            recall,
            diagnostics,
            outgoing,
            commands: Some(commands),
            bot: bot["id"].as_str().unwrap().parse().unwrap(),
            _home: home,
            directory,
        }
    }

    async fn pair(&self, name: &str) -> Value {
        let code = self
            .client
            .post(format!("{}/api/pairing/codes", self.url))
            .bearer_auth(&self.operator)
            .json(&json!({"name":name}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        self.client
            .post(format!("{}/api/pairing/exchange", self.url))
            .json(&json!({"code":code["code"]}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn offer(
        &self,
        name: &str,
        destination: ToolDestination,
        arguments: Value,
        device: Option<&str>,
    ) -> Uuid {
        let input = ToolInput {
            function: ToolFunction::new(ToolName::new(name).unwrap(), arguments),
            destination,
            source: None,
            recall_through: None,
            may_change_external_state: true,
            execution: None,
        };
        let mut event = ToolProgress {
            id: Uuid::new_v4(),
            name: name.to_owned(),
            status: ToolStatus::Running,
            device: device.map(str::to_owned),
            reason: None,
            problem: None,
            kind: None,
            retry: None,
            retry_of: None,
            subagent: false,
            credential_recovery: false,
        };
        let offer = input.offer(true);
        self.store
            .record_tool(self.bot, event.clone(), Some(input))
            .await
            .unwrap();
        let id = event.id;
        event.status = ToolStatus::Failed;
        event.retry = Some(offer);
        self.store.record_tool(self.bot, event, None).await.unwrap();
        id
    }

    fn retry(&self, call: Uuid, token: &str) -> reqwest::RequestBuilder {
        self.client
            .post(format!("{}/bots/{}/tools/{call}/retry", self.url, self.bot))
            .bearer_auth(token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
    }

    fn run(&mut self, turns: mpsc::UnboundedSender<AgentCommand>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(conversation_writer::run(
            self.store.clone(),
            turns,
            Wake::default(),
            self.commands.take().unwrap(),
            self.recall.clone(),
            self.desktops.clone(),
            ConversationStartup::default(),
        ))
    }
}

#[tokio::test]
async fn diagnostics_requires_a_paired_device_and_protocol_header() {
    let fixture = Fixture::start().await;
    let url = format!("{}/diagnostics", fixture.url);
    let request = || fixture.client.get(&url);
    for unpaired in [request(), request().bearer_auth(&fixture.operator)] {
        let response = unpaired
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["code"], "device_pairing_required");
    }

    let device = fixture.pair("Diagnostics desktop").await;
    let response = request()
        .bearer_auth(device["token"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["code"], "protocol_version_mismatch");
}

#[tokio::test]
async fn diagnostics_returns_only_the_documented_fields() {
    use tracing_subscriber::layer::SubscriberExt;

    let fixture = Fixture::start().await;
    fs::write(
        fixture.directory.path().join("last-panic.json"),
        r#"{"timestamp":"2026-01-01T00:00:00Z","version":"1.2.3","location":"/home/private/main.rs:42","message":"private panic"}"#,
    )
    .unwrap();
    let subscriber = tracing_subscriber::registry().with(fixture.diagnostics.error_layer());
    tracing::subscriber::with_default(subscriber, || {
        for index in 0..52 {
            let error_code = format!("fixture_{index}");
            tracing::error!(
                error_code = error_code.as_str(),
                file = "/private/path",
                "private message"
            );
        }
        tracing::warn!(error_code = "excluded_warning", "private warning");
        tracing::error!(target: "dependency::api", error_code = "private code", "private dependency message");
    });
    let device = fixture.pair("Diagnostics desktop").await;
    let response = fixture
        .client
        .get(format!("{}/diagnostics", fixture.url))
        .bearer_auth(device["token"].as_str().unwrap())
        .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let mut body: Value = response.json().await.unwrap();
    let fields = body.as_object_mut().unwrap();
    assert!(fields.remove("uptimeSeconds").unwrap().as_u64().unwrap() >= 90);
    let os_version = fields.remove("osVersion").unwrap();
    assert!(
        os_version
            .as_str()
            .is_some_and(|version| !version.is_empty())
    );
    let errors = fields.remove("recentErrors").unwrap();
    let errors = errors.as_array().unwrap();
    assert_eq!(errors.len(), 50);
    for (index, mut error) in errors.iter().cloned().enumerate() {
        let timestamp = error.as_object_mut().unwrap().remove("timestamp").unwrap();
        assert!(timestamp.as_str().is_some_and(|value| value.ends_with('Z')));
        let expected = if index == 49 {
            json!({"errorCode": "invalid", "target": "invalid"})
        } else {
            json!({"errorCode": format!("fixture_{}", index + 3), "target": module_path!()})
        };
        assert_eq!(error, expected);
    }
    let expected_build_version =
        option_env!("METHEUS_DAEMON_BUILD_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"));
    assert_eq!(
        body,
        json!({
            "buildVersion": expected_build_version,
            "protocolVersion": 7,
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "lastPanic": {"timestamp": "2026-01-01T00:00:00Z", "version": "1.2.3", "location": "redacted"},
        })
    );
}

#[tokio::test]
async fn a_closed_writer_returns_the_same_problem_across_endpoints() {
    let mut fixture = Fixture::start().await;
    let settings = fixture
        .client
        .put(format!("{}/settings", fixture.url))
        .bearer_auth(&fixture.operator)
        .json(&json!({"provider":"openai", "model":"gpt-4.1-mini"}));
    let delete = fixture
        .client
        .delete(format!("{}/bots/{}", fixture.url, fixture.bot))
        .bearer_auth(&fixture.operator);
    let mut writer = fixture.commands.take().expect("take the writer receiver");
    let queued = tokio::spawn(settings.send());
    let command = timeout(DEADLINE, writer.recv())
        .await
        .expect("writer received the settings command in time")
        .expect("settings command was queued");
    drop(command);
    drop(writer);
    for response in [
        queued
            .await
            .expect("settings request task")
            .expect("settings response"),
        delete.send().await.expect("delete response"),
    ] {
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body: Value = response.json().await.expect("coded JSON problem");
        assert_eq!(body["code"], "storage_writer_unavailable");
    }
}

#[tokio::test]
async fn a_closed_agent_runtime_returns_a_distinct_problem() {
    let mut fixture = Fixture::start().await;
    let (turns, agent) = mpsc::unbounded_channel();
    drop(agent);
    let server = fixture.run(turns);
    let response = fixture
        .client
        .delete(format!("{}/bots/{}", fixture.url, fixture.bot))
        .bearer_auth(&fixture.operator)
        .send()
        .await
        .expect("delete a Bot while the Agent runtime is unavailable");
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = response.json().await.expect("coded JSON problem");
    assert_eq!(body["code"], "turn_runtime_unavailable");
    server.abort();
}

#[tokio::test]
async fn revoked_device_cannot_consume_a_queued_workspace_retry() {
    let mut fixture = Fixture::start().await;
    let call = fixture
        .offer(
            "write",
            ToolDestination::Daemon,
            json!({"path":"fixture.txt", "content":"fixture"}),
            None,
        )
        .await;
    let device = fixture.pair("Queued caller").await;
    let caller = fixture.retry(call, device["token"].as_str().unwrap());
    let request = tokio::spawn(caller.send());
    let queued = timeout(DEADLINE, fixture.commands.as_mut().unwrap().recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(queued, ConversationCommand::RetryTool { .. }));

    let revoked = fixture
        .client
        .post(format!(
            "{}/api/devices/paired/{}/revoke",
            fixture.url,
            device["device"]["id"].as_str().unwrap()
        ))
        .bearer_auth(&fixture.operator)
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        request.await.unwrap().unwrap().status(),
        StatusCode::UNAUTHORIZED
    );

    let active = fixture.pair("Active caller").await;
    let retry = fixture.retry(call, active["token"].as_str().unwrap());
    assert!(fixture.outgoing.send(queued));
    let (turns, mut dispatched) = mpsc::unbounded_channel();
    let server = fixture.run(turns);
    assert_eq!(
        retry.send().await.unwrap().status(),
        StatusCode::ACCEPTED,
        "the revoked request must leave the offer available"
    );
    assert!(matches!(
        dispatched.try_recv().unwrap(),
        AgentCommand::RetryTool(_)
    ));
    assert!(dispatched.try_recv().is_err());
    server.abort();
}

struct Events {
    response: Response,
    buffered: String,
}

impl Events {
    fn new(response: Response) -> Self {
        Self {
            response: response.error_for_status().unwrap(),
            buffered: String::new(),
        }
    }

    async fn next(&mut self, wanted: &str) -> Value {
        loop {
            if let Some((record, rest)) = self.buffered.split_once("\n\n") {
                let mut name = None;
                let mut data = None;
                for line in record.lines() {
                    name = name.or_else(|| line.strip_prefix("event: "));
                    data = data.or_else(|| line.strip_prefix("data: "));
                }
                let event =
                    (name == Some(wanted)).then(|| serde_json::from_str(data.unwrap()).unwrap());
                self.buffered = rest.to_owned();
                if let Some(event) = event {
                    return event;
                }
            } else {
                let chunk = self
                    .response
                    .chunk()
                    .await
                    .unwrap()
                    .expect("SSE stream is open");
                self.buffered.push_str(std::str::from_utf8(&chunk).unwrap());
            }
        }
    }
}

async fn drive<T>(app: &mut App, result: impl Future<Output = T>) -> T {
    let result = timeout(DEADLINE, result);
    tokio::pin!(result);
    loop {
        app.update();
        tokio::select! {
            result = &mut result => return result.expect("daemon publishes tool activity"),
            () = sleep(Duration::from_millis(5)) => {}
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_a_desktop_write_after_approval_keeps_the_unknown_outcome_offer() {
    let mut fixture = Fixture::start().await;
    let caller = fixture.pair("Windows").await;
    let caller = caller["token"].as_str().unwrap();
    let target = fixture.pair("Mac mini").await;
    let device = target["device"]["id"].as_str().unwrap().parse().unwrap();
    let token = target["token"].as_str().unwrap();
    let desktop_url = format!("{}/api/desktop-tools", fixture.url);
    let mut desktop = Events::new(
        fixture
            .client
            .get(&desktop_url)
            .bearer_auth(token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .send()
            .await
            .unwrap(),
    );
    let ready = desktop.next("ready").await;
    let session = ready["session"].as_str().unwrap();
    let mut activity = Events::new(
        fixture
            .client
            .get(format!("{}/bots/{}/events", fixture.url, fixture.bot))
            .bearer_auth(caller)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .send()
            .await
            .unwrap(),
    );
    let (turns, pending) = mpsc::unbounded_channel();
    let mut app = crate::agent::headless_app(
        pending,
        fixture.outgoing.clone(),
        tokio::runtime::Handle::current(),
        fixture.directory.path(),
        &fixture.store,
    );
    crate::desktop_tools::install(&mut app, fixture.desktops.clone());
    app.finish();
    app.cleanup();
    let server = fixture.run(turns);

    for (approved, path) in [(false, "pre-approval.txt"), (true, "approved.txt")] {
        let arguments = json!({"device":"Mac mini", "path":path, "content":"desktop fixture"});
        let call = fixture
            .offer(
                "desktop_write",
                ToolDestination::Desktop(device),
                arguments,
                Some("Mac mini"),
            )
            .await;
        assert_eq!(
            fixture.retry(call, caller).send().await.unwrap().status(),
            StatusCode::ACCEPTED
        );
        let request = drive(&mut app, desktop.next("request")).await;
        let running = loop {
            let mut item = activity.next("item").await;
            let tool = &mut item["tool"];
            if tool["retryOf"] == call.to_string() && tool["status"] == "running" {
                break tool.take();
            }
        };
        let request_id = request["id"].as_str().unwrap();
        let authorize = || {
            fixture
                .client
                .post(format!("{desktop_url}/{session}/{request_id}/authorize"))
                .bearer_auth(token)
                .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
                .send()
        };
        let applied = fixture.directory.path().join(path);
        if approved {
            assert_eq!(authorize().await.unwrap().status(), StatusCode::NO_CONTENT);
            fs::write(&applied, request["arguments"]["content"].as_str().unwrap()).unwrap();
        }

        // Removing an unsettled call is Rig's cancellation seam. The daemon observes its record.
        let world = app.world_mut();
        let effect = world
            .query_filtered::<Entity, (With<ToolRequest>, With<Running>)>()
            .single(world)
            .unwrap();
        world.despawn(effect);
        let item = drive(&mut app, activity.next("item")).await;
        let outcome = &item["tool"];
        assert_eq!(outcome["id"], running["id"]);
        assert_eq!(outcome["device"], "Mac mini");
        if approved {
            assert_eq!(fs::read_to_string(applied).unwrap(), "desktop fixture");
            assert_eq!(outcome["status"], "interrupted");
            assert_eq!(
                outcome["retry"],
                json!({"desktop": true, "outcomeUnknown": true})
            );
            assert_eq!(outcome["problem"]["code"], "tool_desktop_outcome_unknown");
            let call = outcome["id"].as_str().unwrap().parse().unwrap();
            assert_eq!(
                fixture.retry(call, caller).send().await.unwrap().status(),
                StatusCode::ACCEPTED
            );
            let retried = drive(&mut app, desktop.next("request")).await;
            assert_eq!(retried["arguments"], request["arguments"]);
            assert_ne!(retried["id"], request["id"]);
        } else {
            assert!(!applied.exists());
            assert_eq!(outcome["status"], "cancelled");
            assert!(outcome.get("retry").is_none());
            assert_eq!(authorize().await.unwrap().status(), StatusCode::NOT_FOUND);
        }
    }
    server.abort();
}
