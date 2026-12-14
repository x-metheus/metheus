use super::provider_settings::retry_now_response;
use super::{
    Daemon, ObserverReplies, Provider, ProviderCall, ProviderState, ReplyStream, bot_id,
    captured_completion, chat_reply, http_client, provider_capture,
};
use axum::extract::State;
use axum::http::{HeaderMap, Uri};
use axum::response::Response;
use axum::routing::post;
use axum::{Json, Router};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

const DUTIES: &str = "Classify new color samples by their shade.";
const FIRST_REQUEST: &str = "Your ongoing job is to classify new color samples by their shade.";
const NUMBERING_REQUEST: &str = "From now on, number every sample.";

async fn propose_duties(call: ProviderCall, duties: &str, evidence: &str) {
    call.chunk(
        json!({"role": "assistant", "tool_calls": [{
            "index": 0,
            "id": "call_fixture_duties",
            "type": "function",
            "function": {
                "name": "set_bot_duties",
                "arguments": json!({"duties": duties, "evidence": evidence}).to_string()
            }
        }]}),
        None,
    )
    .await;
    call.chunk(json!({}), Some("tool_calls")).await;
    call.frame("[DONE]").await;
}

fn system_prompt(call: &ProviderCall) -> &str {
    call.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "system")
        .and_then(|message| message["content"][0]["text"].as_str())
        .expect("the provider receives the Bot's system prompt")
}

async fn decline_autonomous_plan(provider: &mut Provider, evidence: &str) {
    let call = provider.next().await;
    assert!(call.system_starts_with("Decide whether the exact saved instruction"));
    assert!(call.body["tools"].as_array().is_none_or(Vec::is_empty));
    let input: Value = serde_json::from_str(
        call.chat_messages()[0]["content"]
            .as_str()
            .expect("planner receives the saved instruction as text"),
    )
    .expect("parse the autonomous planning input");
    assert_eq!(input["saved_user_instruction"], evidence);
    call.text("null").await;
    call.finish().await;
}

async fn establish_duties(daemon: &Daemon, client: &Client, provider: &mut Provider, id: &str) {
    let mut reply = ReplyStream::new(daemon.send(client, id, FIRST_REQUEST).await);
    propose_duties(provider.next().await, DUTIES, FIRST_REQUEST).await;
    chat_reply(
        provider.next().await,
        &mut reply,
        "I will classify the samples.",
    )
    .await;
    decline_autonomous_plan(provider, FIRST_REQUEST).await;
}

#[tokio::test]
async fn a_named_bot_can_establish_duties_in_its_first_message() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(
        &directory
            .path()
            .join("conversation/.metheus/metheus.sqlite3"),
        &provider,
    )
    .await;
    let client = http_client();
    for (body, status) in [
        (json!({}), StatusCode::UNPROCESSABLE_ENTITY),
        (json!({"name": "  "}), StatusCode::BAD_REQUEST),
    ] {
        let response = client
            .post(format!("{}/bots", daemon.url))
            .json(&body)
            .send()
            .await
            .expect("submit a Bot name");
        assert_eq!(response.status(), status);
    }
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    assert_eq!(bot["name"], "Lumen");
    assert_eq!(bot["duties"], Value::Null);
    assert_eq!(
        daemon.read(&client, id).await,
        json!({"bot": bot, "messages": []})
    );

    let snapshot = daemon.snapshot(&client, id).await;
    let cursor = snapshot["cursor"].as_str().unwrap().parse().unwrap();
    let mut events = daemon.events(&client, id, cursor).await;
    let mut reply = ReplyStream::new(daemon.send(&client, id, FIRST_REQUEST).await);
    let submitted = events.until("item").await;
    assert!(events.cursor.is_some_and(|id| id > cursor));
    assert_eq!(submitted["kind"], "message");
    assert_eq!(submitted["message"]["role"], "user");
    assert_eq!(submitted["message"]["text"], FIRST_REQUEST);
    assert_eq!(submitted["work"]["status"], "queued");
    let call = provider.next().await;
    let call =
        super::tool_discovery_search::load_native(&mut provider, call, "set_bot_duties").await;
    propose_duties(call, DUTIES, FIRST_REQUEST).await;
    chat_reply(
        provider.next().await,
        &mut reply,
        "I will classify the samples.",
    )
    .await;
    decline_autonomous_plan(&mut provider, FIRST_REQUEST).await;
    let update = events.until("bot").await;
    assert_eq!(update["id"], id);
    assert_eq!(update["duties"], DUTIES);

    let conversation = daemon.snapshot(&client, id).await;
    assert_eq!(conversation["bot"], update);
    let submitted_item = super::timeline_items(&conversation)
        .iter()
        .find(|item| item["kind"] == "message" && item["message"] == submitted["message"])
        .expect("the Timeline includes the live user message");
    assert_eq!(submitted_item["position"], submitted["position"]);

    let mut reply = ReplyStream::new(daemon.send(&client, id, "Here is a sample: teal.").await);
    let call = provider.next().await;
    assert!(system_prompt(&call).contains(DUTIES));
    chat_reply(call, &mut reply, "Cool shade.").await;
}

