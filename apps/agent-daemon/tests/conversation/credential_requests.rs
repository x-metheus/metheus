use std::path::Path;

#[path = "credential_requests/one_time.rs"]
mod one_time;

use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

use super::host_tools::pair;
use super::scheduled_tasks::chat_tool;
use super::tool_discovery_search::{external::unavailable, load_native};
use super::{
    BOOTSTRAP_KEY, DEADLINE, Daemon, Provider, ReplyStream, SETTINGS_TOKEN, assert_secret_free,
    bot_id, chat_reply, http_client, settings_command, settings_json, timeline_items, transcript,
    unauthenticated_client,
};

pub(super) const SECRETS: &[&str] = &[
    "fixture-captured-login-secret",
    "fixture-losing-login-secret",
    "fixture-one-time-login-secret",
];
const TOOL: &str = "request_credential";
const EVENT: &str = "credential_request";

async fn start(db: &Path, provider: &Provider) -> Daemon {
    let mut command = settings_command(db, provider);
    command
        .env("METHEUS_AGENT_MODEL", "gpt-4.1-mini")
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY);
    Daemon::launch(command).await
}

struct Chat<'a> {
    daemon: &'a Daemon,
    client: &'a Client,
    token: &'a str,
    bot: &'a str,
}

impl Chat<'_> {
    fn url(&self, suffix: &str) -> String {
        format!("{}/bots/{}{suffix}", self.daemon.url, self.bot)
    }

    async fn events(&self, cursor: i64) -> ReplyStream {
        ReplyStream::new(
            self.client
                .get(self.url("/events"))
                .bearer_auth(self.token)
                .header("Last-Event-ID", cursor)
                .send()
                .await
                .unwrap(),
        )
    }

    async fn sync(&self) -> ReplyStream {
        let mut stream = ReplyStream::new(
            self.client
                .get(format!("{}/conversations/events", self.daemon.url))
                .bearer_auth(self.token)
                .send()
                .await
                .unwrap(),
        );
        assert_eq!(stream.expect("caught_up").await, Value::Null);
        assert_eq!(stream.cursor, None);
        stream
    }

    async fn pending(&self) -> Value {
        let response = self
            .client
            .get(self.url("/credential-requests?status=pending"))
            .bearer_auth(self.token)
            .send()
            .await
            .unwrap();
        settings_json(response, StatusCode::OK).await
    }

    async fn send(&self, text: &str) -> ReplyStream {
        ReplyStream::new(
            self.client
                .post(self.url("/messages"))
                .bearer_auth(self.token)
                .json(&json!({"text": text}))
                .send()
                .await
                .unwrap(),
        )
    }

    async fn resolve(&self, id: &Value, token: &str, input: Value) -> reqwest::Response {
        self.client
            .post(self.url(&format!("/credential-requests/{}", id.as_str().unwrap())))
            .bearer_auth(token)
            .json(&input)
            .send()
            .await
            .unwrap()
    }

    async fn vault(&self) -> Value {
        let response = self
            .client
            .get(format!("{}/settings/credential-vault", self.daemon.url))
            .bearer_auth(self.token)
            .send()
            .await
            .unwrap();
        settings_json(response, StatusCode::OK).await
    }
}

fn login() -> Value {
    json!({"kind":"login", "persistence":"vault", "label":"**Sign in**", "reason":"For reports",
        "url":"https://accounts.example.test/setup", "suggested_name":"Reports",
        "fields":[{"name":"username", "label":"Email"}, {"name":"password", "label":"Password"}]})
}

fn capture(password: &str, hosts: &[&str]) -> Value {
    json!({"decision":"save", "persistence":"vault", "name":"Reports", "allowedHosts":hosts,
        "fields":{"username":"analyst", "password":password}})
}

async fn request(events: &mut ReplyStream, status: &str) -> Value {
    tokio::time::timeout(DEADLINE, async {
        loop {
            let (name, data) = events.next().await.unwrap();
            if name == EVENT {
                assert_eq!(data["status"], status, "{data}");
                return data;
            }
        }
    })
    .await
    .expect("Conversation publishes credential requests")
}

