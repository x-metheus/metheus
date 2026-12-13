//! Loaded into the selected revision's Conversation harness by capture.py.
use std::{fs, path::PathBuf, time::Instant};

use serde_json::{Value, json};
use tokio::time::{Duration, sleep, timeout};

use super::webhooks::Webhook;
use super::{
    Client, DEADLINE, Daemon, Provider, ReplyStream, bot_id, chat_reply, chat_tool, http_client,
    scheduled_result, scheduled_tasks_list, tool_definition,
};

async fn prepare(
    case: &Value,
    daemon: &Daemon,
    client: &Client,
    bot: &str,
    provider: &mut Provider,
) -> Option<Webhook> {
    if let Some(pref) = case.get("preference") {
        let writer = daemon.create(client).await;
        let evidence = pref["evidence"].as_str().unwrap();
        let mut stream = ReplyStream::new(daemon.send(client, bot_id(&writer), evidence).await);
        provider
            .next()
            .await
            .tools(&[("save", "remember_user_memory", pref.clone())])
            .await;
        let next = provider.next().await;
        assert!(next.last_message().to_string().contains("Saved UserMemory"));
        chat_reply(next, &mut stream, "Saved.").await;
    }
    case.get("webhook")?;
    let prompt = case["prompt"].as_str().unwrap();
    let (mut stream, call, saved) = chat_tool(
        daemon,
        client,
        bot,
        provider,
        prompt,
        json!({
            "action":"create", "name":"Build check", "instructions":prompt,
            "trigger":{"kind":"webhook"}, "reportingMode":"new_findings",
            "permissionMode":"read_only", "evidence":prompt
        }),
    )
    .await;
    chat_reply(call, &mut stream, "Saved.").await;
    Some(Webhook::from_plan(daemon, client, bot, &saved["plan"]).await)
}

async fn respond(provider: &mut Provider, case: &Value) -> Vec<usize> {
    let mut deferred = Vec::new();
    let mut call = provider.next().await;
    if case["inject_server_error"] == true {
        call.server_error().await;
        call = provider.next().await;
        assert!(
            call.last_message()["content"]
                .as_str()
                .unwrap()
                .contains(case["prompt"].as_str().unwrap())
        );
    }
    if let Some(saved) = case["preference"]["value"].as_str() {
        assert!(call.body["messages"][0].to_string().contains(saved));
    }
    for (i, step) in case["steps"].as_array().unwrap().iter().enumerate() {
        let tool = step["tool"].as_str().unwrap();
        if tool_definition(&call, tool).is_none() {
            assert!(tool_definition(&call, "tool_search").is_some());
            let id = format!("load_{tool}");
            call.tools(&[(&id, "tool_search", json!({"query":tool,"source":"builtin"}))])
                .await;
            call = provider.next().await;
            let result = call.last_message();
            assert_eq!(result["tool_call_id"], id);
            let loaded: Value = serde_json::from_str(result["content"].as_str().unwrap()).unwrap();
            assert_eq!(loaded["status"], "loaded", "{loaded}");
            assert_eq!(loaded["target"], tool);
            deferred.push(i);
        }
        assert!(tool_definition(&call, tool).is_some());
        let id = format!("step_{i}");
        call.tools(&[(&id, tool, step["args"].clone())]).await;
        call = provider.next().await;
        let result = call.last_message();
        assert_eq!(result["tool_call_id"], id);
        let content = result["content"].as_str().unwrap();
        if let Some(error) = step["reject"].as_str() {
            assert!(content.contains(error), "{content}");
        } else if tool == "card_components" {
            let schemas: Value = serde_json::from_str(content).unwrap();
            for component in step["args"]["components"].as_array().unwrap() {
                assert!(schemas["components"][component.as_str().unwrap()].is_object());
            }
        }
    }
    let text = case["reply"].as_str().unwrap();
    if !text.is_empty() {
        call.text(text).await;
    }
    call.finish().await;
    deferred
}

#[tokio::test]
async fn replay() {
    let dir = PathBuf::from(std::env::var_os("METHEUS_CONVERSATION_CAPTURE_DIR").unwrap());
    let mut provider = Provider::start().await;
    // ProviderCapture writes each request before handing it to the script.
    let capture = dir.join("scheduled_tasks-baseline-replay.jsonl");
    let offset = || fs::metadata(&capture).unwrap().len();
    let client = http_client();
    let scenarios: Vec<Value> = serde_json::from_str(include_str!("scenarios.json")).unwrap();
    let mut results = Vec::new();
    for case in scenarios {
        let directory = tempfile::tempdir().unwrap();
        let db = directory
            .path()
            .join("conversation/.metheus/metheus.sqlite3");
        let daemon = Daemon::start(&db, &provider).await;
        let bot = daemon.create(&client).await;
        let id = bot_id(&bot);
        let webhook = prepare(&case, &daemon, &client, id, &mut provider).await;
        let start = offset();
        let mut stream;
        let clock;
        if let Some(hook) = &webhook {
            stream = daemon.events(&client, id, 0).await;
            clock = Instant::now();
            hook.accept(&daemon, &client, &case["webhook"]).await;
        } else {
            clock = Instant::now();
            stream = ReplyStream::new(
                daemon
                    .send(&client, id, case["prompt"].as_str().unwrap())
                    .await,
            );
        }
        let deferred = respond(&mut provider, &case).await;
        let committed = if webhook.is_none() {
            stream.until("committed").await
        } else if case["cards"] != json!([]) {
            scheduled_result(&mut stream).await
        } else {
            timeout(DEADLINE, async {
                loop {
                    let list = scheduled_tasks_list(&daemon, &client, id).await;
                    if list["plans"][0]["running"] == false {
                        assert_eq!(list["failures"], json!([]));
                        break;
                    }
                    sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("quiet Run settled");
            Value::Null
        };
        let elapsed_us = clock.elapsed().as_micros();
        if committed.is_null() {
            let history = daemon.read(&client, id).await;
            assert_eq!(
                history["messages"].as_array().unwrap().len(),
                2,
                "only setup chat"
            );
        } else if webhook.is_none() {
            assert_eq!(committed["text"], case["reply"]);
        }
        let cards: Vec<_> = committed["cards"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|card| &card["kind"])
            .collect();
        assert_eq!(json!(cards), case["cards"], "{}", case["id"]);
        daemon.stop().await;
        results.push(json!({"id": case["id"], "start": start, "end": offset(),
            "elapsed_us": elapsed_us, "published": !committed.is_null(), "cards": cards,
            "deferred": deferred}));
    }
    fs::write(
        dir.join("observations.json"),
        serde_json::to_vec(&results).unwrap(),
    )
    .unwrap();
}
