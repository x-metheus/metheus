use super::{Daemon, Provider, ReplyStream, bot_id, http_client};
use serde_json::{Value, json};

pub(super) fn action_message(
    surface: &Value,
    component: &str,
    name: &str,
    context: Value,
    mut metadata: Value,
) -> Value {
    metadata["revision"] = json!(1);
    json!({"version":"1.0", "action": {
        "surfaceId": surface, "sourceComponentId": component, "name": name, "context": context,
        "timestamp":"2027-01-02T03:04:05Z", "metadata":{"extensions":{"metheus":metadata}}
    }})
}

#[tokio::test]
async fn bot_cards_follow_the_committed_reply_across_history_views() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let daemon = Daemon::start_with_model(&db, &provider, super::FULL_CONTEXT_MODEL).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut stream = ReplyStream::new(daemon.send(&client, id, "Show the build summary.").await);
    let call = provider.next().await;
    let call =
        super::tool_discovery_search::load_native(&mut provider, call, "card_components").await;
    let call = super::tool_discovery_search::load_native(&mut provider, call, "show_card").await;
    let loaded = call.body["tools"].to_string();
    let tools = call.body["tools"].as_array().unwrap();
    let tool = |name| tools.iter().find(|tool| tool["function"]["name"] == name);
    assert!(tool("card_components").is_some());
    let properties = &tool("show_card").unwrap()["function"]["parameters"]["properties"];
    assert!(
        properties["responses"]["description"]
            .as_str()
            .unwrap()
            .contains("fieldIds")
    );
    let component = &properties["components"]["items"]["properties"];
    let names = component["component"]["enum"].as_array().unwrap();
    assert_eq!(names.len(), 20);
    for name in [
        "Chart",
        "Progress",
        "Table",
        "Tabs",
        "Icon",
        "Image",
        "List",
        "Button",
        "TextField",
        "CheckBox",
        "ChoicePicker",
        "Slider",
        "DateTimeInput",
    ] {
        assert!(names.contains(&json!(name)));
    }
    assert_eq!(component["properties"]["type"], "object");
    call.tools(&[(
        "reference",
        "card_components",
        json!({"components": ["Divider", "Icon", "TextField", "List", "Chart", "Progress", "Button"]}),
    )])
    .await;
    let call = provider.next().await;
    assert_eq!(call.body["tools"].to_string(), loaded);
    let reference = call.last_message()["content"].as_str().unwrap();
    for expected in [
        "axis",
        "vertical",
        "example",
        "paired with a Text component",
        "writable data binding",
        "fieldIds",
        "same record",
        "@checks",
        "componentId",
        "/emails",
        "points",
        "period",
        "unit",
        "max",
    ] {
        assert!(reference.contains(expected), "{reference}");
    }

    let vectors: Vec<Value> =
        serde_json::from_str(include_str!("../fixtures/bot-cards.json")).unwrap();
    let mut calls: Vec<_> = vectors
        .iter()
        .filter(|vector| vector["interactive"] != true)
        .map(|vector| {
            (
                vector["name"].as_str().unwrap(),
                "show_card",
                vector["card"].clone(),
            )
        })
        .collect();
    calls.push((
        "question",
        "ask_question",
        json!({"questions": [{"id": "build", "prompt": "Inspect the build?", "kind": "single", "options": [{"id": "inspect", "label": "Inspect"}]}]}),
    ));
    let interactive = vectors
        .iter()
        .find(|vector| vector["name"] == "response buttons")
        .unwrap();
    calls.push((
        "second_interactive",
        "show_card",
        interactive["card"].clone(),
    ));
    call.tools(&calls).await;
    let call = tokio::select! {
        call = provider.next() => call,
        event = stream.next() => panic!("expected the card tool results before settlement, got {event:?}"),
    };
    assert!(call.chat_messages().iter().any(|message| {
        message["tool_call_id"] == "second_interactive"
            && message["content"]
                .as_str()
                .unwrap()
                .contains("Bot Card staged")
    }));
    for vector in vectors
        .iter()
        .filter(|vector| vector["interactive"] != true)
    {
        let result = call
            .chat_messages()
            .iter()
            .find(|message| message["tool_call_id"] == vector["name"])
            .unwrap();
        let result = result["content"].as_str().unwrap();
        let expected = vector["error"].as_str().unwrap_or("Bot Card staged");
        assert!(result.contains(expected), "{}: {result}", vector["name"]);
        if vector["name"] == "invalid property" {
            for expected in ["vertical", "badge", "destructive"] {
                assert!(result.contains(expected), "{result}");
            }
        }
    }
    // Tool activity can push the user's message onto an older timeline page.
    let mut page = daemon.snapshot(&client, id).await;
    let mut messages = Vec::new();
    loop {
        let items = super::timeline_items(&page);
        messages.extend(
            items
                .iter()
                .filter(|item| item["kind"] == "message")
                .map(|item| item["message"].clone()),
        );
        if page["hasEarlier"] == false {
            break;
        }
        let before = super::timeline_position(&items[0]);
        page = client
            .get(format!(
                "{}/bots/{id}/timeline?before={before}&limit=30",
                daemon.url
            ))
            .bearer_auth(super::SETTINGS_TOKEN)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
    }
    assert_eq!(
        messages.len(),
        1,
        "only the user message should be committed"
    );
    assert_eq!(messages[0]["role"], "user");
    assert!(messages[0]["cards"].is_null());
    call.finish().await;
    let committed = stream.expect("committed").await;
    assert_eq!(committed["text"], "");
    let cards = committed["cards"].as_array().unwrap();
    let summaries: Vec<_> = vectors
        .iter()
        .filter(|vector| vector.get("error").is_none() && vector["interactive"] != true)
        .map(|vector| &vector["card"]["summary"])
        .collect();
    let (action, cards) = cards
        .split_last()
        .expect("the reply has an interactive Bot Card");
    assert_eq!(action["summary"], interactive["card"]["summary"]);
    let (question, bot_cards) = cards.split_last().expect("the reply has a Bot Question");
    assert_eq!(
        bot_cards
            .iter()
            .map(|card| &card["summary"])
            .collect::<Vec<_>>(),
        summaries,
        "Bot Cards should follow fixture order"
    );
    assert_eq!(question["kind"], "question");
    assert_eq!(question["question"]["prompt"], "Inspect the build?");
    let snapshot = daemon.snapshot(&client, id).await;
    let item = snapshot["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["message"]["id"] == committed["id"])
        .unwrap();
    assert_eq!(
        item["cardStates"],
        json!([{"cardId": question["id"], "outcome": "pending"},
               {"cardId": action["id"], "groupId": "channel", "outcome": "pending"}])
    );
    let link_only = bot_cards
        .iter()
        .find(|card| card["summary"] == "Build documentation")
        .unwrap();
    let card = &bot_cards[0];
    assert_eq!(card["kind"], "bot_card");
    assert_eq!(card["catalogVersion"], 1);
    assert_eq!(card["revision"], 1);
    assert_eq!(card["summary"], "Build summary");
    let surface = &card["messages"][0]["createSurface"];
    assert_eq!(card["messages"][0]["version"], "1.0");
    assert_eq!(surface["catalogId"], "https://metheus.app/bot-card/v1");
    assert_eq!(surface["surfaceId"], card["id"]);
    assert_eq!(surface["sendDataModel"], false);
    assert!(
        surface["components"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["component"] == "Badge"
                && entry["@catalogId"] == "https://metheus.app/bot-card/extensions/v1")
    );
    assert_eq!(
        surface["components"][0],
        json!({"id": "root", "component": "Card", "child": "body"})
    );
    assert_eq!(surface["dataModel"], vectors[0]["card"]["data"]);
    assert_eq!(
        client
            .post(format!("{}/bots/{id}/card-responses", daemon.url))
            .json(&json!({
                "requestId": uuid::Uuid::new_v4(),
                "card": {"messageId": committed["id"], "cardId": link_only["id"]},
                "action": action_message(&link_only["id"], "root", "unavailable", json!({}), json!({})),
            }))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::NOT_FOUND,
    );

    let mut later = ReplyStream::new(daemon.send(&client, id, "Thanks.").await);
    super::chat_reply(provider.next().await, &mut later, "You're welcome.").await;
    let snapshot = daemon.read(&client, id).await;
    let historical = snapshot["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["id"] == committed["id"])
        .unwrap();
    assert_eq!(*historical, super::committed_message(&committed));
    let mut bot_events = daemon.events(&client, id, 0).await;
    while let Some((event, body)) = bot_events.next().await {
        if event == "committed" {
            assert_eq!(body, committed);
            break;
        }
    }
    daemon.stop().await;
}

#[tokio::test]
async fn renderer_errors_are_diagnostics_only() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("renderer/.metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let mut command = Daemon::command(&db, &provider);
    command
        .arg("--file-logs")
        .env("METHEUS_AGENT_MODEL", super::FULL_CONTEXT_MODEL)
        .env("OPENAI_API_KEY", super::BOOTSTRAP_KEY);
    let daemon = Daemon::launch(command).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut stream = ReplyStream::new(daemon.send(&client, id, "Show a card.").await);
    provider
        .next()
        .await
        .tools(&[("card", "show_card", text_card("Example"))])
        .await;
    provider.next().await.finish().await;
    let committed = stream.expect("committed").await;
    let before = daemon.snapshot(&client, id).await;
    let mut report: Value =
        serde_json::from_str(include_str!("../fixtures/bot-card-error.json")).unwrap();
    report["error"]["surfaceId"] = committed["cards"][0]["id"].clone();
    let send = |body: &Value| {
        client
            .post(format!("{}/bots/{id}/card-errors", daemon.url))
            .json(body)
            .send()
    };
    for key in ["message", "code", "dataModel", "action"] {
        let mut invalid = report.clone();
        invalid["error"][key] = json!("a private local draft");
        let response = send(&invalid).await.unwrap();
        assert!(response.status().is_client_error());
        assert!(
            !response
                .text()
                .await
                .unwrap()
                .contains("a private local draft")
        );
    }
    assert_eq!(
        send(&report).await.unwrap().status(),
        reqwest::StatusCode::NO_CONTENT
    );
    let after = daemon.snapshot(&client, id).await;
    assert_eq!(after["items"], before["items"]);
    assert_eq!(after["work"], before["work"]);
    daemon.stop().await;
    assert!(provider.calls.try_recv().is_err());
    let logs =
        std::fs::read_to_string(super::daemon_home(&db).join("logs/agent-daemon.log")).unwrap();
    assert!(logs.contains("bot_card_render_failed"));
    assert!(!logs.contains("a private local draft"));
}

#[tokio::test]
async fn staged_surface_is_atomic_and_replays_after_restart() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("surface/.metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let client = http_client();
    let daemon = Daemon::start_with_model(&db, &provider, super::FULL_CONTEXT_MODEL).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut stream = ReplyStream::new(daemon.send(&client, id, "Show the build.").await);
    let input = json!({
        "summary":"Build summary", "data":{"build":{"name":"Old","status":"Passing"}},
        "components":[
            {"component":"Column","id":"root","properties":{"children":["title","state"]}},
            {"component":"Text","id":"title","properties":{"text":"Draft"}}
        ],
        "updates":[
            {"components":[
                {"component":"Text","id":"title","properties":{"text":{"@call":"formatString","args":{"value":"Build ${/build/name}"}}}},
                {"component":"Badge","id":"state","properties":{"label":{"@path":"/build/status"},
                    "@accessibility":{"label":"Build status","description":{"@path":"/build/name"},"live":"polite","hidden":false}}}
            ]},
            {"path":"/build/name","value":"Atlas"},
            {"path":"/build/status","value":"Ready"}
        ]
    });
    let mut invalid = input.clone();
    invalid["updates"][2]["path"] = json!("/missing/status");
    let mut invalid_live = input.clone();
    invalid_live["updates"][0]["components"][1]["properties"]["@accessibility"]["live"] =
        json!(true);
    let mut invalid_hidden = input.clone();
    invalid_hidden["updates"][0]["components"][1]["properties"]["@accessibility"]["hidden"] =
        json!({"@call":"formatString","args":{"value":"no"}});
    let mut null_label = input.clone();
    null_label["updates"][0]["components"][1]["properties"]["@accessibility"]["label"] =
        Value::Null;
    provider
        .next()
        .await
        .tools(&[
            ("bad", "show_card", invalid),
            ("bad_live", "show_card", invalid_live),
            ("bad_hidden", "show_card", invalid_hidden),
            ("null_label", "show_card", null_label),
            ("good", "show_card", input),
        ])
        .await;
    let call = provider.next().await;
    expect_tool_result(&call, "bad", "existing parent");
    expect_tool_result(&call, "bad_live", "/@accessibility/live");
    expect_tool_result(&call, "bad_hidden", "@accessibility.hidden");
    expect_tool_result(&call, "null_label", "attributes cannot be null");
    expect_tool_result(&call, "good", "staged");
    call.finish().await;
    let committed = stream.expect("committed").await;
    assert_eq!(committed["cards"].as_array().unwrap().len(), 1);
    let card = &committed["cards"][0];
    let mut expected: Value =
        serde_json::from_str(include_str!("../fixtures/bot-card-surface.json")).unwrap();
    for message in expected.as_array_mut().unwrap() {
        for payload in message
            .as_object_mut()
            .unwrap()
            .values_mut()
            .filter(|v| v.is_object())
        {
            payload["surfaceId"] = card["id"].clone();
        }
    }
    assert_eq!(card["messages"], expected);
    assert_eq!(card["revision"], 1);
    daemon.stop().await;
    let daemon = Daemon::start_with_model(&db, &provider, super::FULL_CONTEXT_MODEL).await;
    let snapshot = daemon.snapshot(&client, id).await;
    assert_eq!(
        message_item(&snapshot, &committed)["message"]["cards"],
        committed["cards"]
    );
    daemon.stop().await;
}

#[tokio::test]
async fn startup_skips_pending_old_catalog_cards_and_replays_stored_responses() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("upgrade/.metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let client = http_client();
    let daemon = Daemon::start_with_model(&db, &provider, super::FULL_CONTEXT_MODEL).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let vectors: Vec<Value> =
        serde_json::from_str(include_str!("../fixtures/bot-cards.json")).unwrap();
    let fixture = vectors
        .iter()
        .find(|vector| vector["name"] == "templated item action")
        .unwrap();
    let tool_call = [("card", "show_card", fixture["card"].clone())];

    let mut stream = ReplyStream::new(daemon.send(&client, id, "Show the inbox.").await);
    provider.next().await.tools(&tool_call).await;
    provider.next().await.finish().await;
    let answered = stream.expect("committed").await;
    daemon.stop().await;

    // Resolve the list item and its bindings from the committed card after a restart.
    let daemon = Daemon::start_with_model(&db, &provider, super::FULL_CONTEXT_MODEL).await;
    let recovered = daemon.snapshot(&client, id).await;
    assert_eq!(
        message_item(&recovered, &answered)["message"]["cards"],
        answered["cards"]
    );
    let mut events = daemon.events(&client, id, cursor(&recovered)).await;
    let submit = |daemon: &Daemon, message: &Value| {
        client
            .post(format!("{}/bots/{id}/card-responses", daemon.url))
            .bearer_auth(super::SETTINGS_TOKEN)
            .json(&json!({
                "requestId": uuid::Uuid::new_v4(),
                "card": {"messageId": message["id"], "cardId": message["cards"][0]["id"]},
                "action": action_message(&message["cards"][0]["id"], "archive", "archive", fixture["submission"]["botAuthored"]["context"].clone(), json!({
                    "itemKey": "msg-2", "values": fixture["submission"]["action"]["values"]
                })),
            }))
    };
    let admitted = submit(&daemon, &answered).send().await.unwrap();
    assert_eq!(admitted.status(), reqwest::StatusCode::ACCEPTED);
    let admitted: Value = admitted.json().await.unwrap();
    let response = &admitted["cardResponse"];
    assert_eq!(
        response["enteredValues"],
        fixture["submission"]["enteredValues"]
    );
    assert_eq!(
        response["botAuthored"],
        fixture["submission"]["botAuthored"]
    );
    assert_eq!(
        response["selection"],
        json!({"componentId": "archive", "groupId": "archive", "itemKey": "msg-2"})
    );
    provider.next().await.tools(&tool_call).await;
    provider.next().await.finish().await;
    let pending = events.until("committed").await;
    let repeated = submit(&daemon, &answered).send().await.unwrap();
    assert_eq!(repeated.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(
        repeated.json::<Value>().await.unwrap()["code"],
        "card_closed"
    );

    let before_restart = daemon.snapshot(&client, id).await;
    let pending_item = message_item(&before_restart, &pending);
    assert_eq!(pending_item["settled"], false);
    assert_eq!(pending_item["cardStates"][0]["outcome"], "pending");
    daemon.stop().await;

    // Simulate cards written before a catalog upgrade, keeping the shipped version.
    let connection = rusqlite::Connection::open(&db).unwrap();
    for message in [&answered, &pending] {
        let updated = connection
            .execute(
                "UPDATE message_cards SET cards = json_set(cards, '$[0].catalogVersion', 0)
             WHERE message_id = ?1",
                [message["id"].as_i64().unwrap()],
            )
            .unwrap();
        assert_eq!(updated, 1);
    }
    // The older catalog's action need not be recognizable to replay an existing answer.
    connection
        .execute(
            "UPDATE message_cards SET cards = json_set(cards, '$[0].messages[0].createSurface.components',
                json('[{\"id\":\"root\",\"component\":\"OldButton\"}]'))
             WHERE message_id = ?1",
            [answered["id"].as_i64().unwrap()],
        )
        .unwrap();
    drop(connection);

    let daemon = Daemon::start_with_model(&db, &provider, super::FULL_CONTEXT_MODEL).await;
    let snapshot = daemon.snapshot(&client, id).await;
    let skipped = message_item(&snapshot, &pending);
    assert_eq!(skipped["position"], pending_item["position"]);
    assert_eq!(skipped["message"]["cards"][0]["catalogVersion"], 0);
    assert_eq!(skipped["settled"], true);
    assert_eq!(
        skipped["cardStates"],
        json!([{ "cardId": pending["cards"][0]["id"], "groupId": "archive", "outcome": "skipped" }])
    );
    let mut events = daemon.events(&client, id, cursor(&before_restart)).await;
    assert_eq!(events.until("item").await, *skipped);
    let closed = submit(&daemon, &pending).send().await.unwrap();
    assert_eq!(closed.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(closed.json::<Value>().await.unwrap()["code"], "card_closed");

    let answered_item = message_item(&snapshot, &answered);
    assert_eq!(answered_item["message"]["cards"][0]["catalogVersion"], 0);
    assert_eq!(answered_item["cardStates"][0]["outcome"], *response);
    assert_eq!(
        message_item(&snapshot, &admitted)["message"]["cardResponse"],
        *response
    );
    // A page before the response message still carries the response on the Bot Card.
    let before = super::timeline_position(message_item(&snapshot, &admitted));
    let page: Value = client
        .get(format!(
            "{}/bots/{id}/timeline?before={before}&limit=30",
            daemon.url
        ))
        .bearer_auth(super::SETTINGS_TOKEN)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(message_item(&page, &answered), answered_item);
    daemon.stop().await;
}

fn cursor(snapshot: &Value) -> i64 {
    snapshot["cursor"].as_str().unwrap().parse().unwrap()
}

pub(super) fn message_item<'a>(page: &'a Value, message: &Value) -> &'a Value {
    super::timeline_items(page)
        .iter()
        .find(|item| item["message"]["id"] == message["id"])
        .unwrap()
}