fn tool_text<'a>(body: &'a Value, id: &str) -> &'a str {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["tool_call_id"] == id)
        .and_then(|message| {
            message["content"]
                .as_str()
                .or_else(|| message["content"][0]["text"].as_str())
        })
        .expect("provider receives the tool output")
}

fn tool_output(body: &Value, id: &str) -> Value {
    let output = tool_text(body, id);
    serde_json::from_str(output)
        .unwrap_or_else(|_| panic!("expected a structured tool outcome: {output}"))
}

#[tokio::test]
async fn credential_requests_sync_across_paired_clients() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let daemon = start(&db, &provider).await;
    let first_client = unauthenticated_client();
    let second_client = unauthenticated_client();
    let first_token = pair(&daemon, &first_client, "Other Bot desktop").await;
    let second_token = pair(&daemon, &second_client, "Owning Bot desktop").await;
    let owner = daemon.create(&second_client).await;
    let other = daemon.create(&first_client).await;
    let owning_chat = Chat {
        daemon: &daemon,
        client: &second_client,
        token: &second_token,
        bot: bot_id(&owner),
    };
    let other_chat = Chat {
        client: &first_client,
        token: &first_token,
        bot: bot_id(&other),
        ..owning_chat
    };
    let mut history = other_chat.send("Say hello.").await;
    chat_reply(provider.next().await, &mut history, "Hello.").await;
    let mut first_sync = other_chat.sync().await;
    let mut second_sync = owning_chat.sync().await;
    let _other_conversation = other_chat.events(0).await;
    let mut owner_events = owning_chat.events(0).await;
    let edit_avatar = async |personality: &str| {
        let response = second_client
            .patch(owning_chat.url(""))
            .bearer_auth(&second_token)
            .json(&json!({"avatar": {
                "style": "metheus", "seed": "preview", "palette": "brand",
                "colors": {"ink": "#000000", "light": "#FFFFFF", "flame": "#FF3301"},
                "variants": {}, "personality": personality
            }}))
            .send()
            .await
            .unwrap();
        settings_json(response, StatusCode::OK).await
    };
    let listed_profile = async || {
        let response = first_client
            .get(format!("{}/bots", daemon.url))
            .bearer_auth(&first_token)
            .send()
            .await
            .unwrap();
        let list = settings_json(response, StatusCode::OK).await;
        list.as_array()
            .unwrap()
            .iter()
            .find(|bot| bot["id"] == owning_chat.bot)
            .unwrap()
            .clone()
    };
    let edited = edit_avatar("calm").await;
    assert_eq!(owner_events.until("bot").await, edited);
    let _reply = owning_chat.send("Set up a credential for reports.").await;
    let mut input = login();
    input["allowed_hosts"] = json!(["https://API.example.test:443"]);
    input["fields"] = json!([{"name":"username", "label":"Username", "secret":true}]);
    let call = provider.next().await;
    let call = load_native(&mut provider, call, TOOL).await;
    call.tools(&[("capture", TOOL, input)]).await;
    let pending = request(&mut owner_events, "pending").await;
    let id = &pending["id"];
    assert_eq!(
        pending,
        json!({
            "id":id, "bot":owning_chat.bot, "status":"pending", "kind":"login",
            "persistence":"vault", "label":"**Sign in**", "reason":"For reports",
            "url":"https://accounts.example.test/setup", "suggestedName":"Reports",
            "allowedHosts":["api.example.test"],
            "fields":[
                {"name":"username", "label":"Username", "secret":false},
                {"name":"password", "secret":true}
            ]
        })
    );

    for sync in [&mut first_sync, &mut second_sync] {
        // Both desktops see a live invalidation, even with a different Bot open.
        assert_eq!(sync.expect("bot_profile_changed").await, owning_chat.bot);
        assert_eq!(sync.cursor, None);
        assert_eq!(sync.expect(EVENT).await, pending);
        let notice = sync.expect("device_notification").await;
        assert_eq!(notice["kind"], "credential_request_required");
        assert_eq!(notice["bot"], owning_chat.bot);
        assert_eq!(notice["requestId"], *id);
        assert_eq!(notice["botName"], owner["name"]);
        assert_eq!(sync.cursor, None);
    }
    assert_eq!(listed_profile().await, edited);
    assert_eq!(other_chat.pending().await, json!([]));
    drop(first_sync);
    let offline_edit = edit_avatar("playful").await;
    assert_eq!(
        second_sync.expect("bot_profile_changed").await,
        owning_chat.bot
    );
    let mut first_sync = other_chat.sync().await;
    assert_eq!(listed_profile().await, offline_edit);
    let first_owner_chat = Chat {
        bot: owning_chat.bot,
        ..other_chat
    };
    assert_eq!(first_owner_chat.pending().await, json!([pending]));
    let mut first_owner_events = first_owner_chat.events(0).await;
    assert_eq!(request(&mut first_owner_events, "pending").await, pending);

    let mut second_capture = capture(SECRETS[1], &["api.example.test"]);
    second_capture["fields"]["username"] = json!("second-analyst");
    let (first, second) = tokio::join!(
        first_owner_chat.resolve(id, &first_token, capture(SECRETS[0], &["api.example.test"])),
        owning_chat.resolve(id, &second_token, second_capture),
    );
    let first_won = first.status() == StatusCode::ACCEPTED;
    let (accepted, rejected) = if first_won {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(accepted.status(), StatusCode::ACCEPTED);
    assert!(accepted.bytes().await.unwrap().is_empty());
    assert_eq!(
        settings_json(rejected, StatusCode::CONFLICT).await["code"],
        "credential_request_stale"
    );
    let fulfilled = request(&mut owner_events, "fulfilled").await;
    assert_secret_free(fulfilled.to_string().as_bytes());
    assert_eq!(fulfilled["id"], *id);
    assert_eq!(
        request(&mut first_owner_events, "fulfilled").await,
        fulfilled
    );
    assert_eq!(first_sync.expect(EVENT).await, fulfilled);
    assert_eq!(second_sync.expect(EVENT).await, fulfilled);
    assert_eq!(first_owner_chat.pending().await, json!([]));
    let entries = owning_chat.vault().await;
    assert_eq!(entries.as_array().unwrap().len(), 1);
    assert_eq!(
        fulfilled["fulfillment"],
        json!({"persistence":"vault","name":entries[0]["name"]})
    );
    assert!(
        !fulfilled
            .to_string()
            .contains(entries[0]["handle"].as_str().unwrap())
    );
    assert_eq!(entries[0]["revision"], 1);
    let username = entries[0]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|field| field["name"] == "username")
        .unwrap();
    assert_eq!(username["label"], "Username");
    let password = entries[0]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|field| field["name"] == "password")
        .unwrap();
    assert!(password.get("label").is_none());
    assert_eq!(
        username["value"],
        if first_won {
            "analyst"
        } else {
            "second-analyst"
        }
    );

    provider
        .next()
        .await
        .tools(&[("decline", TOOL, login())])
        .await;
    let pending = request(&mut owner_events, "pending").await;
    assert_ne!(pending["id"], *id);
    assert_eq!(
        first_owner_chat
            .resolve(&pending["id"], &first_token, json!({"decision":"decline"}))
            .await
            .status(),
        StatusCode::ACCEPTED
    );
    let declined = request(&mut owner_events, "declined").await;
    for events in [&mut first_owner_events, &mut first_sync, &mut second_sync] {
        assert_eq!(request(events, "pending").await, pending);
        assert_eq!(request(events, "declined").await, declined);
    }
    assert_eq!(first_owner_chat.pending().await, json!([]));
    daemon.stop().await;
}

