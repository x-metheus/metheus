use std::ffi::OsString;

use reqwest::Client;
use serde_json::json;
use tokio::time::timeout;

use super::{
    BOOTSTRAP_KEY, CHAT_PATH, DEADLINE, Daemon, MODEL, ObserverReplies, Provider, ProviderCall,
    ReplyStream, bot_id, chat_reply, http_client, put_settings, recall_status, transcript,
};

const CATALOG_ID: &str = "BUD-917-X";

#[tokio::test]
async fn an_oversized_active_turn_fails_before_dispatch() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let daemon = Daemon::start(
        &directory.path().join("daemon/data/metheus.sqlite3"),
        &provider,
    )
    .await;
    let bot = daemon.create(&client).await;
    let input = "active context ".repeat(2_000).trim_end().to_owned();
    let bot = bot_id(&bot);
    let response = daemon.send(&client, bot, &input).await;
    let mut stream = ReplyStream::new(response);
    tokio::select! {
        error = stream.expect("error") => assert_eq!(error["code"], "incomplete_context"),
        _ = provider.next() => panic!("an oversized active Turn must not reach the provider"),
    }
    let history = daemon.read(&client, bot).await;
    let source = &history["messages"][0]["id"];
    let mut follow_up = ReplyStream::new(daemon.send(&client, bot, "Hello").await);
    let chat = tokio::select! {
        call = provider.next() => call,
        error = follow_up.expect("error") => panic!("independent input was refused: {error}"),
    };
    chat.assert_messages(&[("user", "Hello")]);
    chat_reply(chat, &mut follow_up, "Hi").await;
    put_settings(
        &client,
        &daemon,
        json!({"provider": "openai", "model": "gpt-4.1-mini", "apiKey": BOOTSTRAP_KEY}),
        reqwest::StatusCode::OK,
    )
    .await;
    let retry = client
        .post(format!("{}/bots/{bot}/work/{source}/retry", daemon.url))
        .send()
        .await
        .unwrap();
    assert_eq!(retry.status(), reqwest::StatusCode::ACCEPTED);
    let call = provider.next().await;
    call.assert_request(CHAT_PATH, "gpt-4.1-mini", BOOTSTRAP_KEY);
    let messages = call.chat_messages();
    assert_eq!(
        messages
            .iter()
            .filter(|message| message["content"].as_str() == Some(input.as_str()))
            .count(),
        1
    );
    assert!(call.last_message()["content"].as_str() == Some(input.as_str()));
    call.text("Accepted after switching models").await;
    call.finish().await;
    daemon.stop().await;
}

fn system_prompt(call: &ProviderCall) -> &str {
    call.body["messages"][0]["content"][0]["text"]
        .as_str()
        .expect("Chat Completions system text block")
}

#[tokio::test]
async fn dense_tool_result_is_refused_without_replaying_a_completed_write() {
    use super::host_tools::{latest_result, start, tool};
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let (daemon, workspace) = start(directory.path(), &provider).await;
    std::fs::write(workspace.join("dense.txt"), "🫠".repeat(4_000)).unwrap();
    let client = http_client();
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, bot, "Write note.txt, then read dense.txt.")
            .await,
    );
    tool(
        provider.next().await,
        1,
        "write",
        json!({"path":"note.txt", "content":"saved"}),
    )
    .await;
    let chat = provider.next().await;
    assert!(latest_result(&chat).contains("note.txt"));
    tool(chat, 2, "read", json!({"path":"dense.txt"})).await;
    tokio::select! {
        error = stream.expect("error") => assert_eq!(error["code"], "incomplete_context"),
        _ = provider.next() => panic!("dense tool output must not reach the provider"),
    }
    assert_eq!(
        std::fs::read_to_string(workspace.join("note.txt")).unwrap(),
        "saved"
    );
    let history = daemon.read(&client, bot).await;
    let source = &history["messages"][0]["id"];
    let retry = client
        .post(format!("{}/bots/{bot}/work/{source}/retry", daemon.url))
        .send()
        .await
        .unwrap();
    assert_eq!(retry.status(), reqwest::StatusCode::CONFLICT);
    daemon.stop().await;
}