fn text_card(text: &str) -> Value {
    json!({"components": [{"id": "root", "component": "Text", "properties": {"text": text}}], "data": {}, "summary": "Fixture"})
}

pub(super) fn decisions() -> Value {
    fixture("independent actions")
}

pub(super) fn fixture(name: &str) -> Value {
    let vectors: Vec<Value> =
        serde_json::from_str(include_str!("../fixtures/bot-cards.json")).unwrap();
    vectors.iter().find(|v| v["name"] == name).unwrap()["card"].clone()
}

#[tokio::test]
async fn response_scopes_reject_cross_form_bindings_and_ambiguous_fields_before_staging() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let db = directory.path().join("scopes/.metheus/metheus.sqlite3");
    let daemon = Daemon::start_with_model(&db, &provider, super::FULL_CONTEXT_MODEL).await;
    let bot = daemon.create(&client).await;
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, bot_id(&bot), "Edit the project.")
            .await,
    );
    let form = fixture("independent forms");
    let mut cases = Vec::new();
    for (key, path, value) in [
        (
            "nested",
            "/components/2/properties/action/event/context",
            json!({"copy":[{"@path":"/project/description"}]}),
        ),
        (
            "ancestor",
            "/components/2/properties/action/event/context",
            json!({"all":{"@path":"/project"}}),
        ),
        (
            "message",
            "/components/2/properties/action/event/userMessage",
            json!({"@path":"/project/description"}),
        ),
        (
            "gate",
            "/components/2/properties/@checks/0/condition/args/value",
            json!({"@path":"/project/description"}),
        ),
        (
            "interpolated",
            "/components/1/properties/label",
            json!({"@call":"formatString","args":{"value":"Name ${/project/description}"}}),
        ),
        (
            "shared",
            "/responses/0/fieldIds",
            json!(["name", "description"]),
        ),
        ("unknown", "/responses/0/fieldIds", json!(["nameLabel"])),
        (
            "duplicate",
            "/responses/0/fieldIds",
            json!(["name", "name"]),
        ),
        ("missing", "/responses/0/fieldIds", json!([])),
    ] {
        let mut invalid = form.clone();
        *invalid.pointer_mut(path).unwrap() = value;
        cases.push((key, "show_card", invalid));
    }
    let mut field = form.clone();
    field["components"][1]["properties"]["@checks"] =
        form["components"][5]["properties"]["@checks"].clone();
    cases.push(("feedback", "show_card", field));
    let mut row = fixture("templated item action");
    row["responses"][1]["fieldIds"] = json!(["note"]);
    cases.push(("row", "show_card", row));
    provider.next().await.tools(&cases).await;
    let call = provider.next().await;
    for (key, _, _) in cases {
        expect_tool_result(&call, key, "fieldIds");
    }
    call.text("Please specify the project.").await;
    let reply = stream.until("committed").await;
    assert!(reply.get("cards").is_none());
    daemon.stop().await;
}