#[tokio::test]
async fn credential_requests_save_once_and_reuse_only_the_reviewed_entry() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let daemon = start(&db, &provider).await;
    let client = unauthenticated_client();
    let token = pair(&daemon, &client, "Capture desktop").await;
    let second = pair(&daemon, &client, "Other desktop").await;
    let bot = daemon.create(&client).await;
    let other_bot = daemon.create(&client).await;
    let chat = Chat {
        daemon: &daemon,
        client: &client,
        token: &token,
        bot: bot_id(&bot),
    };
    let mut events = chat.events(0).await;
    let mut other_events = Chat {
        token: &second,
        ..chat
    }
    .events(0)
    .await;
    let mut reply = chat.send("Set up a credential for reports.").await;
    let mut proposed = login();
    proposed["persistence"] = json!("ephemeral");
    provider
        .next()
        .await
        .tools(&[
            ("capture", TOOL, proposed.clone()),
            ("concurrent", TOOL, proposed),
        ])
        .await;
    let pending = request(&mut events, "pending").await;
    assert_eq!(pending["persistence"], "ephemeral");
    assert_eq!(request(&mut other_events, "pending").await, pending);
    assert_eq!(
        pending["fields"],
        json!([
            {"name":"username","label":"Email","secret":false},
            {"name":"password","label":"Password","secret":true}
        ])
    );
    let id = &pending["id"];
    let preview = client
        .post(format!("{}/credential-requests/host-bindings", daemon.url))
        .bearer_auth(&token)
        .json(&["API.Example.Test."])
        .send()
        .await
        .unwrap();
    assert_eq!(
        settings_json(preview, StatusCode::OK).await,
        json!(["api.example.test"])
    );
    let body = capture(SECRETS[0], &["API.Example.Test."]);
    assert_eq!(
        chat.resolve(id, SETTINGS_TOKEN, body.clone())
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        Chat {
            bot: bot_id(&other_bot),
            ..chat
        }
        .resolve(id, &token, body.clone())
        .await
        .status(),
        StatusCode::CONFLICT
    );
    let status = chat.resolve(id, &token, capture(SECRETS[0], &[])).await;
    assert_eq!(
        settings_json(status, StatusCode::BAD_REQUEST).await["code"],
        "vault_hosts_required"
    );
    let mut bad_binding = body.clone();
    bad_binding["persistence"] = json!("ephemeral");
    bad_binding["allowedHosts"] = json!(["*.com"]);
    let rejected = chat.resolve(id, &token, bad_binding).await;
    let problem = settings_json(rejected, StatusCode::BAD_REQUEST).await;
    assert_eq!(problem["code"], "vault_host_invalid");
    assert_eq!(problem["field"], "allowedHosts");
    let mut missing = body.clone();
    missing["fields"]
        .as_object_mut()
        .unwrap()
        .remove("password");
    let rejected = chat.resolve(id, &token, missing).await;
    let problem = settings_json(rejected, StatusCode::BAD_REQUEST).await;
    assert_eq!(problem["code"], "vault_field_required");
    assert_eq!(problem["field"], "fields.password");
    assert!(problem.get("output").is_none());
    assert_eq!(chat.vault().await, json!([]));
    let (left, right) = tokio::join!(
        chat.resolve(id, &token, body),
        chat.resolve(id, &second, capture(SECRETS[1], &["API.Example.Test."]))
    );
    let mut statuses = [left.status(), right.status()];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::ACCEPTED, StatusCode::CONFLICT]);
    assert_secret_free(&left.bytes().await.unwrap());
    assert_secret_free(&right.bytes().await.unwrap());
    let terminal = request(&mut events, "fulfilled").await;
    assert_eq!(terminal["id"], *id);
    assert_eq!(request(&mut other_events, "fulfilled").await, terminal);
    assert!(!terminal.to_string().contains("analyst"));
    let entries = chat.vault().await;
    assert_eq!(entries.as_array().unwrap().len(), 1);
    let saved = &entries[0];
    let call = provider.next().await;
    let expected = json!({"handle":saved["handle"],"persistence":"vault",
        "allowed_hosts":["api.example.test"],"fields":{"username":"analyst"}});
    let winner = if tool_output(&call.body, "capture").get("handle").is_some() {
        "capture"
    } else {
        "concurrent"
    };
    let loser = if winner == "capture" {
        "concurrent"
    } else {
        "capture"
    };
    assert_eq!(tool_output(&call.body, winner), expected);
    assert_eq!(
        tool_output(&call.body, loser)["code"],
        "credential_request_pending"
    );

    // The next model call can select this credential, but cannot change its saved hosts.
    call.tools(&[("select", TOOL, login())]).await;
    let select = request(&mut events, "pending").await;
    let selection =
        json!({"decision":"select","handle":saved["handle"],"revision":saved["revision"]});
    let mut bad_revision = selection.clone();
    bad_revision["revision"] = json!(0);
    assert_eq!(
        chat.resolve(&select["id"], &token, bad_revision)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let mut wrong = selection.clone();
    wrong["handle"] = json!("vault:missing");
    assert_eq!(
        chat.resolve(&select["id"], &token, wrong).await.status(),
        StatusCode::NOT_FOUND
    );
    let mut widened = selection.clone();
    widened["allowedHosts"] = json!(["unrelated.example"]);
    let rejected = chat.resolve(&select["id"], &token, widened).await;
    assert_eq!(
        settings_json(rejected, StatusCode::UNPROCESSABLE_ENTITY).await,
        json!({"code": "request_invalid", "message": "expected a valid JSON request body"})
    );
    assert_eq!(
        chat.resolve(&select["id"], &token, selection)
            .await
            .status(),
        StatusCode::ACCEPTED
    );
    let fulfilled = request(&mut events, "fulfilled").await;
    assert_eq!(fulfilled["id"], select["id"]);
    assert_eq!(
        fulfilled["fulfillment"],
        json!({"persistence":"vault","name":saved["name"]})
    );
    let followup = provider.next().await;
    assert_eq!(tool_output(&followup.body, "select"), expected);
    let mut needs_totp = login();
    needs_totp["fields"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"totp_secret","label":"TOTP secret"}));
    followup.tools(&[("needs_totp", TOOL, needs_totp)]).await;
    let needs_totp = request(&mut events, "pending").await;
    let rejected = chat
        .resolve(
            &needs_totp["id"],
            &token,
            json!({
                "decision":"select","handle":saved["handle"],"revision":saved["revision"],
            }),
        )
        .await;
    let problem = settings_json(rejected, StatusCode::BAD_REQUEST).await;
    assert_eq!(problem["code"], "credential_request_selection_incompatible");
    assert_eq!(problem["field"], "handle");
    assert_eq!(
        chat.resolve(&needs_totp["id"], &token, json!({"decision":"decline"}))
            .await
            .status(),
        StatusCode::ACCEPTED
    );
    chat_reply(
        provider.next().await,
        &mut reply,
        "Credential selected. Additional capture declined.",
    )
    .await;
    assert_eq!(chat.vault().await, entries);
    let operator = http_client();
    let before_restart = daemon.snapshot(&operator, chat.bot).await;
    let fulfilled_item = timeline_items(&before_restart)
        .iter()
        .find(|item| item["kind"] == "credential_request" && item["credentialRequest"]["id"] == *id)
        .expect("the fulfilled Credential Request is in the Timeline");
    assert_eq!(fulfilled_item["credentialRequest"], terminal);
    assert_eq!(fulfilled_item["settled"], true);
    assert_secret_free(fulfilled_item.to_string().as_bytes());
    daemon.stop().await;

    let daemon = start(&db, &provider).await;
    let restored = daemon.snapshot(&operator, bot_id(&bot)).await;
    assert!(
        timeline_items(&restored).contains(fulfilled_item),
        "the same Credential Request and position survive a restart"
    );
    assert_eq!(
        Chat {
            daemon: &daemon,
            client: &client,
            token: &token,
            bot: bot_id(&bot)
        }
        .vault()
        .await,
        entries
    );
    daemon.stop().await;
}

