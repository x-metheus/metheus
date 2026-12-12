use super::tool_discovery_search::load_native;
use super::{Daemon, Provider, ProviderCall, ReplyStream, bot_id, http_client};
use serde_json::{Value, json};
use std::collections::BTreeSet;

fn keys(value: &Value) -> BTreeSet<&str> {
    value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect()
}

fn lookup_result(call: &ProviderCall) -> Value {
    serde_json::from_str(call.last_message()["content"].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn requested_examples_commit_through_the_advertised_reply_tools() {
    use super::scheduled_tasks::tool_definition;

    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let daemon = Daemon::start(&db, &provider).await;
    for (name, prompt) in [
        ("chart", "Show an example trend with a missing reading."),
        (
            "question",
            "Show an example notification question with a short introduction.",
        ),
        ("row", "Prototype a choice beside each build."),
        ("form", "Prototype a priority and notification form."),
    ] {
        let bot = daemon.create(&client).await;
        let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&bot), prompt).await);
        let call = provider.next().await;
        let call = load_native(&mut provider, call, "card_components").await;
        let lookup = tool_definition(&call, "card_components").unwrap();
        assert!(
            lookup["parameters"]["properties"]["example"]["enum"]
                .as_array()
                .unwrap()
                .contains(&json!(name))
        );
        call.tools(&[("lookup", "card_components", json!({"example": name}))])
            .await;
        let call = provider.next().await;
        let result = lookup_result(&call);
        assert_eq!(keys(&result), BTreeSet::from(["example"]));
        let example = &result["example"];
        let tool = example["tool"].as_str().unwrap();
        let args = &example["arguments"];
        let call = load_native(&mut provider, call, tool).await;
        assert!(tool_definition(&call, tool).is_some());
        call.tools(&[("example", tool, args.clone())]).await;
        let call = provider.next().await;
        let intro = "Choose where to receive alerts.";
        if name == "question" {
            call.text(intro).await;
        }
        call.finish().await;
        let reply = stream.until("committed").await;
        assert_eq!(reply["cards"].as_array().unwrap().len(), 1);
        let card = &reply["cards"][0];
        if name == "question" {
            assert_eq!(reply["text"], intro);
            assert_eq!(card["kind"], "question");
            assert_eq!(card["questions"][0]["kind"], "multiple");
            continue;
        }
        assert_eq!(reply["text"], "");
        let surface = &card["messages"][0]["createSurface"];
        let root = &surface["components"][0];
        assert_eq!(surface["dataModel"], args["data"]);
        match name {
            "chart" => {
                assert_eq!(root["component"], "Chart");
                let points = surface["dataModel"]["times"].as_array().unwrap();
                assert_eq!(points[0]["value"], 0);
                assert_eq!(points[1].get("value"), Some(&Value::Null));
            }
            "row" => {
                assert_eq!(root["rowKey"], "id");
                assert_eq!(root["rowActions"], json!(["inspect"]));
            }
            "form" => assert_eq!(root["children"], json!(["priority", "notify", "save"])),
            _ => unreachable!(),
        }
    }
    daemon.stop().await;
}

#[tokio::test]
async fn small_card_gets_only_the_requested_schemas_and_their_dependencies() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, bot_id(&bot), "Show a retry button.")
            .await,
    );
    let call = provider.next().await;
    let call = load_native(&mut provider, call, "show_card").await;
    let call = load_native(&mut provider, call, "card_components").await;
    let show_card = call.body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["function"]["name"] == "show_card")
        .unwrap();
    // Updates use the same component shape. Pay for the catalog overview only once.
    assert_eq!(
        show_card.to_string().matches("\"DateTimeInput\"").count(),
        1
    );
    call.tools(&[(
        "small",
        "card_components",
        json!({"components":["Text","Row","Button","Text"]}),
    )])
    .await;
    let call = provider.next().await;
    let result = lookup_result(&call);
    assert_eq!(
        keys(&result["components"]),
        BTreeSet::from(["Text", "Row", "Button"])
    );
    assert_eq!(
        keys(&result["$defs"]),
        BTreeSet::from([
            "AccessibilityAttributes",
            "Action",
            "Align",
            "Child",
            "ChildList",
            "ComponentId",
            "Checks",
            "CheckRule",
            "DataBinding",
            "DynamicBoolean",
            "DynamicString",
            "FixedString",
            "FunctionCall",
            "Justify",
            "Weight",
        ])
    );
    assert!(result.get("functionArguments").is_none());
    call.text("Done.").await;
    call.finish().await;
    stream.until("committed").await;
    daemon.stop().await;
}