#[tokio::test]
async fn bot_card_response_rules_are_validated_before_staging() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let db = directory.path().join("rules/.metheus/metheus.sqlite3");
    let daemon = Daemon::start_with_model(&db, &provider, super::FULL_CONTEXT_MODEL).await;
    let bot = daemon.create(&client).await;
    let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&bot), "Deploy?").await);
    let mut repeat = decisions();
    repeat["responses"][2]["blocking"] = json!(true);
    let mut conflict = decisions();
    conflict["responses"][0]["blocking"] = json!(false);
    let mut local = decisions();
    local["components"][1]["properties"]["action"] =
        json!({"functionCall":{"@call":"openUrl","args":{"url":"https://example.com"}}});
    let mut missing = decisions();
    missing["responses"].as_array_mut().unwrap().pop();
    provider
        .next()
        .await
        .tools(&[
            ("repeat", "show_card", repeat),
            ("conflict", "show_card", conflict),
            ("local", "show_card", local),
            ("missing", "show_card", missing),
            ("valid", "show_card", decisions()),
        ])
        .await;
    let call = provider.next().await;
    expect_tool_result(&call, "repeat", "repeatable");
    expect_tool_result(&call, "conflict", "agree");
    expect_tool_result(&call, "local", "event");
    expect_tool_result(&call, "missing", "refresh");
    expect_tool_result(&call, "valid", "Bot Card staged");
    call.finish().await;
    let reply = stream.expect("committed").await;
    assert_eq!(reply["cards"].as_array().unwrap().len(), 1);
    assert_eq!(reply["cards"][0]["responses"], decisions()["responses"]);
    daemon.stop().await;
}