#[tokio::test]
async fn credential_requests_refuse_invalid_prompts_and_open_a_fresh_request_after_restart() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let daemon = start(&db, &provider).await;
    let client = unauthenticated_client();
    let token = pair(&daemon, &client, "Capture desktop").await;
    let bot = daemon.create(&client).await;
    let chat = Chat {
        daemon: &daemon,
        client: &client,
        token: &token,
        bot: bot_id(&bot),
    };
    let mut events = chat.events(0).await;
    let mut reply = chat.send("Check the credential prompt.").await;
    let variants = [
        ("url", "url", json!("http://accounts.example.test")),
        ("hosts", "allowed_hosts", json!(["*.com"])),
        (
            "https_private",
            "allowed_hosts",
            json!(["https://127.0.0.1:8443"]),
        ),
        (
            "https_mapped",
            "allowed_hosts",
            json!(["https://[::ffff:192.168.0.1]"]),
        ),
        ("label", "label", json!("字".repeat(121))),
        ("reason", "reason", json!("x".repeat(401))),
        ("suggested", "suggested_name", json!("x".repeat(121))),
        (
            "placeholder",
            "fields",
            json!([{"name":"password","label":"Password","placeholder":"x".repeat(121)}]),
        ),
        (
            "field_name",
            "fields",
            json!([{"name":"Password!","label":"Password"}]),
        ),
        (
            "field_count",
            "fields",
            json!(
                (0..9)
                    .map(|n| json!({"name":format!("field_{n}"),"label":"Field"}))
                    .collect::<Vec<_>>()
            ),
        ),
        (
            "classification",
            "fields",
            json!([{"name":"password","label":"Password","secret":false}]),
        ),
    ];
    let calls: Vec<_> = variants
        .into_iter()
        .map(|(id, field, value)| {
            let mut input = login();
            input[field] = value;
            (id, TOOL, input)
        })
        .collect();
    provider.next().await.tools(&calls).await;
    let call = provider.next().await;
    for (id, code) in [
        ("url", "invalid_credential_request_url"),
        ("hosts", "invalid_vault_host"),
        ("https_private", "invalid_vault_host"),
        ("https_mapped", "invalid_vault_host"),
        ("label", "invalid_credential_request_text"),
        ("reason", "invalid_credential_request_text"),
        ("suggested", "invalid_credential_request_text"),
        ("placeholder", "invalid_credential_request_field_text"),
        ("field_name", "invalid_credential_request_field"),
        ("field_count", "invalid_credential_request_field_count"),
        ("classification", "invalid_credential_request_visibility"),
    ] {
        assert_eq!(tool_output(&call.body, id)["code"], code, "{id}");
    }
    let mut invalid_kind = login();
    invalid_kind["kind"] = json!("invalid");
    call.tools(&[("kind", TOOL, invalid_kind)]).await;
    let call = provider.next().await;
    assert!(tool_text(&call.body, "kind").contains("arguments"));
    assert_eq!(chat.vault().await, json!([]));
    let mut custom = login();
    custom["kind"] = json!("custom");
    custom["fields"] = json!([{"name":"username","label":"Custom value","secret":false}]);
    call.tools(&[("decline", TOOL, custom)]).await;
    let pending = request(&mut events, "pending").await;
    assert_eq!(pending["fields"][0]["secret"], true);
    assert_eq!(
        chat.resolve(&pending["id"], &token, json!({"decision":"decline"}))
            .await
            .status(),
        StatusCode::ACCEPTED
    );
    let declined = request(&mut events, "declined").await;
    assert_eq!(declined["id"], pending["id"]);
    let call = provider.next().await;
    assert_eq!(tool_output(&call.body, "decline")["status"], "declined");
    call.tools(&[("repeat", TOOL, login())]).await;
    let call = provider.next().await;
    assert_eq!(
        tool_output(&call.body, "repeat")["code"],
        "credential_request_declined_this_turn"
    );
    chat_reply(call, &mut reply, "Nothing saved.").await;
    let mut ephemeral = login();
    ephemeral["persistence"] = json!("ephemeral");
    let _reply = chat.send("Try again in a new turn.").await;
    provider
        .next()
        .await
        .tools(&[("restart", TOOL, ephemeral.clone())])
        .await;
    let original = request(&mut events, "pending").await;
    let cursor = events.cursor.unwrap();
    daemon.stop().await;

    let daemon = start(&db, &provider).await;
    let chat = Chat {
        daemon: &daemon,
        client: &client,
        token: &token,
        bot: bot_id(&bot),
    };
    let mut events = chat.events(cursor).await;
    assert_eq!(request(&mut events, "stale").await["id"], original["id"]);
    assert_eq!(chat.pending().await, json!([]));
    assert_eq!(
        chat.resolve(
            &original["id"],
            &token,
            capture(SECRETS[0], &["api.example.test"])
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    let mut fresh_reply = chat.send("Request a fresh one-time login.").await;
    provider
        .next()
        .await
        .tools(&[("fresh", TOOL, ephemeral)])
        .await;
    let fresh = request(&mut events, "pending").await;
    assert_ne!(fresh["id"], original["id"]);
    assert_eq!(fresh["persistence"], "ephemeral");
    assert_eq!(fresh["reason"], original["reason"]);
    assert_eq!(fresh["fields"], original["fields"]);
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = format!("http://{}", socket.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let app = axum::Router::new().fallback(|headers: axum::http::HeaderMap| async move {
            if headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                == Some(SECRETS[0])
            {
                StatusCode::OK
            } else {
                StatusCode::UNAUTHORIZED
            }
        });
        axum::serve(socket, app).await.unwrap();
    });
    let mut input = capture(SECRETS[0], &[&host]);
    input["persistence"] = json!("ephemeral");
    assert_eq!(
        chat.resolve(&fresh["id"], &token, input).await.status(),
        StatusCode::ACCEPTED
    );
    let fulfilled = request(&mut events, "fulfilled").await;
    assert_eq!(fulfilled["id"], fresh["id"]);
    assert_eq!(fulfilled["fulfillment"], json!({"persistence":"ephemeral"}));
    let resumed = provider.next().await;
    let output = tool_output(&resumed.body, "fresh");
    let handle = output["handle"].as_str().unwrap();
    assert!(!fulfilled.to_string().contains(handle));
    let read_reports = json!({
        "method":"GET", "url":host, "credentials":[handle],
        "headers":{"Authorization":format!("{{{{secret:{handle}.password}}}}")}
    });
    resumed
        .tools(&[("use-fresh", "http_request", read_reports.clone())])
        .await;
    let used = provider.next().await;
    assert_eq!(tool_output(&used.body, "use-fresh")["status"], 200);
    chat_reply(
        used,
        &mut fresh_reply,
        "Reports fetched using the fresh login.",
    )
    .await;

    let mut later = chat
        .send("Check whether the one-time login is still available.")
        .await;
    provider
        .next()
        .await
        .tools(&[("later", "http_request", read_reports)])
        .await;
    let expired = provider.next().await;
    assert_eq!(
        tool_output(&expired.body, "later")["code"],
        "ephemeral_credential_unavailable"
    );
    chat_reply(expired, &mut later, "The one-time login has expired.").await;
    upstream.abort();
    assert_eq!(chat.vault().await, json!([]));
    daemon.stop().await;
}