#[tokio::test]
async fn revised_duties_survive_bot_rename_and_daemon_restart() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let daemon = Daemon::start(&db, &provider).await;
    let client = http_client();
    let avatar = json!({
        "style": "pixelbot", "seed": "draft-1", "palette": "mint",
        "colors": {"panel": "#152f38", "light": "#86efac", "rim": "#11634c", "accent": "#5edcce"},
        "variants": {"eyes": "block", "mouth": "grin", "cheeks": "dots"},
        "personality": "playful"
    });
    let bot = daemon
        .create_with(&client, json!({"name": "Lumen", "avatar": avatar}))
        .await;
    assert_eq!(bot["avatar"], avatar);
    let id = bot_id(&bot);
    let second = http_client();
    assert_eq!(daemon.read(&second, id).await["bot"], bot);
    let plain = daemon.create(&client).await;
    assert!(plain.get("avatar").is_none());
    assert_eq!(daemon.read(&second, bot_id(&plain)).await["bot"], plain);
    establish_duties(&daemon, &client, &mut provider, id).await;

    let text = "Change your ongoing job to ordering new sample labels alphabetically.";
    let revised = "Order new sample labels alphabetically.";
    let mut reply = ReplyStream::new(daemon.send(&client, id, text).await);
    let call = provider.next().await;
    assert!(system_prompt(&call).contains(DUTIES));
    propose_duties(call, revised, text).await;
    chat_reply(
        provider.next().await,
        &mut reply,
        "I will order the labels.",
    )
    .await;
    decline_autonomous_plan(&mut provider, text).await;
    let before = daemon.read(&client, id).await;
    assert_eq!(
        before["bot"],
        json!({"id": id, "name": "Lumen", "duties": revised, "allowAutonomousTaskCreation": true, "avatar": avatar})
    );

    let mut reply = ReplyStream::new(
        daemon
            .send(&client, id, "New labels: teal and amber.")
            .await,
    );
    let call = provider.next().await;
    assert!(system_prompt(&call).contains(revised));
    assert!(!system_prompt(&call).contains(DUTIES));
    chat_reply(call, &mut reply, "Amber, teal.").await;
    let before_rename = daemon.read(&client, id).await;
    let snapshot = daemon.snapshot(&second, id).await;
    let cursor = snapshot["cursor"].as_str().unwrap().parse().unwrap();
    let mut events = daemon.events(&second, id, cursor).await;

    let mut edited = before_rename["bot"].clone();
    let avatar = &mut edited["avatar"];
    avatar["colors"]["accent"] = json!("#dbeafe");
    avatar["variants"]["eyes"] = json!("arch");
    avatar["personality"] = json!("calm");
    let saved = client
        .patch(format!("{}/bots/{id}", daemon.url))
        .json(&json!({"avatar": avatar}))
        .send()
        .await
        .expect("edit only the avatar");
    assert_eq!(saved.status(), StatusCode::OK);
    assert_eq!(saved.json::<Value>().await.unwrap(), edited);
    assert_eq!(events.until("bot").await, edited);
    assert_eq!(daemon.read(&second, id).await["bot"], edited);

    let renamed = client
        .patch(format!("{}/bots/{id}", daemon.url))
        .json(&json!({"name": "  Prism  "}))
        .send()
        .await
        .expect("rename the Bot by ID");
    assert_eq!(renamed.status(), StatusCode::OK);
    let renamed: Value = renamed.json().await.expect("read renamed Bot profile");
    assert_eq!(
        renamed,
        json!({"id": id, "name": "Prism", "duties": revised, "allowAutonomousTaskCreation": true, "avatar": edited["avatar"]})
    );
    assert_eq!(events.until("bot").await, renamed);
    let expected = json!({"bot": renamed, "messages": before_rename["messages"]});
    assert_eq!(daemon.read(&client, id).await, expected);
    daemon.stop().await;

    let daemon = Daemon::start(&db, &provider).await;
    assert_eq!(daemon.read(&client, id).await, expected);
    assert_eq!(daemon.read(&second, id).await, expected);
    assert_eq!(daemon.read(&second, bot_id(&plain)).await["bot"], plain);
    let mut reply = ReplyStream::new(
        daemon
            .send(&client, id, "New labels: teal and cobalt.")
            .await,
    );
    let call = provider.next().await;
    assert!(system_prompt(&call).contains(revised));
    assert!(!system_prompt(&call).contains(DUTIES));
    chat_reply(call, &mut reply, "Cobalt, teal.").await;
    daemon.stop().await;
}