async fn observation_and_chat(provider: &mut Provider) -> (ProviderCall, ProviderCall) {
    let first = provider.next().await;
    let second = provider.next().await;
    assert_ne!(
        first.is_observation(),
        second.is_observation(),
        "expected one observer request and one chat request"
    );
    if first.is_observation() {
        (first, second)
    } else {
        (second, first)
    }
}

fn transcript_sent_to_observer(call: &ProviderCall) -> &str {
    let [prompt] = call.chat_messages() else {
        panic!("the observer receives one transcript prompt");
    };
    assert_eq!(prompt["role"], "user");
    assert!(call.body["tools"].as_array().is_none_or(Vec::is_empty));
    prompt["content"].as_str().unwrap()
}

async fn record_catalog(
    daemon: &Daemon,
    client: &Client,
    provider: &mut Provider,
    bot: &str,
    label: &str,
) -> String {
    let text = format!(
        "Original catalog label {label}. {}",
        "sample notes ".repeat(240)
    );
    let mut stream = ReplyStream::new(daemon.send(client, bot, &text).await);
    chat_reply(provider.next().await, &mut stream, "Catalog label saved").await;
    text
}

#[tokio::test]
async fn a_legacy_summary_keeps_its_coverage_after_upgrade() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("daemon/data/metheus.sqlite3");
    let client = http_client();
    let daemon = Daemon::start(&db, &provider).await;
    let created = daemon.create(&client).await;
    let bot = bot_id(&created);
    let mut stream = ReplyStream::new(daemon.send(&client, bot, "Notebook marker D-122").await);
    chat_reply(provider.next().await, &mut stream, "Notebook stored").await;
    let original = daemon.read(&client, bot).await;
    daemon.stop().await;
    {
        let fixture = rusqlite::Connection::open(&db).unwrap();
        let through = original["messages"][1]["id"].as_i64().unwrap();
        fixture
            .execute(
                "INSERT INTO observations SELECT id, ?1, 'Legacy notebook decision' FROM bots",
                [through],
            )
            .unwrap();
    }
    let daemon = Daemon::start(&db, &provider).await;
    let mut stream = ReplyStream::new(daemon.send(&client, bot, "Continue").await);
    let chat = provider.next().await;
    assert!(system_prompt(&chat).contains("Legacy notebook decision"));
    chat.assert_messages(&[("user", "Continue")]);
    chat_reply(chat, &mut stream, "Ready").await;
    let history = daemon.read(&client, bot).await;
    assert_eq!(history["messages"][0], original["messages"][0]);
    daemon.stop().await;
}