#[tokio::test]
async fn bot_card_limits_apply_before_the_reply_commits() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let db = directory.path().join("limits/.metheus/metheus.sqlite3");
    let daemon = Daemon::start_with_model(&db, &provider, super::FULL_CONTEXT_MODEL).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);

    let depth = |count: usize| {
        let mut parts =
            vec![json!({"id": "root", "component": "Card", "properties": {"child": "node1"}})];
        for i in 1..count - 1 {
            parts.push(json!({"id": format!("node{i}"), "component": "Card", "properties": {"child": format!("node{}", i + 1)}}));
        }
        parts.push(
            json!({"id": format!("node{}", count - 1), "component": "Divider", "properties": {}}),
        );
        json!({"components": parts, "data": {}, "summary": format!("Depth {count}")})
    };
    let components = |count: usize| {
        let children: Vec<_> = (1..count).map(|index| format!("node{index}")).collect();
        let mut parts = vec![
            json!({"id": "root", "component": "Column", "properties": {"children": children}}),
        ];
        parts.extend(
            children
                .iter()
                .map(|child| json!({"id": child, "component": "Divider", "properties": {}})),
        );
        json!({"components": parts, "data": {}, "summary": format!("Components {count}")})
    };
    let data_depth = |count: usize| {
        let mut card = text_card("Nested data");
        card["data"] = (0..count).fold(json!("value"), |data, _| json!({"nested": data}));
        card["summary"] = json!(format!("Data depth {count}"));
        card
    };
    let list = |items: usize, padding: usize| {
        let children = ["list"]
            .into_iter()
            .chain(std::iter::repeat_n("padding", padding))
            .collect::<Vec<_>>();
        let row = ["cell"; 18];
        let mut components = vec![
            json!({"id": "root", "component": "Column", "properties": {"children": children}}),
            json!({"id": "list", "component": "List", "properties": {"children": {"componentId": "row", "path": "/items"}}}),
            json!({"id": "row", "component": "Row", "properties": {"children": row}}),
            json!({"id": "cell", "component": "Divider", "properties": {}}),
        ];
        if padding > 0 {
            components.push(json!({"id": "padding", "component": "Divider", "properties": {}}));
        }
        json!({"components": components, "data": {"items": vec![0; items]}, "summary": format!("List {items} {padding}")})
    };
    let mut stream = ReplyStream::new(daemon.send(&client, id, "Try the structural limits.").await);
    provider
        .next()
        .await
        .tools(&[
            ("depth_ok", "show_card", depth(50)),
            ("depth_over", "show_card", depth(51)),
            ("count_ok", "show_card", components(200)),
            ("count_over", "show_card", components(201)),
            ("data_ok", "show_card", data_depth(8)),
            ("data_over", "show_card", data_depth(9)),
            ("list_ok", "show_card", list(100, 0)),
            ("list_over", "show_card", list(101, 0)),
            ("instances_ok", "show_card", list(100, 98)),
            ("instances_over", "show_card", list(100, 99)),
        ])
        .await;
    let call = provider.next().await;
    for (id, expected) in [
        ("depth_over", "nesting limit of 50"),
        ("count_over", "200 components"),
        ("data_over", "at most 8 levels"),
        ("list_over", "at most 100 items"),
        ("instances_over", "at most 2000 component instances"),
    ] {
        expect_tool_result(&call, id, expected);
    }
    call.finish().await;
    let committed = stream.expect("committed").await;
    assert_eq!(
        committed["cards"]
            .as_array()
            .unwrap()
            .iter()
            .map(|card| card["summary"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "Depth 50",
            "Components 200",
            "Data depth 8",
            "List 100 0",
            "List 100 98"
        ]
    );

    let surface = "00000000-0000-0000-0000-000000000000";
    let data = json!({"largeNumber": 1e20});
    let overhead = json!({"kind": "bot_card", "id": surface, "catalogVersion": 1, "revision": 1, "summary": "Fixture", "messages": [
        {"version": "1.0", "createSurface": {"surfaceId": surface, "catalogId": "https://metheus.app/bot-card/v1", "sendDataModel": false,
            "components": [{"id": "root", "component": "Text", "text": ""}], "dataModel": data}}
    ]}).to_string().len();
    let at_limit = 64 * 1024 - overhead;
    let sized_card = |size| {
        let mut card = text_card(&"x".repeat(size));
        card["data"] = data.clone();
        card
    };
    let mut stream = ReplyStream::new(daemon.send(&client, id, "Try the byte limits.").await);
    provider
        .next()
        .await
        .tools(&[
            ("over", "show_card", sized_card(at_limit + 1)),
            ("one", "show_card", sized_card(at_limit)),
            ("two", "show_card", sized_card(at_limit)),
            ("three", "show_card", sized_card(at_limit)),
            ("reply_over", "show_card", sized_card(at_limit - 4)),
            ("reply_ok", "show_card", sized_card(at_limit - 5)),
        ])
        .await;
    let call = provider.next().await;
    expect_tool_result(&call, "over", "64 KiB");
    expect_tool_result(&call, "reply_over", "256 KiB");
    call.finish().await;
    let committed = stream.expect("committed").await;
    assert_eq!(committed["cards"].as_array().unwrap().len(), 4);
    assert_eq!(committed["cards"][0].to_string().len(), 64 * 1024);
    assert_eq!(committed["cards"].to_string().len(), 256 * 1024);
    daemon.stop().await;
}