#[tokio::test]
async fn bound_form_can_extend_a_lookup_without_repeating_visible_definitions() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let mut stream = ReplyStream::new(
        daemon
            .send(
                &client,
                bot_id(&bot),
                "Show a form with an inventory count.",
            )
            .await,
    );
    let call = provider.next().await;
    let mut call = load_native(&mut provider, call, "card_components").await;
    for (id, args, message) in [
        (
            "component",
            json!({"components":["Metric", "Unknown"]}),
            "Unknown Bot Card component 'Unknown'",
        ),
        (
            "function",
            json!({"functions":["numeric", "missing"]}),
            "Unknown Bot Card function 'missing'",
        ),
        ("empty", json!({}), "at least one"),
    ] {
        call.tools(&[(id, "card_components", args)]).await;
        call = provider.next().await;
        let error = call.last_message()["content"].as_str().unwrap();
        assert!(error.contains(message), "{error}");
    }
    let form = json!({"components":["TextField", "Metric"], "functions":["numeric"]});
    call.tools(&[("form", "card_components", form.clone())])
        .await;
    let call = provider.next().await;
    let result = lookup_result(&call);
    assert_eq!(
        keys(&result["components"]),
        BTreeSet::from(["TextField", "Metric"])
    );
    assert_eq!(
        keys(&result["$defs"]),
        BTreeSet::from([
            "AccessibilityAttributes",
            "Checks",
            "CheckRule",
            "DataBinding",
            "DynamicBoolean",
            "DynamicNumber",
            "DynamicString",
            "FieldString",
            "FunctionCall",
            "Metheus.DynamicString",
            "Metheus.FunctionCall",
            "Weight",
        ])
    );
    // Both catalogs define DynamicString, but only the default catalog permits
    // the @index shorthand without args. Follow each component's own references.
    for (label, required) in [
        (
            &result["components"]["TextField"]["allOf"][0]["properties"]["label"],
            json!(["@call"]),
        ),
        (
            &result["components"]["Metric"]["properties"]["label"],
            json!(["@call", "args"]),
        ),
    ] {
        let resolve = |value: &Value| {
            result
                .pointer(value["$ref"].as_str().unwrap().strip_prefix('#').unwrap())
                .unwrap()
        };
        let dynamic = resolve(label);
        let call = resolve(&dynamic["anyOf"][2]);
        assert_eq!(call["required"], required);
    }
    assert_eq!(
        keys(&result["functionArguments"]),
        BTreeSet::from(["numeric"])
    );
    assert_eq!(
        result["functionArguments"]["numeric"]["returnType"],
        "validationResult"
    );
    assert_eq!(
        result["components"]["TextField"]["examples"][0]["value"]["@path"],
        "/folder"
    );
    call.tools(&[(
        "more",
        "card_components",
        json!({"functions":["formatDate"]}),
    )])
    .await;
    let call = provider.next().await;
    let more = lookup_result(&call);
    assert_eq!(
        keys(&more["functionArguments"]),
        BTreeSet::from(["formatDate"])
    );
    assert_eq!(keys(&more["$defs"]), BTreeSet::from(["DynamicValue"]));
    call.tools(&[("again", "card_components", form)]).await;
    let call = provider.next().await;
    let repeated = lookup_result(&call);
    assert!(repeated.get("components").is_none());
    assert!(repeated.get("functionArguments").is_none());
    assert!(repeated.get("$defs").is_none());
    assert!(repeated.get("reuse").is_some());
    assert!(
        call.chat_messages()
            .iter()
            .any(|message| message["tool_call_id"] == "form"
                && message["content"].as_str().unwrap().contains("FieldString"))
    );
    call.text("Done.").await;
    call.finish().await;
    stream.until("committed").await;
    daemon.stop().await;
}