#[tokio::test]
async fn reflection_replaces_its_prefix_and_keeps_newer_observations() {
    let mut provider = Provider::start_with_observers(ObserverReplies::Scripted).await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("daemon/data/metheus.sqlite3");
    let client = http_client();
    let mut command = Daemon::command(&db, &provider);
    command
        .env("OMARCHY_AGENT_MODEL", MODEL)
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
        .env("OMARCHY_AGENT_OBSERVATION_MESSAGE_TOKENS", "250")
        .env("OMARCHY_AGENT_REFLECTION_OBSERVATION_TOKENS", "250");
    let daemon = Daemon::launch(command).await;
    let created = daemon.create(&client).await;
    let bot = bot_id(&created);
    let mut reflector = None;
    let mut started_reflection = false;
    let mut observed = 0;
    let mut saw_reflection = false;
    for index in 0..10 {
        let text = format!("Notebook {index}. {}", "sample ".repeat(90));
        let mut reply = ReplyStream::new(daemon.send(&client, bot, &text).await);
        loop {
            let call = provider.next().await;
            if call.is_observation() {
                observed += 1;
                call.text(&format!("Observation {observed}. {}", "detail ".repeat(27)))
                    .await;
                call.finish().await;
            } else if system_prompt(&call)
                .starts_with("Condense historical Conversation observations")
            {
                if !started_reflection {
                    started_reflection = true;
                    let source = call.chat_messages().last().unwrap()["content"]
                        .as_str()
                        .unwrap();
                    assert!(source.contains("Observation 1."));
                    assert!(source.contains("Observation 2."));
                    reflector = Some((call, observed));
                } else {
                    call.finish().await;
                }
            } else {
                let system = system_prompt(&call);
                if system.contains("Reflected notebooks one and two") {
                    assert!(!system.contains("Observation 1."));
                    assert!(!system.contains("Observation 2."));
                    assert!(system.contains("Observation 3."));
                    saw_reflection = true;
                }
                chat_reply(call, &mut reply, "Notebook recorded").await;
                break;
            }
        }
        if let Some((held, at)) = reflector.take() {
            if observed > at {
                held.text("Reflected notebooks one and two").await;
                held.finish().await;
            } else {
                reflector = Some((held, at));
            }
        }
        if saw_reflection {
            break;
        }
    }
    assert!(
        saw_reflection,
        "the reflection and its newer tail reach the provider"
    );
    daemon.stop().await;
    let daemon = start_memory_daemon(&db, &provider).await;
    let mut reply = ReplyStream::new(daemon.send(&client, bot, "Read the notebook.").await);
    let chat = loop {
        let call = provider.next().await;
        if call.frames.is_closed() {
            continue;
        }
        if call.is_observation() || call.is_reflection() {
            call.finish().await;
        } else {
            break call;
        }
    };
    assert!(system_prompt(&chat).contains("Reflected notebooks one and two"));
    assert!(system_prompt(&chat).contains("Observation 3."));
    chat_reply(chat, &mut reply, "Ready").await;
    daemon.stop().await;
}

async fn start_memory_daemon(db: &std::path::Path, provider: &Provider) -> Daemon {
    let mut command = Daemon::command(db, provider);
    command
        .env("OMARCHY_AGENT_MODEL", MODEL)
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
        .env("OMARCHY_AGENT_OBSERVATION_MESSAGE_TOKENS", "1450");
    Daemon::launch(command).await
}

async fn request_with_summary(
    daemon: &Daemon,
    client: &Client,
    provider: &mut Provider,
    bot: &str,
    summary: &str,
) -> (ReplyStream, ProviderCall) {
    timeout(DEADLINE, async {
        loop {
            let mut stream = ReplyStream::new(daemon.send(client, bot, "Continue").await);
            let chat = provider.next().await;
            assert!(
                !chat.is_observation(),
                "unexpected second observation before activation: {:?}",
                chat.chat_messages()
            );
            if system_prompt(&chat).contains(summary) {
                return (stream, chat);
            }
            chat_reply(chat, &mut stream, "Ready").await;
        }
    })
    .await
    .expect("a completed observation reaches a later chat request")
}

#[tokio::test]
async fn a_committed_prefix_is_observed_without_blocking_chat_or_rewriting_history() {
    observe_committed_prefix(None).await;
}

#[tokio::test]
#[ignore = "requires the verified Recall model in OMARCHY_AGENT_RECALL_TEST_MODEL_DIR"]
async fn recall_returns_the_original_after_observation_and_restart() {
    let model = std::env::var_os("OMARCHY_AGENT_RECALL_TEST_MODEL_DIR")
        .expect("provide the pinned Recall model directory");
    observe_committed_prefix(Some(model)).await;
}