pub(super) fn expect_tool_result(call: &super::ProviderCall, id: &str, expected: &str) {
    let result = call
        .chat_messages()
        .iter()
        .find(|message| message["tool_call_id"] == id)
        .unwrap_or_else(|| panic!("missing tool result for {id}"));
    let result = result["content"].as_str().unwrap();
    assert!(result.contains(expected), "{id}: {result}");
}

#[tokio::test]
async fn bot_cards_from_a_failed_or_interrupted_reply_do_not_commit() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let db = directory
        .path()
        .join("interrupted/.metheus/metheus.sqlite3");
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut stream = ReplyStream::new(daemon.send(&client, id, "Try to show a card.").await);
    provider
        .next()
        .await
        .tools(&[("stage", "show_card", text_card("Failed"))])
        .await;
    let call = provider.next().await;
    expect_tool_result(&call, "stage", "staged");
    call.exhaust_retries(&mut provider).await;
    assert_eq!(
        stream.expect("error").await["code"],
        "turn_provider_unavailable"
    );
    assert!(stream.next().await.is_none());

    let _interrupted = ReplyStream::new(daemon.send(&client, id, "Try again.").await);
    provider
        .next()
        .await
        .tools(&[
            ("stage", "show_card", text_card("Interrupted")),
            (
                "one",
                "ask_question",
                json!({"questions":[{"id":"name", "kind":"text", "prompt":"Name?"}]}),
            ),
            (
                "two",
                "ask_question",
                json!({"questions":[{"id":"note", "kind":"text", "prompt":"Note?"}]}),
            ),
        ])
        .await;
    let call = provider.next().await;
    expect_tool_result(&call, "stage", "staged");
    expect_tool_result(&call, "one", "cardId");
    expect_tool_result(&call, "two", "cardId");
    daemon.stop().await;
    drop(call);

    let daemon = Daemon::start(&db, &provider).await;
    let snapshot = daemon.read(&client, id).await;
    assert_eq!(
        super::transcript(&snapshot),
        [("user", "Try to show a card."), ("user", "Try again.")]
    );
    daemon.stop().await;
}
