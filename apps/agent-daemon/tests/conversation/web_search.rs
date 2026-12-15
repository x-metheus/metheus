use metheus_protocol::{PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER};
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};

use super::host_tools::{approval, latest_result, pair, review, set_permissions};
use super::scheduled_tasks::{discovery::search, tool_definition};
use super::{
    BOOTSTRAP_KEY, Daemon, MODEL, Provider, ReplyStream, SETTINGS_TOKEN, bot_id, chat_reply,
    http_client, unauthenticated_client,
};

const SAVED_BRAVE: &str = "private-brave-sqlite-key";
const SAVED_TAVILY: &str = "private-tavily-sqlite-key";
const ENV_BRAVE: &str = "private-brave-environment-key";
const ENV_TAVILY: &str = "private-tavily-environment-key";

pub(super) async fn configured(db: &std::path::Path, provider: &Provider) -> Daemon {
    let mut command = Daemon::command(db, provider);
    command
        .env("BRAVE_API_KEY", ENV_BRAVE)
        .env_remove("TAVILY_API_KEY")
        .env("METHEUS_AGENT_MODEL", MODEL)
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY);
    Daemon::launch(command).await
}

#[tokio::test]
async fn web_search_settings_are_authenticated_atomic_and_durable() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("search/.metheus/metheus.sqlite3");
    let provider = Provider::start().await;
    let command = || {
        let mut command = Daemon::command(&db, &provider);
        command
            .env("BRAVE_API_KEY", ENV_BRAVE)
            .env("TAVILY_API_KEY", ENV_TAVILY);
        command
    };
    let daemon = Daemon::launch(command()).await;
    let client = unauthenticated_client();
    let url = format!("{}/settings/web-search", daemon.url);
    let environment = json!({
        "defaultProvider": "brave", "source": "environment",
        "brave": {"hasApiKey": true, "source": "environment"},
        "tavily": {"hasApiKey": true, "source": "environment"},
    });
    for method in [Method::GET, Method::PUT] {
        let response = client
            .request(method, &url)
            .json(&json!({"braveApiKey": SAVED_BRAVE}))
            .send()
            .await
            .unwrap();
        assert_eq!(
            read(response, StatusCode::UNAUTHORIZED).await["code"],
            "device_pairing_required"
        );
    }
    assert_eq!(get(&daemon, &client).await, environment);
    let paired = pair(&daemon, &client, "Web Search Settings").await;
    let response = client
        .get(&url)
        .bearer_auth(paired)
        .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
        .send()
        .await
        .unwrap();
    assert_eq!(read(response, StatusCode::OK).await, environment);

    let status = put(
        &daemon,
        &client,
        json!({
            "braveApiKey": SAVED_BRAVE,
            "tavilyApiKey": SAVED_TAVILY,
            "defaultProvider": "tavily",
        }),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        status,
        json!({
            "defaultProvider": "tavily", "source": "saved",
            "brave": {"hasApiKey": true, "source": "saved"},
            "tavily": {"hasApiKey": true, "source": "saved"},
        })
    );
    for key in [
        format!("{SAVED_TAVILY}\n"),
        format!("{SAVED_TAVILY} "),
        format!("{SAVED_TAVILY}é"),
    ] {
        let error = put(
            &daemon,
            &client,
            json!({"braveApiKey": null, "tavilyApiKey": key}),
            StatusCode::BAD_REQUEST,
        )
        .await;
        assert_eq!(error["code"], "web_search_api_key_invalid");
        assert_eq!(error["field"], "tavilyApiKey");
        assert!(error.get("output").is_none());
    }
    let error = put(
        &daemon,
        &client,
        json!({"braveApiKey": "bad key", "tavilyApiKey": "also bad"}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(error["code"], "web_search_api_key_invalid");
    assert_eq!(error["field"], "braveApiKey");
    let error = put(
        &daemon,
        &client,
        json!({"defaultProvider": "tavily", "tavilyApiKey": null}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(error["code"], "web_search_default_provider_unconfigured");
    assert_eq!(error["field"], "defaultProvider");
    assert_eq!(get(&daemon, &client).await, status);

    let saved_brave = put(
        &daemon,
        &client,
        json!({"tavilyApiKey": ""}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        saved_brave,
        json!({
            "defaultProvider": "brave", "source": "saved",
            "brave": {"hasApiKey": true, "source": "saved"},
            "tavily": {"hasApiKey": false, "source": null},
        })
    );
    daemon.stop().await;

    let daemon = Daemon::launch(command()).await;
    assert_eq!(get(&daemon, &client).await, saved_brave);
    assert_eq!(
        put(
            &daemon,
            &client,
            json!({"braveApiKey": null}),
            StatusCode::OK
        )
        .await,
        environment
    );
    daemon.stop().await;
}

#[tokio::test]
async fn an_existing_bot_turn_uses_live_web_search_settings() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("bot/.metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let mut command = Daemon::command(&db, &provider);
    command
        .env_remove("BRAVE_API_KEY")
        .env_remove("TAVILY_API_KEY")
        .env("METHEUS_AGENT_MODEL", MODEL)
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY);
    let daemon = Daemon::launch(command).await;
    let client = http_client();
    let unconfigured = json!({
        "defaultProvider": null, "source": null,
        "brave": {"hasApiKey": false, "source": null},
        "tavily": {"hasApiKey": false, "source": null},
    });
    assert_eq!(get(&daemon, &client).await, unconfigured);
    set_permissions(
        &daemon,
        json!({
            "mode": "run_all", "alwaysAsk": ["Ask before Web Search"], "allowWithoutAsking": []
        }),
    )
    .await;
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let mut events = daemon.events(&client, bot, 0).await;
    let mut reply = ReplyStream::new(
        daemon
            .send(&client, bot, "Find eclipse visibility maps.")
            .await,
    );

    let call = provider.next().await;
    assert!(tool_definition(&call, "web_search").is_none());
    let (call, result) = search(
        &mut provider,
        call,
        "before_setup",
        json!({"query":"web_search"}),
    )
    .await;
    assert_eq!(result["status"], "no_match");
    call.tools(&[(
        "unconfigured",
        "web_search",
        json!({"query":"eclipse maps"}),
    )])
    .await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("No Web search provider is configured"));

    put(
        &daemon,
        &client,
        json!({"tavilyApiKey": SAVED_TAVILY}),
        StatusCode::OK,
    )
    .await;
    let (call, result) = search(
        &mut provider,
        call,
        "discover",
        json!({"query":"web_search"}),
    )
    .await;
    assert_eq!(result["status"], "loaded");
    assert!(!call.body.to_string().contains(SAVED_TAVILY));
    let tool = tool_definition(&call, "web_search").unwrap();
    assert!(
        !tool["parameters"]["required"]
            .as_array()
            .unwrap()
            .contains(&json!("provider"))
    );
    call.tools(&[(
        "now-configured",
        "web_search",
        json!({"query":"eclipse maps", "purpose":"Checking eclipse visibility"}),
    )])
    .await;
    let proposal = review(
        &mut provider,
        r#"{"always_ask":"match","allow_without_asking":"no_match"}"#,
    )
    .await;
    assert_eq!(
        proposal["proposed_call"]["arguments"],
        json!({"query":"eclipse maps", "provider":"tavily"})
    );
    assert!(!proposal.to_string().contains(SAVED_TAVILY));
    let pending = approval(&mut events).await;
    assert_eq!(pending["status"], "pending");
    assert_eq!(pending["tool"], "web_search");
    assert_eq!(pending["reason"]["code"], "approval_always_ask");
    let approval_id = pending["id"].as_str().unwrap();
    let response = client
        .post(format!("{}/bots/{bot}/approvals/{approval_id}", daemon.url))
        .bearer_auth(SETTINGS_TOKEN)
        .json(&json!({"decision":"deny"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let call = provider.next().await;
    assert!(latest_result(&call).contains("denied or its approval expired"));

    assert_eq!(
        put(
            &daemon,
            &client,
            json!({"tavilyApiKey": null}),
            StatusCode::OK
        )
        .await,
        unconfigured
    );
    let (call, result) = search(
        &mut provider,
        call,
        "after_removal",
        json!({"query":"web_search"}),
    )
    .await;
    assert_eq!(result["status"], "no_match");
    assert!(tool_definition(&call, "web_search").is_none());
    call.tools(&[(
        "removed",
        "web_search",
        json!({"query":"eclipse maps", "provider":"tavily"}),
    )])
    .await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("The chosen Web search provider is not configured"));
    chat_reply(call, &mut reply, "Tavily is unavailable.").await;
    daemon.stop().await;
}

async fn get(daemon: &Daemon, client: &Client) -> Value {
    let response = client
        .get(format!("{}/settings/web-search", daemon.url))
        .bearer_auth(SETTINGS_TOKEN)
        .send()
        .await
        .unwrap();
    read(response, StatusCode::OK).await
}

async fn put(daemon: &Daemon, client: &Client, body: Value, expected: StatusCode) -> Value {
    let response = client
        .request(Method::PUT, format!("{}/settings/web-search", daemon.url))
        .bearer_auth(SETTINGS_TOKEN)
        .json(&body)
        .send()
        .await
        .unwrap();
    read(response, expected).await
}

async fn read(response: reqwest::Response, expected: StatusCode) -> Value {
    let status = response.status();
    assert_eq!(response.headers()["cache-control"], "no-store");
    let body = response.text().await.unwrap();
    for key in [SAVED_BRAVE, SAVED_TAVILY, ENV_BRAVE, ENV_TAVILY] {
        assert!(!body.contains(key), "Web Search settings echoed a key");
    }
    assert_eq!(status, expected, "{body}");
    serde_json::from_str(&body).unwrap()
}
