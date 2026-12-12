use super::{Daemon, Provider, ReplyStream, bot_cards::expect_tool_result, bot_id, http_client};
use serde_json::{Value, json};

#[tokio::test]
async fn function_traffic_is_correlated_without_admitting_a_turn() {
    let provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let daemon = Daemon::start(
        &directory
            .path()
            .join("conversation/.metheus/metheus.sqlite3"),
        &provider,
    )
    .await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let before = daemon.read(&client, id).await;
    let url = format!("{}/bots/{id}/card-functions", daemon.url);
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../fixtures/card-function-traffic.json")).unwrap();
    for case in &cases {
        let response = client
            .post(&url)
            .json(&case["request"])
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        assert_eq!(response.json::<Value>().await.unwrap(), case["response"]);
    }
    for invalid in [
        json!({"@call":"@index", "args":{}}),
        json!({"@call":"remoteLookup", "args":[]}),
        json!({"@call":"remoteLookup", "catalogId":"unknown", "args":{}}),
    ] {
        let mut message = cases[0]["request"].clone();
        message["callAgentFunction"]["callFunction"] = invalid;
        let reply = client
            .post(&url)
            .json(&message)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(
            reply["agentFunctionResponse"]["functionCallId"],
            "call/α.01"
        );
        assert_eq!(
            reply["agentFunctionResponse"]["error"]["code"],
            "INVALID_FUNCTION_CALL"
        );
    }
    // Even a previously seen ID belongs to the other direction of the protocol.
    for result in [
        json!({"value":true}),
        json!({"error":{"code":"EXECUTION_ERROR", "message":"private"}}),
    ] {
        let mut response = result;
        response["functionCallId"] = json!("call/α.01");
        let rejected = client
            .post(&url)
            .json(&json!({"version":"1.0", "rendererFunctionResponse":response}))
            .send()
            .await
            .unwrap();
        assert!(rejected.status().is_client_error());
    }
    assert_eq!(daemon.read(&client, id).await, before);
    assert!(provider.calls.is_empty());
}

#[tokio::test]
async fn show_card_validates_registered_functions_before_publication() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let daemon = Daemon::start_with_model(
        &directory
            .path()
            .join("conversation/.metheus/metheus.sqlite3"),
        &provider,
        super::FULL_CONTEXT_MODEL,
    )
    .await;
    let bot = daemon.create(&client).await;
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, bot_id(&bot), "Show the results.")
            .await,
    );
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../fixtures/bot-card-functions.json")).unwrap();
    let tools: Vec<_> = cases
        .iter()
        .map(|case| {
            (
                case["name"].as_str().unwrap(),
                "show_card",
                case["card"].clone(),
            )
        })
        .collect();
    provider.next().await.tools(&tools).await;
    let response = provider.next().await;
    for case in &cases {
        expect_tool_result(
            &response,
            case["name"].as_str().unwrap(),
            case["error"].as_str().unwrap_or("Bot Card staged"),
        );
    }
    response.finish().await;
    let committed = stream.expect("committed").await;
    assert_eq!(
        committed["cards"].as_array().map_or(0, Vec::len),
        cases.iter().filter(|case| case["error"].is_null()).count()
    );
    let surface = &committed["cards"][0]["messages"][0]["createSurface"];
    let number = surface["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == "number")
        .unwrap();
    assert_eq!(number["text"]["catalogId"], surface["catalogId"]);
    assert_eq!(number["text"]["args"]["value"], json!({"@call":"@index"}));
}
