mod collaboration;
mod library;
mod updates;

use std::fs;
use std::sync::Arc;
use std::time::{Duration, Instant};

use metheus_daemon_instance::{DaemonHome, LockedDaemonHome};
use metheus_protocol::{PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER};
use reqwest::{Client, header};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::time::timeout;

use super::*;
use crate::conversation_writer::{self, ConversationCommand, ConversationStartup};
use crate::instance::Instance;
use crate::runtime_port::{RuntimeCommand, test_support::NoPlanning};
use crate::token_digest;
use crate::updates::{Checker, Startup, Updates};

const DEADLINE: Duration = Duration::from_secs(5);

struct Fixture {
    url: String,
    remote: String,
    operator: String,
    client: Client,
    update_client: crate::network::ServiceClient,
    store: Store,
    recall: Recall,
    diagnostics: metheus_logging::Diagnostics,
    commands: Option<mpsc::UnboundedReceiver<ConversationCommand>>,
    bot: Uuid,
    home: Arc<LockedDaemonHome>,
    directory: tempfile::TempDir,
}

impl Fixture {
    async fn start() -> Self {
        Self::start_with_updates(updates::startup()).await.0
    }

    async fn start_with_updates(startup: Startup<'_>) -> (Self, Option<Checker>) {
        let directory = tempfile::tempdir().unwrap();
        let mut home = DaemonHome::at(directory.path()).unwrap().lock().unwrap();
        let instance = Instance::initialize(&mut home).unwrap();
        let (updates, checker) = Updates::prepare(startup);
        let store = Store::open(&instance.database).unwrap();
        let (outgoing, commands) = conversation_writer::channel();
        let desktops = TargetDevices::new(store.clone());
        let recall = Recall::start(&tokio::runtime::Handle::current(), None, store.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let diagnostics = metheus_logging::Diagnostics::new(Some(directory.path()));
        let api = Api::new(
            store.clone(),
            outgoing.clone(),
            token_digest(&instance.token),
            instance.id,
            recall.clone(),
            desktops.clone(),
            StatusSources {
                computer: Default::default(),
                diagnostics: DiagnosticsSource {
                    started_at: Instant::now() - Duration::from_secs(90),
                    diagnostics: diagnostics.clone(),
                },
                updates,
            },
        );
        let remote_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let remote = format!("http://{}", remote_listener.local_addr().unwrap());
        let app = api.router(Audience::Local, None);
        let remote_app = api.router(
            Audience::Remote,
            Some(shutdown::Managed {
                token: token_digest("managed"),
                session: Some(metheus_daemon_instance::ManagedSessionIdentity {
                    instance_id: instance.id,
                    boot_id: Uuid::new_v4(),
                }),
            }),
        );
        tokio::spawn(async move { axum::serve(remote_listener, remote_app).await.unwrap() });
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
        let fixture = Self {
            url,
            remote,
            operator: instance.token.to_string(),
            #[cfg(any(windows, target_os = "macos"))]
            update_client: crate::network::ServiceClient::from(client.clone()),
            #[cfg(not(any(windows, target_os = "macos")))]
            update_client: client.clone(),
            client,
            store,
            recall,
            diagnostics,
            commands: Some(commands),
            bot: bot["id"].as_str().unwrap().parse().unwrap(),
            home: Arc::new(home),
            directory,
        };
        (fixture, checker)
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
            .post(format!("{}/api/pairing/exchange", self.remote))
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

    fn run(&mut self, turns: mpsc::UnboundedSender<RuntimeCommand>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(conversation_writer::run(
            self.store.clone(),
            Arc::new(turns),
            NoPlanning,
            self.commands.take().unwrap(),
            self.recall.clone(),
            ConversationStartup::default(),
        ))
    }
}

#[tokio::test]
async fn message_search_accepts_only_bounded_queries_from_paired_devices() {
    let fixture = Fixture::start().await;
    let device = fixture.pair("Search desktop").await;
    let search = |body: Value| {
        fixture
            .client
            .post(format!("{}/conversations/search", fixture.remote))
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .json(&body)
    };
    assert_eq!(
        search(json!({"query":"hello"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let token = device["token"].as_str().unwrap();
    for invalid in [
        json!({"query":"  "}),
        json!({"query":"文".repeat(129)}),
        json!({"query":"hello", "before":"0"}),
    ] {
        let response = search(invalid).bearer_auth(token).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    let response = search(json!({"query":"hello", "kind":"links", "before":"9007199254740993"}))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({"items":[],"nextBefore":null})
    );
}

#[tokio::test]
async fn remote_audience_excludes_administration_and_operator_authority() {
    const GET: reqwest::Method = reqwest::Method::GET;
    const POST: reqwest::Method = reqwest::Method::POST;
    let fixture = Fixture::start().await;
    let device = fixture.pair("Remote desktop").await;
    let token = device["token"].as_str().unwrap();
    let remote = &fixture.remote;
    for (method, path) in [
        (POST, "/api/pairing/codes"),
        (GET, "/api/devices/paired"),
        (POST, "/api/devices/paired/invalid/revoke"),
        (POST, "/api/credential-vault/clear-secret-values"),
        (POST, "/internal/shutdown"),
        (GET, "/internal/managed-session"),
        (POST, "/update/install"),
        (POST, "/update/install/extra"),
    ] {
        let response = fixture
            .client
            .request(method, format!("{remote}{path}"))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
    for path in ["/bots", "/settings", "/update"] {
        let get = || fixture.client.get(format!("{remote}{path}"));
        let denied = get().bearer_auth(&fixture.operator).send().await.unwrap();
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED, "{path}");
        let mut paired = get().bearer_auth(token);
        if path != "/update" {
            paired = paired.header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION);
        }
        assert_eq!(
            paired.send().await.unwrap().status(),
            StatusCode::OK,
            "{path}"
        );
    }
    let wrong_method = fixture
        .client
        .post(format!("{remote}/update"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_method.status(), StatusCode::METHOD_NOT_ALLOWED);
    let head = fixture
        .client
        .head(format!("{remote}/update"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(head.status(), StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn local_revocation_closes_remote_device_streams() {
    let fixture = Fixture::start().await;
    let device = fixture.pair("Remote stream").await;
    let stream = fixture
        .client
        .get(format!("{}/bots/{}/events", fixture.remote, fixture.bot))
        .bearer_auth(device["token"].as_str().unwrap())
        .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(stream.headers()[header::CONTENT_TYPE], "text/event-stream");
    let id = device["device"]["id"].as_str().unwrap();
    let revoked = fixture
        .client
        .post(format!("{}/api/devices/paired/{id}/revoke", fixture.url))
        .bearer_auth(&fixture.operator)
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    stream
        .bytes()
        .await
        .expect("remote event stream closed cleanly");
}

#[tokio::test]
async fn standalone_shutdown_rejects_writes_and_closes_an_open_stream() {
    let fixture = Fixture::start().await;
    let internal = fixture
        .client
        .post(format!("{}/internal/shutdown", fixture.url))
        .send()
        .await
        .expect("standalone internal route response");
    assert_eq!(internal.status(), StatusCode::NOT_FOUND);

    let device = fixture.pair("Shutdown desktop").await;
    let stream = fixture
        .client
        .get(format!("{}/bots/{}/events", fixture.url, fixture.bot))
        .bearer_auth(device["token"].as_str().unwrap())
        .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
        .send()
        .await
        .expect("open a paired event stream")
        .error_for_status()
        .expect("event stream accepted before shutdown");
    assert_eq!(stream.headers()[header::CONTENT_TYPE], "text/event-stream");

    fixture.store.shutdown().request();

    for path in ["/api/desktop-tools", "/mcp/oauth/callback"] {
        let response = fixture
            .client
            .get(format!("{}{path}", fixture.remote))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE, "{path}");
    }
    let write = fixture
        .client
        .post(format!("{}/bots", fixture.url))
        .bearer_auth(&fixture.operator)
        .json(&json!({"name":"During shutdown"}))
        .send()
        .await
        .expect("write response during shutdown");
    assert_eq!(write.status(), StatusCode::SERVICE_UNAVAILABLE);
    stream.bytes().await.expect("event stream closed cleanly");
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
    let paired = || request().bearer_auth(device["token"].as_str().unwrap());
    for rejected in [
        paired(),
        paired().header(PROTOCOL_VERSION_HEADER, "invalid"),
        paired().header(PROTOCOL_VERSION_HEADER, 9),
        paired().header(PROTOCOL_VERSION_HEADER, 20),
        paired()
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION),
    ] {
        let response = rejected.send().await.unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["code"], "protocol_version_mismatch");
    }
    for version in [PROTOCOL_VERSION, PROTOCOL_VERSION + 1] {
        let response = paired()
            .header(PROTOCOL_VERSION_HEADER, version)
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "client protocol {version}"
        );
    }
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
            "protocolVersion": PROTOCOL_VERSION,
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
async fn protocol_seven_does_not_route_legacy_retry_or_credential_recovery_requests() {
    let fixture = Fixture::start().await;
    let device = fixture.pair("Protocol seven desktop").await;
    let token = device["token"].as_str().unwrap();
    let bot = fixture.bot;
    let call = Uuid::nil();
    for (method, path) in [
        (
            reqwest::Method::POST,
            format!("/bots/{bot}/tools/{call}/retry"),
        ),
        (reqwest::Method::GET, "/credential-recoveries".to_owned()),
    ] {
        let response = fixture
            .client
            .request(method, format!("{}{}", fixture.url, path))
            .bearer_auth(token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}