#[tokio::test]
async fn credential_requests_stale_when_the_user_stops_the_owning_subagent() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let daemon = start(&db, &provider).await;
    let client = unauthenticated_client();
    let token = pair(&daemon, &client, "Capture desktop").await;
    let second = pair(&daemon, &client, "Other desktop").await;
    let bot = daemon.create(&client).await;
    let chat = Chat {
        daemon: &daemon,
        client: &client,
        token: &token,
        bot: bot_id(&bot),
    };
    let mut events = chat.events(0).await;
    let other_chat = Chat {
        token: &second,
        ..chat
    };
    let mut other_sync = other_chat.sync().await;
    let mut setup = chat.send("Delegate the credential setup.").await;
    provider
        .next()
        .await
        .tools(&[(
            "setup",
            "task",
            json!({"description":"Reports setup", "prompt":"Request the Reports credential."}),
        )])
        .await;
    let first = provider.next().await;
    let second = provider.next().await;
    let (root, child) = if first.last_message()["role"] == "tool" {
        (first, second)
    } else {
        (second, first)
    };
    let agent = root.started_agent().to_owned();
    let child = load_native(&mut provider, child, TOOL).await;
    child.tools(&[("capture", TOOL, login())]).await;
    let pending = request(&mut events, "pending").await;
    assert_eq!(request(&mut other_sync, "pending").await, pending);
    chat_reply(root, &mut setup, "Reports setup is underway.").await;
    let cancellation = "Stop the Reports setup.";
    let _reply = chat.send(cancellation).await;
    provider
        .next()
        .await
        .tools(&[(
            "stop",
            "stop_work",
            json!({"agent":agent,"evidence":cancellation}),
        )])
        .await;
    let stale = request(&mut events, "stale").await;
    assert_eq!(stale["id"], pending["id"]);
    assert_eq!(request(&mut other_sync, "stale").await, stale);
    assert_eq!(other_chat.pending().await, json!([]));
    assert_eq!(
        chat.resolve(
            &pending["id"],
            &token,
            capture(SECRETS[0], &["api.example.test"])
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(chat.vault().await, json!([]));
    daemon.stop().await;
}

#[tokio::test]
async fn credential_requests_refuse_unattended_read_only_runs_and_notify_the_paired_desktop() {
    use super::scheduled_tasks::wait_for_failures;

    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let daemon = start(&db, &provider).await;
    let client = unauthenticated_client();
    let token = pair(&daemon, &client, "Credential desktop").await;
    let bot = daemon.create(&client).await;
    let chat = Chat {
        daemon: &daemon,
        client: &client,
        token: &token,
        bot: bot_id(&bot),
    };
    let instructions = "Create a read-only webhook task for the reports.";
    let (mut setup_reply, call, plan) = chat_tool(
        &daemon,
        &client,
        chat.bot,
        &mut provider,
        instructions,
        json!({
            "action":"create", "name":"Reports", "instructions":"Check the reports.",
            "trigger":{"kind":"webhook"}, "permissionMode":"read_only", "evidence":instructions,
        }),
    )
    .await;
    let task = plan["plan"]["id"].as_str().unwrap();
    chat_reply(call, &mut setup_reply, "The webhook is ready.").await;
    let webhook: Value = client
        .get(chat.url(&format!("/scheduled-tasks/{task}/webhook")))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut alerts = ReplyStream::new(
        client
            .get(format!("{}/conversations/events", daemon.url))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap(),
    );
    while alerts.next().await.unwrap().0 != "caught_up" {}
    let snapshot = daemon.snapshot(&client, chat.bot).await;
    let triggered = client
        .post(format!(
            "{}{}",
            daemon.url,
            webhook["path"].as_str().unwrap()
        ))
        .bearer_auth(webhook["token"].as_str().unwrap())
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(triggered.status(), StatusCode::ACCEPTED);
    let call = provider.next().await;
    let call = unavailable(&mut provider, call, TOOL).await;
    call.tools(&[("unattended", TOOL, login())]).await;
    let notification = alerts.until("device_notification").await;
    assert_eq!(notification["kind"], "actionable_failure");
    assert_eq!(notification["destination"], "scheduled_tasks");
    assert!(notification.get("toolId").is_none());
    let failures = wait_for_failures(&daemon, &client, chat.bot, 1).await;
    assert_eq!(failures[0]["task"], task);
    assert_eq!(
        failures[0]["problem"]["code"],
        "tool_credential_request_needs_conversation"
    );
    assert_eq!(failures[0]["settingsShortcut"], "credentials");
    assert_eq!(
        daemon.snapshot(&client, chat.bot).await["items"],
        snapshot["items"]
    );
    assert_eq!(
        transcript(&daemon.read(&client, chat.bot).await),
        [
            ("user", instructions),
            ("assistant", "The webhook is ready."),
        ]
    );
    assert_eq!(chat.vault().await, json!([]));
    daemon.stop().await;
}
