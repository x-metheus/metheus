use base64::{Engine, engine::general_purpose::STANDARD};
use metheus_protocol::{Health, PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER};
use reqwest::{Method, StatusCode, header};
use serde_json::{Value, json};

use super::{
    BOOTSTRAP_KEY, Daemon, MODEL, Provider, ReplyStream, SETTINGS_TOKEN, http_client, https::Https,
    mcp_oauth::OAuthFixture, settings_command, settings_json, versioned_client,
};

#[derive(Clone, Copy, Debug)]
enum Screen {
    Absent,
    Unavailable,
    Paused,
    Healthy,
}

impl Screen {
    const ALL: [Self; 4] = [Self::Absent, Self::Unavailable, Self::Paused, Self::Healthy];

    fn configure(self, root: &std::path::Path, command: &mut std::process::Command) {
        let binary = root.join("screen.cmd");
        let state = match self {
            Self::Absent => return,
            Self::Unavailable => {
                command.env("METHEUS_BOT_SCREEN_EXECUTOR", binary);
                return;
            }
            Self::Paused => "dict(status='paused', screen='active', revision=revision)",
            Self::Healthy => {
                "dict(status='available', observation=dict(screen='idle'), revision=revision)"
            }
        };
        super::screen_executor::mock(
            &binary,
            &format!(
                r#"
import json, sys, uuid
revision = str(uuid.uuid4())
for line in sys.stdin.buffer:
    request = json.loads(line)
    assert request.pop('operation') == {{'op': 'probe'}}
    request['state'] = {state}
    print(json.dumps(request), flush=True)
"#
            ),
        );
        command.env("METHEUS_BOT_SCREEN_EXECUTOR", binary);
    }

    fn capabilities(self) -> Value {
        match self {
            Self::Absent => json!({"botComputer":"unsupported"}),
            Self::Unavailable => json!({"botComputer":"temporarily_unavailable"}),
            Self::Paused => json!({"botComputer":"paused"}),
            Self::Healthy => json!({"botComputer":"available", "screen":"idle"}),
        }
    }
}

#[tokio::test]
async fn device_access_survives_restart_and_revocation_closes_both_streams() {
    for screen in Screen::ALL {
        paired_client_contract(Transport::Local, screen).await;
    }
}

#[tokio::test]
async fn standalone_https_paired_client_contract() {
    for screen in Screen::ALL {
        paired_client_contract(Transport::Https(&Https::new()), screen).await;
    }
}

#[tokio::test]
async fn private_http_pairs_and_reconnects_after_restart_without_admin_routes() {
    paired_client_contract(Transport::Http(None), Screen::Absent).await;
}

enum Transport<'a> {
    Local,
    Http(Option<std::net::SocketAddr>),
    Https(&'a Https),
}

fn http_address() -> std::net::SocketAddr {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
}

fn remote_port_in_use(error: &str) -> bool {
    error
        .lines()
        .any(|line| line.contains("remote_bind_failed") && line.contains("io_kind=Some(AddrInUse)"))
}

impl Transport<'_> {
    async fn launch(
        &mut self,
        directory: &std::path::Path,
        command: impl Fn() -> std::process::Command,
    ) -> (Daemon, String) {
        match self {
            Self::Local => {
                let daemon = Daemon::launch(command()).await;
                let origin = daemon.url.clone();
                (daemon, origin)
            }
            Self::Https(tls) => {
                let mut command = command();
                tls.configure(&mut command, directory);
                (Daemon::launch(command).await, tls.url())
            }
            Self::Http(preferred) => {
                let http = |address: std::net::SocketAddr| {
                    let mut command = command();
                    command.arg("--remote-listen").arg(address.to_string());
                    command
                };
                // LISTENING advertises only the local socket. Another listener can take
                // the remote port between our probe and the daemon's bind, even on restart.
                let address = preferred.get_or_insert_with(http_address);
                let daemon = match Daemon::try_launch(http(*address)).await {
                    Ok(daemon) => daemon,
                    Err(error) if remote_port_in_use(&error) => {
                        eprintln!("Remote address {address} already in use, choosing another port");
                        *address = http_address();
                        Daemon::launch(http(*address)).await
                    }
                    Err(error) => panic!("{error}"),
                };
                (daemon, format!("http://{address}"))
            }
        }
    }
}

