use std::time::Duration;

use metheus_daemon_instance::{
    DaemonHome, LockedDaemonHome, PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER,
};
use reqwest::Client;
use rig_core::message::{ToolFunction, ToolName};
use rig_harness::prelude::Wake;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::time::timeout;

use super::*;
use crate::agent::AgentCommand;
use crate::conversation_writer::{self, ConversationCommand, ConversationStartup};
use crate::store::{ToolDestination, ToolInput, ToolProgress, ToolStatus};
use crate::{random_secret, token_digest};

const DEADLINE: Duration = Duration::from_secs(5);

struct Fixture {
    url: String,
    operator: String,
    client: Client,
    store: Store,
    desktops: Desktops,
    recall: Recall,
    outgoing: ConversationWriter,
    commands: Option<mpsc::UnboundedReceiver<ConversationCommand>>,
    bot: Uuid,
    _home: LockedDaemonHome,
    _directory: tempfile::TempDir,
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
        let app = router(
            store.clone(),
            outgoing.clone(),
            token_digest(&instance.token),
            instance.id,
            recall.clone(),
            desktops.clone(),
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
            outgoing,
            commands: Some(commands),
            bot: bot["id"].as_str().unwrap().parse().unwrap(),
            _home: home,
            _directory: directory,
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
async fn a_revoked_device_cannot_use_the_retired_tool_retry_route() {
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
    let response = retry.send().await.unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["code"], "tool_retry_unavailable");
    assert!(dispatched.try_recv().is_err());
    server.abort();
}
