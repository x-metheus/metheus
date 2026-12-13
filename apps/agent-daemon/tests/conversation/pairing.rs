use metheus_protocol::{Health, PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER};
use reqwest::{Method, StatusCode, header};
use serde_json::{Value, json};

use super::{
    BOOTSTRAP_KEY, Daemon, MODEL, Provider, ReplyStream, SETTINGS_TOKEN, http_client,
    provision_settings, settings_command, settings_json, unauthenticated_client,
};

#[tokio::test]
async fn device_access_survives_restart_and_revocation_closes_both_streams() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    provision_settings(&db);
    let start = || {
        let mut command = settings_command(&db, &provider);
        command
            .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
            .env("METHEUS_AGENT_MODEL", MODEL);
        command
    };
    let daemon = Daemon::launch(start()).await;
    let anonymous = unauthenticated_client();
    let health: Value = anonymous
        .get(format!("{}/health", daemon.url))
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
    let client = http_client();
    let bots = format!("{}/bots", daemon.url);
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
            .post(format!("{}/api/pairing/exchange", daemon.url))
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
    let created: Value = client
        .post(&bots)
        .bearer_auth(token)
        .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
        .json(&json!({"name":"Fixture Bot"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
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
            .put(format!("{}/settings/bot-permissions", daemon.url))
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
    daemon.stop().await;

    let daemon = Daemon::launch(start()).await;
    let bots = format!("{}/bots", daemon.url);
    let url = format!("{bots}/{bot}");
    let settings = format!("{}/settings", daemon.url);
    let events = format!("{url}/events");
    let desktop = format!("{}/api/desktop-tools", daemon.url);
    let unversioned = super::http_client_builder().build().unwrap();
    for (endpoint, version) in [
        (&bots, None),
        (&settings, Some("invalid")),
        (&events, Some("0")),
        (&events, Some("7")),
        (&desktop, Some("9")),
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
    for version in [10, PROTOCOL_VERSION, PROTOCOL_VERSION + 1] {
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
    let mut conversation = ReplyStream::new(
        client
            .get(&events)
            .bearer_auth(token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .send()
            .await
            .unwrap(),
    );
    let mut reply = ReplyStream::new(
        client
            .post(format!("{url}/messages"))
            .bearer_auth(token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .json(&json!({"text":"Name the reference swatch."}))
            .send()
            .await
            .unwrap(),
    );
    let call = provider.next().await;
    while conversation.until("item").await["work"]["status"] != "running" {}
    call.text("The reference").await;
    let fragment = reply.expect("fragment").await;
    assert_eq!(fragment["text"], "The reference");
    assert_eq!(conversation.expect_reply("fragment").await, fragment);
    let snapshot = daemon.snapshot(&client, bot).await;
    let cursor = snapshot["cursor"].as_str().unwrap();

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
    let already_revoked = client.post(&revoke).send().await.unwrap();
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
            .get(&events)
            .bearer_auth(SETTINGS_TOKEN)
            .header("Last-Event-ID", cursor)
            .send()
            .await
            .unwrap(),
    );
    assert_eq!(operator.expect("fragment_snapshot").await, fragment);
    call.text(" is amber.").await;
    assert_eq!(
        operator.expect_reply("fragment").await["text"],
        " is amber."
    );
    call.finish().await;
    assert_eq!(
        operator.expect_reply("committed").await["text"],
        "The reference is amber."
    );
    daemon.stop().await;
}