async fn assert_remote_restrictions(
    client: &reqwest::Client,
    origin: &str,
    device: &str,
    token: &str,
) {
    for (method, path) in [
        (Method::GET, "/api/devices/paired"),
        (Method::POST, "/api/pairing/codes"),
        (
            Method::POST,
            &format!("/api/devices/paired/{device}/revoke"),
        ),
        (Method::POST, "/api/credential-vault/clear-secret-values"),
        (Method::POST, "/internal/shutdown"),
        (Method::POST, "/update/install"),
    ] {
        for bearer in [SETTINGS_TOKEN, token] {
            let response = client
                .request(method.clone(), format!("{origin}{path}"))
                .bearer_auth(bearer)
                .json(&json!({"name":"Remote", "version":"1.2.3"}))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        }
    }
    for path in ["/bots", "/settings"] {
        let response = client
            .get(format!("{origin}{path}"))
            .bearer_auth(SETTINGS_TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
    }
}

async fn webhook_and_cancellation(
    daemon: &Daemon,
    origin: &str,
    client: &reqwest::Client,
    token: &str,
    provider: &mut Provider,
) {
    use super::scheduled_tasks::{brief_data, webhooks::Webhook};
    let local = http_client();
    let bot = daemon.create(&local).await;
    let id = super::bot_id(&bot);
    let task = Webhook::create(daemon, &local, id, provider).await;
    let bot_url = format!("{origin}/bots/{id}");
    let setup: Value = client
        .get(format!("{bot_url}/scheduled-tasks/{}/webhook", task.task))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let payload = json!({"build": 425});
    let delivery = |bearer: &str| {
        client
            .post(format!("{origin}{}", setup["path"].as_str().unwrap()))
            .bearer_auth(bearer)
            .json(&payload)
            .send()
    };
    assert_eq!(
        delivery(token).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        delivery(setup["token"].as_str().unwrap())
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
    let call = provider.next().await;
    assert_eq!(
        brief_data(&call),
        json!({"kind": "webhook", "payload": payload})
    );
    let deleted = client
        .delete(&bot_url)
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    tokio::time::timeout(super::DEADLINE, call.response.closed())
        .await
        .expect("deleting the Bot cancels the in-flight Run");
}

async fn paired_client_contract(mut transport: Transport<'_>, screen: Screen) {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let tls = match transport {
        Transport::Https(tls) => Some(tls),
        _ => None,
    };
    let oauth = OAuthFixture::for_transport(&db, tls).await;
    let builder = || {
        tls.map_or_else(super::http_client_builder, |tls| {
            tls.client().timeout(super::DEADLINE)
        })
    };
    let start = || {
        let mut command = settings_command(&db, &provider);
        screen.configure(directory.path(), &mut command);
        command
            .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
            .env("METHEUS_AGENT_MODEL", MODEL);
        command
    };
    let (daemon, origin) = transport.launch(directory.path(), start).await;
    let anonymous = versioned_client(builder());
    let health: Value = anonymous
        .get(format!("{origin}/health"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let instance_id: uuid::Uuid = serde_json::from_value(health["instanceId"].clone()).unwrap();
    assert_eq!(
        health,
        json!({"service": "metheus-agent-daemon", "instanceId": instance_id, "protocolVersion": PROTOCOL_VERSION})
    );
    let pre_negotiation: Health = serde_json::from_value(json!({
        "service": "metheus-agent-daemon",
        "instanceId": instance_id,
    }))
    .unwrap();
    assert_eq!(pre_negotiation.protocol_version, 0);
    let client = versioned_client(builder());
    let bots = format!("{origin}/bots");
    let native = anonymous.get(&bots).send().await.unwrap();
    let browser = anonymous
        .get(&bots)
        .header(header::ORIGIN, "http://tauri.localhost")
        .send()
        .await
        .unwrap();
    let preflight = anonymous
        .request(Method::OPTIONS, &bots)
        .header(header::ORIGIN, "http://tauri.localhost")
        .header(header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
        .header(
            header::ACCESS_CONTROL_REQUEST_HEADERS,
            PROTOCOL_VERSION_HEADER,
        )
        .header("access-control-request-private-network", "true")
        .send()
        .await
        .unwrap();
    for response in [&native, &browser, &preflight] {
        assert!(
            response
                .headers()
                .get_all(header::VARY)
                .iter()
                .all(|value| {
                    value
                        .to_str()
                        .unwrap()
                        .split(',')
                        .all(|name| !name.trim().eq_ignore_ascii_case("Origin"))
                })
        );
        assert!(
            response
                .headers()
                .keys()
                .all(|name| !name.as_str().starts_with("access-control-"))
        );
    }
    let native_problem = settings_json(native, StatusCode::UNAUTHORIZED).await;
    assert_eq!(native_problem["code"], "device_pairing_required");
    for response in [browser, preflight] {
        assert_eq!(
            settings_json(response, StatusCode::UNAUTHORIZED).await,
            native_problem
        );
    }
    let pairing_codes = format!("{}/api/pairing/codes", daemon.url);
    for (name, code) in [
        ("   ".to_owned(), "device_name_required"),
        ("Desk\nTop".to_owned(), "device_name_invalid"),
        ("裝".repeat(41), "device_name_too_long"),
    ] {
        let invalid = client
            .post(&pairing_codes)
            .bearer_auth(SETTINGS_TOKEN)
            .json(&json!({"name": name}))
            .send()
            .await
            .unwrap();
        let problem = settings_json(invalid, StatusCode::BAD_REQUEST).await;
        assert_eq!(problem["code"], code);
        assert_eq!(problem["field"], "name");
        if code == "device_name_too_long" {
            assert_eq!(problem["params"], json!({"max_bytes": 120}));
        }
    }

    let code: Value = client
        .post(&pairing_codes)
        .bearer_auth(SETTINGS_TOKEN)
        .json(&json!({"name":"Fixture desktop"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let exchange = || {
        anonymous
            .post(format!("{origin}/api/pairing/exchange"))
            .json(&json!({"code":code["code"]}))
            .send()
    };
    let (first, second) = tokio::join!(exchange(), exchange());
    let (first, second) = (first.unwrap(), second.unwrap());
    let (accepted, rejected) = if first.status().is_success() {
        (first, second)
    } else {
        (second, first)
    };
    let problem = settings_json(rejected, StatusCode::UNAUTHORIZED).await;
    assert_eq!(problem["code"], "pairing_code_rejected");
    assert_eq!(problem["field"], "code");
    let device: Value = accepted.error_for_status().unwrap().json().await.unwrap();
    let token = device["token"].as_str().unwrap();
    let id = device["device"]["id"].as_str().unwrap();
    let avatar = json!({
        "style": "metheus", "seed": "preview", "palette": "brand",
        "colors": {"ink": "#000000", "light": "#FFFFFF", "flame": "#FF3301"},
        "variants": {}, "personality": "calm"
    });
    let created: Value = client
        .post(&bots)
        .bearer_auth(token)
        .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
        .json(&json!({"name":"Fixture Bot", "avatar": avatar}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created["avatar"], avatar);
    for (field, invalid_value, code) in [
        ("mode", json!("unknown"), "permission_mode_invalid"),
        ("alwaysAsk", json!(["   "]), "permission_rules_invalid"),
        (
            "allowWithoutAsking",
            json!(["   "]),
            "permission_rules_invalid",
        ),
    ] {
        let mut input = json!({"mode":"automatic_review", "alwaysAsk":[], "allowWithoutAsking":[]});
        input[field] = invalid_value;
        let invalid = client
            .put(format!("{origin}/settings/bot-permissions"))
            .bearer_auth(token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .json(&input)
            .send()
            .await
            .unwrap();
        let problem = settings_json(invalid, StatusCode::BAD_REQUEST).await;
        assert_eq!(problem["code"], code, "{field}");
        assert_eq!(problem["field"], field);
    }

    let bot = created["id"].as_str().unwrap();
    let capabilities = client
        .get(format!("{bots}/{bot}/capabilities"))
        .bearer_auth(token)
        .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
        .send()
        .await
        .unwrap();
    assert_eq!(
        settings_json(capabilities, StatusCode::OK).await,
        screen.capabilities(),
        "{screen:?}"
    );
    for (method, url) in [
        (Method::POST, bots.clone()),
        (Method::PATCH, format!("{bots}/{bot}")),
    ] {
        let invalid = client
            .request(method, url)
            .bearer_auth(token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .json(&json!({"name":"   "}))
            .send()
            .await
            .unwrap();
        let problem = settings_json(invalid, StatusCode::BAD_REQUEST).await;
        assert_eq!(problem["code"], "bot_name_required");
        assert_eq!(problem["field"], "name");
    }
    assert_eq!(
        client
            .get(format!("{}/api/devices/paired", daemon.url))
            .bearer_auth(token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    if !matches!(transport, Transport::Local) {
        assert_remote_restrictions(&client, &origin, id, token).await;
    }
    let callback_origin = if tls.is_some() { &origin } else { &daemon.url };
    oauth
        .check_callback(&daemon, callback_origin, &client, token)
        .await;
    daemon.stop().await;

    let (daemon, origin) = transport.launch(directory.path(), start).await;
    let bots = format!("{origin}/bots");
    let url = format!("{bots}/{bot}");
    let settings = format!("{origin}/settings");
    let events = format!("{url}/events");
    let desktop = format!("{origin}/api/desktop-tools");
    let unversioned = builder().build().unwrap();
    for (endpoint, version) in [
        (&bots, None),
        (&settings, Some("invalid")),
        (&events, Some("0")),
        (&events, Some("7")),
        (&desktop, Some("9")),
        (&bots, Some("11")),
        (&bots, Some("18")),
        (&desktop, None),
    ] {
        let request = unversioned.get(endpoint).bearer_auth(token);
        let request = match version {
            Some(version) => request.header(PROTOCOL_VERSION_HEADER, version),
            None => request,
        };
        let response = request.send().await.unwrap();
        let error = settings_json(response, StatusCode::CONFLICT).await;
        assert_eq!(
            error,
            json!({
                "code": "protocol_version_mismatch",
                "message": "the desktop and Agent Daemon protocol versions must match",
                "protocolVersion": PROTOCOL_VERSION,
            }),
            "{endpoint}",
        );
    }
    let duplicate = client
        .get(&bots)
        .bearer_auth(token)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
        .send()
        .await
        .unwrap();
    let problem = settings_json(duplicate, StatusCode::UNAUTHORIZED).await;
    assert_eq!(problem["code"], "device_pairing_required");
    for version in [
        metheus_protocol::MIN_CLIENT_PROTOCOL_VERSION,
        PROTOCOL_VERSION,
        PROTOCOL_VERSION + 1,
    ] {
        let list: Value = unversioned
            .get(&bots)
            .header(header::AUTHORIZATION, format!("bearer {token}"))
            .header(PROTOCOL_VERSION_HEADER, version)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(list, json!([created]));
    }
    let missing_bot = client
        .get(format!("{bots}/{}", uuid::Uuid::nil()))
        .bearer_auth(token)
        .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
        .send()
        .await
        .unwrap();
    let problem = settings_json(missing_bot, StatusCode::NOT_FOUND).await;
    let desktop_fixture: Value = serde_json::from_str(include_str!(
        "../../../../crates/protocol/tests/fixtures/bot-not-found.json"
    ))
    .expect("read Bot-not-found wire fixture");
    assert_eq!(problem, desktop_fixture);
    assert_eq!(
        client
            .get(&settings)
            .bearer_auth(token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    webhook_and_cancellation(&daemon, &origin, &client, token, &mut provider).await;
    let mut conversation = ReplyStream::new(
        client
            .get(&events)
            .bearer_auth(token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .send()
            .await
            .unwrap(),
    );
    let receipt: Value = super::attachments::upload(
        &client,
        &url,
        token,
        "chat",
        uuid::Uuid::new_v4(),
        "swatch.png",
    )
    .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
    .body(STANDARD.decode(super::attachments::PNG).unwrap())
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap()
    .json()
    .await
    .unwrap();
    let mut reply = ReplyStream::new(
        client
            .post(format!("{url}/messages"))
            .bearer_auth(token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .json(
                &json!({"text":"Name the reference swatch.", "attachments": [
                    {"type":"reference", "id":receipt["asset_id"]}
                ]}),
            )
            .send()
            .await
            .unwrap(),
    );
    let call = provider.next().await;
    while conversation.until("item").await["work"]["status"] != "running" {}
    let snapshot: Value = client
        .get(&url)
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let cursor = snapshot["cursor"].as_str().unwrap();
    let history = Daemon::conversation_from_snapshot(&snapshot);
    let attachment = history["messages"][0]["attachments"][0]["id"]
        .as_str()
        .unwrap();
    let download = client
        .get(format!("{url}/attachments/{attachment}"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(download.headers()[header::CONTENT_TYPE], "image/png");
    assert_eq!(
        download.bytes().await.unwrap(),
        STANDARD.decode(super::attachments::PNG).unwrap()
    );
    drop(conversation);
    let mut conversation = ReplyStream::new(
        client
            .get(&events)
            .bearer_auth(token)
            .header("Last-Event-ID", cursor)
            .send()
            .await
            .unwrap(),
    );
    assert_eq!(snapshot["provisional"], json!([]));

    let revoke = format!("{}/api/devices/paired/{id}/revoke", daemon.url);
    assert_eq!(
        client
            .post(&revoke)
            .bearer_auth(SETTINGS_TOKEN)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    assert!(reply.next().await.is_none());
    assert!(conversation.next().await.is_none());
    let already_revoked = http_client().post(&revoke).send().await.unwrap();
    let problem = settings_json(already_revoked, StatusCode::NOT_FOUND).await;
    assert_eq!(problem["code"], "device_not_found");
    for endpoint in [&url, &settings, &events] {
        let response = client
            .get(endpoint)
            .bearer_auth(token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .send()
            .await
            .unwrap();
        assert_eq!(response.headers()[header::WWW_AUTHENTICATE], "Bearer");
        let problem = settings_json(response, StatusCode::UNAUTHORIZED).await;
        assert_eq!(problem["code"], "device_pairing_required");
    }
    let mut operator = ReplyStream::new(
        client
            .get(format!("{}/bots/{bot}/events", daemon.url))
            .bearer_auth(SETTINGS_TOKEN)
            .header("Last-Event-ID", cursor)
            .send()
            .await
            .unwrap(),
    );
    call.text("The reference is amber.").await;
    assert_eq!(
        operator.expect_reply("committed").await["text"],
        "The reference is amber."
    );
    daemon.stop().await;
}