fn is_numbering_continuation(body: &Value) -> bool {
    let Some(messages) = body["messages"].as_array() else {
        return false;
    };
    let Some(last_user) = messages
        .iter()
        .rposition(|message| message["role"] == "user")
    else {
        return false;
    };
    messages[last_user]["content"] == NUMBERING_REQUEST
        && messages[last_user + 1..].iter().any(|message| {
            message["role"] == "tool" && message["content"].to_string().contains("completed reply")
        })
}

async fn duties_completion(
    state: State<ProviderState>,
    uri: Uri,
    headers: HeaderMap,
    body: Json<Value>,
) -> Response {
    let fail = is_numbering_continuation(&body);
    // Record the request before substituting the failure so capture runs keep the trace.
    let response = captured_completion(state, uri, headers, body.to_string().into()).await;
    if fail { retry_now_response() } else { response }
}

async fn start_provider_with_incomplete_duties_reply() -> Provider {
    let (turns, calls) = mpsc::channel(8);
    let app = Router::new()
        .route("/v1/chat/completions", post(duties_completion))
        .with_state(ProviderState {
            calls: turns,
            observers: ObserverReplies::Automatic,
            capture: provider_capture::ProviderCapture::open(),
        });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Provider { url, calls, server }
}

#[tokio::test]
async fn a_duties_change_requires_current_user_text_and_a_completed_reply() {
    let mut provider = start_provider_with_incomplete_duties_reply().await;
    let directory = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(
        &directory
            .path()
            .join("conversation/.metheus/metheus.sqlite3"),
        &provider,
    )
    .await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    establish_duties(&daemon, &client, &mut provider, id).await;

    let alternate_duties = "Number all future samples.";
    let mut reply = ReplyStream::new(
        client
            .post(format!("{}/bots/{id}/messages", daemon.url))
            .json(&json!({
                "text": "Summarize the attached note.",
                "attachments": [{
                    "type": "inline", "name": "note.txt", "mediaType": "text/plain",
                    "content": NUMBERING_REQUEST
                }]
            }))
            .send()
            .await
            .expect("send a note with a quoted instruction"),
    );
    let call = provider.next().await;
    assert_eq!(
        call.chat_messages().last().unwrap()["content"][1]["text"],
        NUMBERING_REQUEST
    );
    propose_duties(call, alternate_duties, NUMBERING_REQUEST).await;
    chat_reply(
        provider.next().await,
        &mut reply,
        "The note proposes numbering samples.",
    )
    .await;
    assert_eq!(daemon.read(&client, id).await["bot"]["duties"], DUTIES);

    let mut reply = ReplyStream::new(daemon.send(&client, id, NUMBERING_REQUEST).await);
    propose_duties(provider.next().await, alternate_duties, NUMBERING_REQUEST).await;
    // The provider fails the continuation and both retries before any deltas arrive.
    for _ in 0..3 {
        tokio::select! {
            biased;
            call = provider.next() => assert!(
                is_numbering_continuation(&call.body),
                "the continuation still carries the accepted Duties proposal"
            ),
            _ = reply.next() => panic!("incomplete reply ended before both retries"),
        }
    }
    tokio::select! {
        biased;
        _ = provider.next() => panic!("the continuation retried more than twice"),
        failure = reply.expect("error") => assert_eq!(failure["code"], "turn_provider_unavailable"),
    }
    let after = daemon.read(&client, id).await;
    assert_eq!(after["bot"]["duties"], DUTIES);
    assert_eq!(after["messages"][4]["text"], NUMBERING_REQUEST);
    assert_eq!(after["messages"].as_array().map(Vec::len), Some(5));
    daemon.stop().await;
}