async fn observe_committed_prefix(recall_model: Option<OsString>) {
    let mut provider = Provider::start_with_observers(ObserverReplies::Scripted).await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("daemon/data/metheus.sqlite3");
    let client = http_client();
    let daemon = start_memory_daemon(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let oldest = record_catalog(&daemon, &client, &mut provider, bot, CATALOG_ID).await;
    let history = daemon.read(&client, bot).await;

    let recent = "Recent envelope is violet";
    let mut stream = ReplyStream::new(daemon.send(&client, bot, recent).await);
    let (observation, chat) = observation_and_chat(&mut provider).await;
    let observed = transcript_sent_to_observer(&observation);
    let first = &history["messages"][0]["id"];
    let through = &history["messages"][1]["id"];
    assert_eq!(
        observed.split_once("New committed messages:\n").unwrap().1,
        format!(
            "Committed user message {first}:\n{oldest}\n\nCommitted assistant message {through}:\nCatalog label saved\n\n"
        ),
    );
    assert!(!observed.contains(recent));
    chat.assert_messages(&[
        ("user", &oldest),
        ("assistant", "Catalog label saved"),
        ("user", recent),
    ]);
    chat_reply(chat, &mut stream, "Envelope saved").await;

    let during = "Check the envelope again";
    let mut stream = ReplyStream::new(daemon.send(&client, bot, during).await);
    let chat = provider.next().await;
    chat.assert_messages(&[
        ("user", &oldest),
        ("assistant", "Catalog label saved"),
        ("user", recent),
        ("assistant", "Envelope saved"),
        ("user", during),
    ]);
    chat_reply(chat, &mut stream, "Checked").await;

    let summary = "Historical catalog observation";
    observation.text(summary).await;
    observation.finish().await;
    let (mut stream, chat) =
        request_with_summary(&daemon, &client, &mut provider, bot, summary).await;
    assert!(system_prompt(&chat).contains(&format!("through committed message {through} (")));
    let request = chat.body["messages"].to_string();
    assert!(request.contains(recent));
    assert!(request.contains("Envelope saved"));
    assert!(!request.contains(CATALOG_ID));
    chat_reply(chat, &mut stream, "Ready").await;

    let displayed = daemon.read(&client, bot).await;
    assert_eq!(displayed["messages"][0], history["messages"][0]);
    assert_eq!(displayed["messages"][1], history["messages"][1]);
    assert_eq!(
        &transcript(&displayed)[..6],
        &[
            ("user", oldest.as_str()),
            ("assistant", "Catalog label saved"),
            ("user", recent),
            ("assistant", "Envelope saved"),
            ("user", during),
            ("assistant", "Checked"),
        ]
    );
    daemon.stop().await;

    let with_recall = recall_model.is_some();
    let daemon = if let Some(path) = recall_model {
        let mut command = Daemon::command(&db, &provider);
        command
            .env("OMARCHY_AGENT_MODEL", MODEL)
            .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
            .env("OMARCHY_AGENT_RECALL_MODEL_DIR", path);
        let daemon = Daemon::launch(command).await;
        recall_status(&client, &daemon, "ready").await;
        daemon
    } else {
        start_memory_daemon(&db, &provider).await
    };
    assert_eq!(daemon.read(&client, bot).await, displayed);
    let query = format!("Find original catalog label {CATALOG_ID}");
    let mut stream = ReplyStream::new(daemon.send(&client, bot, &query).await);
    let chat = provider.next().await;
    assert!(system_prompt(&chat).contains(summary));
    assert!(system_prompt(&chat).contains(&format!("through committed message {through} (")));
    assert!(
        chat.chat_messages()
            .iter()
            .any(|message| message["content"] == recent)
    );
    let chat = if with_recall {
        chat.tools(&[("find_catalog", "recall", json!({"query": CATALOG_ID}))])
            .await;
        let continued = provider.next().await;
        let tool = continued.last_message();
        assert_eq!(tool["role"], "tool");
        assert_eq!(tool["tool_call_id"], "find_catalog");
        let result: serde_json::Value =
            serde_json::from_str(tool["content"].as_str().unwrap()).unwrap();
        let original = &result["messages"][0];
        assert_eq!(original["bot_id"], bot);
        assert_eq!(original["message_id"], *first);
        let start = original["start_byte"].as_u64().unwrap() as usize;
        let end = original["end_byte"].as_u64().unwrap() as usize;
        assert_eq!(original["text"], &oldest[start..end]);
        assert!(oldest[start..end].contains(CATALOG_ID));
        continued
    } else {
        chat
    };
    chat_reply(chat, &mut stream, "Catalog checked").await;
    daemon.stop().await;
}

#[tokio::test]
async fn bots_observe_independently_and_chat_continues_after_a_failed_observation() {
    let mut provider = Provider::start_with_observers(ObserverReplies::Scripted).await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let daemon = start_memory_daemon(
        &directory.path().join("daemon/data/metheus.sqlite3"),
        &provider,
    )
    .await;
    let first = daemon.create(&client).await;
    let second = daemon.create(&client).await;
    let first = bot_id(&first);
    let second = bot_id(&second);
    let original_first = record_catalog(&daemon, &client, &mut provider, first, "opal-517-A").await;
    let original_second =
        record_catalog(&daemon, &client, &mut provider, second, "sage-281-B").await;

    let mut stream = ReplyStream::new(daemon.send(&client, first, "Label the opal tray").await);
    let (failed, chat) = observation_and_chat(&mut provider).await;
    let first_input = transcript_sent_to_observer(&failed).to_owned();
    assert!(first_input.contains(&original_first));
    assert!(!first_input.contains("sage-281-B"));
    chat_reply(chat, &mut stream, "Opal tray labeled").await;

    let mut stream = ReplyStream::new(daemon.send(&client, second, "Label the sage tray").await);
    let (successful, chat) = observation_and_chat(&mut provider).await;
    let second_input = transcript_sent_to_observer(&successful);
    assert!(second_input.contains(&original_second));
    assert!(!second_input.contains("opal-517-A"));
    chat_reply(chat, &mut stream, "Sage tray labeled").await;
    let second_summary = "Historical sage catalog";
    successful.text(second_summary).await;
    successful.finish().await;
    let (mut stream, chat) =
        request_with_summary(&daemon, &client, &mut provider, second, second_summary).await;
    assert!(
        chat.chat_messages()
            .iter()
            .any(|message| message["content"] == "Sage tray labeled")
    );
    assert!(!system_prompt(&chat).contains("opal"));
    chat_reply(chat, &mut stream, "Sage checked").await;

    let partial = "Incomplete opal summary";
    failed.text(partial).await;
    failed.chunk(json!({}), Some("length")).await;
    failed.frame("[DONE]").await;
    drop(failed);
    let retry = timeout(DEADLINE, async {
        let mut retry = None;
        loop {
            let mut stream = ReplyStream::new(daemon.send(&client, first, "Check opal").await);
            let chat = loop {
                let call = provider.next().await;
                if !call.is_observation() {
                    break call;
                }
                assert!(retry.is_none(), "one observer can retry independently");
                retry = Some(call);
            };
            let request = chat.body["messages"].to_string();
            assert!(request.contains("Opal tray labeled"));
            assert!(request.contains("opal-517-A"));
            assert!(!request.contains(partial));
            assert!(!request.contains(second_summary));
            chat_reply(chat, &mut stream, "Opal checked").await;
            if let Some(retry) = retry {
                return retry;
            }
        }
    })
    .await
    .expect("a later chat request can retry the failed observation");
    assert!(transcript_sent_to_observer(&retry).starts_with(&first_input));
    let first_summary = "Historical opal catalog";
    retry.text(first_summary).await;
    retry.finish().await;
    let (mut stream, chat) =
        request_with_summary(&daemon, &client, &mut provider, first, first_summary).await;
    assert!(!system_prompt(&chat).contains(second_summary));
    chat_reply(chat, &mut stream, "Opal catalog checked").await;
    let conversation = daemon.read(&client, first).await;
    assert_eq!(conversation["messages"][0]["text"], original_first);
    daemon.stop().await;
}

#[tokio::test]
async fn a_waiting_observation_does_not_block_another_bot() {
    let mut provider = Provider::start_with_observers(ObserverReplies::Scripted).await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("daemon/data/metheus.sqlite3");
    let client = http_client();
    let daemon = start_memory_daemon(&db, &provider).await;
    let first = daemon.create(&client).await;
    let second = daemon.create(&client).await;
    let first = bot_id(&first);
    let second = bot_id(&second);
    record_catalog(&daemon, &client, &mut provider, first, CATALOG_ID).await;
    let mut stream = ReplyStream::new(daemon.send(&client, first, "Confirm the label").await);
    let (observer, chat) = observation_and_chat(&mut provider).await;
    chat_reply(chat, &mut stream, "Label confirmed").await;

    let pending_text = "More background for the catalog. ".repeat(99);
    let mut pending = ReplyStream::new(daemon.send(&client, first, &pending_text).await);
    let mut other = ReplyStream::new(daemon.send(&client, second, "Independent request").await);
    let chat = tokio::select! {
        call = provider.next() => call,
        error = pending.expect("error") => panic!("the first Bot was refused before the independent request: {error}"),
    };
    chat.assert_messages(&[("user", "Independent request")]);
    chat_reply(chat, &mut other, "Independent reply").await;
    assert_eq!(
        timeout(std::time::Duration::from_secs(2), pending.expect("error"))
            .await
            .expect("the held request settles at its deadline without another Turn")["code"],
        "incomplete_context"
    );

    let mut pending = ReplyStream::new(daemon.send(&client, first, &pending_text).await);
    observer.text("The historical catalog was confirmed.").await;
    observer.finish().await;
    let chat = provider.next().await;
    assert!(
        chat.last_message()["content"]
            .as_str()
            .unwrap()
            .starts_with("More background")
    );
    assert!(system_prompt(&chat).contains("The historical catalog was confirmed."));
    chat_reply(chat, &mut pending, "Catalog reply").await;
    daemon.stop().await;
}

#[tokio::test]
async fn observation_stops_before_interrupted_work_after_restart() {
    const INTERRUPTED: &str = "Check the unfinished swatch";
    let mut provider = Provider::start_with_observers(ObserverReplies::Scripted).await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("daemon/data/metheus.sqlite3");
    let client = http_client();
    let daemon = start_memory_daemon(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let oldest = record_catalog(&daemon, &client, &mut provider, bot, CATALOG_ID).await;

    let interrupted = daemon.send(&client, bot, INTERRUPTED).await;
    let (observation, chat) = observation_and_chat(&mut provider).await;
    chat.assert_messages(&[
        ("user", &oldest),
        ("assistant", "Catalog label saved"),
        ("user", INTERRUPTED),
    ]);
    daemon.stop().await;
    drop((interrupted, observation, chat));

    let daemon = start_memory_daemon(&db, &provider).await;
    let later = "Later catalog label G7.".to_owned();
    let mut stream = ReplyStream::new(daemon.send(&client, bot, &later).await);
    let (observation, chat) = observation_and_chat(&mut provider).await;
    chat.assert_messages(&[
        ("user", &oldest),
        ("assistant", "Catalog label saved"),
        ("user", &later),
    ]);
    chat_reply(chat, &mut stream, "G7 recorded").await;
    daemon.stop().await;
    drop(observation);

    let daemon = start_memory_daemon(&db, &provider).await;
    let history = daemon.read(&client, bot).await;
    assert_eq!(history["messages"][2]["text"], INTERRUPTED);
    let recent = "Check the current catalog";
    let mut stream = ReplyStream::new(daemon.send(&client, bot, recent).await);
    let (observation, chat) = observation_and_chat(&mut provider).await;
    chat.assert_messages(&[
        ("user", &oldest),
        ("assistant", "Catalog label saved"),
        ("user", &later),
        ("assistant", "G7 recorded"),
        ("user", recent),
    ]);
    let input = transcript_sent_to_observer(&observation);
    assert!(input.contains(&oldest));
    assert!(input.contains("Catalog label saved"));
    assert!(!input.contains(INTERRUPTED));
    assert!(!input.contains("Later catalog label G7"));
    chat_reply(chat, &mut stream, "Checked").await;

    let summary = "Historical catalog before the interrupted work";
    observation.text(summary).await;
    observation.finish().await;
    let (mut stream, chat) =
        request_with_summary(&daemon, &client, &mut provider, bot, summary).await;
    let through = &history["messages"][1]["id"];
    assert!(system_prompt(&chat).contains(&format!("through committed message {through} (")));
    chat_reply(chat, &mut stream, "Ready").await;

    let notes = format!("Settled notes after the gap. {}", "catalog ".repeat(375));
    let mut stream = ReplyStream::new(daemon.send(&client, bot, &notes).await);
    chat_reply(provider.next().await, &mut stream, "Notes saved").await;
    let mut stream = ReplyStream::new(daemon.send(&client, bot, "Check settled notes").await);
    let (observation, chat) = observation_and_chat(&mut provider).await;
    let input = transcript_sent_to_observer(&observation);
    assert!(input.contains(notes.trim_end()));
    assert!(input.contains(&later));
    assert!(!input.contains(INTERRUPTED));
    assert!(!input.contains(CATALOG_ID));
    chat_reply(chat, &mut stream, "Checked settled notes").await;
    observation
        .text("Historical notes after the interrupted work")
        .await;
    observation.finish().await;
    let (mut stream, chat) = request_with_summary(
        &daemon,
        &client,
        &mut provider,
        bot,
        "Historical notes after the interrupted work",
    )
    .await;
    let gap = &history["messages"][2]["id"];
    assert!(system_prompt(&chat).contains(&format!("(after {gap})")));
    assert!(!chat.body["messages"].to_string().contains(INTERRUPTED));
    assert!(
        !chat.body["messages"]
            .to_string()
            .contains("Settled notes after the gap.")
    );
    chat_reply(chat, &mut stream, "Ready").await;
    daemon.stop().await;
}

#[tokio::test]
async fn deleting_bots_cancels_pending_observation_and_removes_saved_observation() {
    let mut provider = Provider::start_with_observers(ObserverReplies::Scripted).await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("daemon/data/metheus.sqlite3");
    let client = http_client();
    let daemon = start_memory_daemon(&db, &provider).await;
    let saved = daemon.create(&client).await;
    let saved = bot_id(&saved);
    let pending = daemon.create(&client).await;
    let pending = bot_id(&pending);
    record_catalog(&daemon, &client, &mut provider, saved, CATALOG_ID).await;
    record_catalog(&daemon, &client, &mut provider, pending, "TEA-731").await;

    let mut stream = ReplyStream::new(
        daemon
            .send(&client, saved, "Check the first catalog.")
            .await,
    );
    let (observation, chat) = observation_and_chat(&mut provider).await;
    chat_reply(chat, &mut stream, "Checked.").await;
    let summary = "Historical record of the first catalog.";
    observation.text(summary).await;
    observation.finish().await;
    let (mut stream, chat) =
        request_with_summary(&daemon, &client, &mut provider, saved, summary).await;
    chat_reply(chat, &mut stream, "Ready.").await;

    let mut stream = ReplyStream::new(
        daemon
            .send(&client, pending, "Check the second catalog.")
            .await,
    );
    let (held_observation, chat) = observation_and_chat(&mut provider).await;
    chat_reply(chat, &mut stream, "Checked.").await;
    for id in [pending, saved] {
        let result = client
            .delete(format!("{}/bots/{id}", daemon.url))
            .send()
            .await
            .unwrap();
        assert_eq!(result.status(), reqwest::StatusCode::NO_CONTENT);
    }
    timeout(DEADLINE, held_observation.frames.closed())
        .await
        .expect("deletion cancels the pending summary request");
    daemon.stop().await;

    let fixture = rusqlite::Connection::open(&db).unwrap();
    let count: i64 = fixture
        .query_row("SELECT count(*) FROM memory_observations", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(count, 0, "both Bots' derived data was removed");
}
