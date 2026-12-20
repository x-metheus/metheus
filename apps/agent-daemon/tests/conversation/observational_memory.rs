use std::ffi::OsString;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use reqwest::Client;
use rusqlite::params;
use serde_json::json;
use tokio::time::timeout;
use uuid::Uuid;

use super::{
    BOOTSTRAP_KEY, CHAT_PATH, DEADLINE, Daemon, MODEL, ObserverReplies, Provider, ProviderCall,
    ReplyStream, bot_id, chat_reply, daemon_home, http_client, put_settings, recall_status,
    transcript,
};

const CATALOG_ID: &str = "BUD-917-X";
// Use a catalog model with an 8,192-token context window for pressure fixtures.
const SMALL_MODEL: &str = "gpt-4";
const UNLISTED_MODEL: &str = "scripted-model";
// Leave 192 tokens in the fallback input budget for the activated observation
// and recent tail. The unobserved catalog must still force a wait.
const OBSERVATION_PRESSURE: usize = 56_320 - 192;

// Match Rig's 3.5 characters per system/tool token and the daemon's two bytes
// per plain-text token. Keep total pressure stable as reply guidance changes.
fn pressure_text(call: &ProviderCall, phrase: &str, tokens: usize) -> String {
    let estimate = |text: &str| (text.chars().count() * 2).div_ceil(7);
    let fixed = estimate(system_prompt(call)) + estimate(&call.body["tools"].to_string());
    phrase.repeat((tokens - fixed) * 2 / phrase.len())
}

#[tokio::test]
async fn tool_discovery_declines_a_definition_that_would_exhaust_the_turn() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let db = directory.path().join("daemon/.metheus/metheus.sqlite3");
    let daemon = Daemon::launch(memory_command(&db, &provider, UNLISTED_MODEL)).await;
    let bot = daemon.create(&client).await;
    // Near the fallback 64K window, leave room for a brief refusal but not the plan schema.
    let probe = daemon.create(&client).await;
    let mut greeting = ReplyStream::new(daemon.send(&client, bot_id(&probe), "Hello.").await);
    let call = provider.next().await;
    let text = pressure_text(&call, "notes ", 55_250);
    chat_reply(call, &mut greeting, "Hi.").await;
    let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&bot), &text).await);
    let call = tokio::select! {
        call = provider.next() => call,
        error = stream.expect("error") => panic!("initial request must fit: {error}"),
    };
    let initial = call.body["tools"].clone();
    call.tools(&[("find", "tool_search", json!({"query":"scheduled_tasks"}))])
        .await;
    let next = tokio::select! {
        call = provider.next() => call,
        error = stream.expect("error") => panic!("refusal must fit: {error}"),
    };
    assert!(
        next.last_message().to_string().contains("budget_exhausted"),
        "{}",
        next.last_message()
    );
    assert_eq!(next.body["tools"], initial);
    chat_reply(next, &mut stream, "Try a new turn.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn tool_discovery_stays_out_of_observational_memory() {
    let mut provider = Provider::start_with_observers(ObserverReplies::Scripted).await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("daemon/.metheus/metheus.sqlite3");
    let client = http_client();
    let daemon = start_memory_daemon(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let notes = "sample notes ".repeat(225);
    let mut stream = ReplyStream::new(daemon.send(&client, id, &notes).await);
    provider
        .next()
        .await
        .tools(&[("find", "tool_search", json!({"query":"reminders"}))])
        .await;
    let next = provider.next().await;
    assert!(next.last_message().to_string().contains("scheduled_tasks"));
    let next =
        super::tool_discovery_search::load_native(&mut provider, next, "inspect_user_memory").await;
    chat_reply(next, &mut stream, "Saved.").await;
    let mut stream = ReplyStream::new(daemon.send(&client, id, "Continue.").await);
    let (observer, chat) = observation_and_chat(&mut provider).await;
    let observed = transcript_sent_to_observer(&observer);
    assert!(observed.contains("sample notes"));
    for marker in [
        "reminders",
        "tool_search",
        "scheduled_tasks",
        "inspect_user_memory",
    ] {
        assert!(!observed.contains(marker));
    }
    observer.text("Saved notes").await;
    chat_reply(chat, &mut stream, "Done.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn an_unsent_draft_stays_out_of_observations_and_later_turns() {
    let mut provider = Provider::start_with_observers(ObserverReplies::Scripted).await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("daemon/.metheus/metheus.sqlite3");
    let client = http_client();
    let daemon = start_memory_daemon(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let notes = "sample notes ".repeat(225);
    let mut first = ReplyStream::new(daemon.send(&client, id, &notes).await);
    let call = provider.next().await;
    let mut correction = ReplyStream::new(daemon.send(&client, id, "Use the new title.").await);
    call.text("Old title: Juniper").await;
    let continued = provider.next().await;
    assert_eq!(
        continued.chat_messages()[1]["content"],
        "[Unsent draft. The user never saw this reply.]\nOld title: Juniper"
    );
    chat_reply(continued, &mut first, "New title: Cypress").await;
    assert_eq!(
        correction.expect("committed").await["text"],
        "New title: Cypress"
    );

    let mut next = ReplyStream::new(daemon.send(&client, id, "Continue.").await);
    let (observer, chat) = observation_and_chat(&mut provider).await;
    let history = chat.body["messages"].to_string();
    for text in [transcript_sent_to_observer(&observer), &history] {
        assert!(text.contains("Use the new title."));
        assert!(text.contains("New title: Cypress"));
        assert!(!text.contains("Juniper"));
        assert!(!text.contains("Unsent draft"));
    }
    observer.text("Title changed to Cypress.").await;
    chat_reply(chat, &mut next, "Done.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn an_oversized_active_turn_fails_before_dispatch() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let db = directory.path().join("daemon/.metheus/metheus.sqlite3");
    let daemon = Daemon::launch(memory_command(&db, &provider, UNLISTED_MODEL)).await;
    let bot = daemon.create(&client).await;
    let input = "active context ".repeat(8_000).trim_end().to_owned();
    let bot = bot_id(&bot);
    let response = daemon.send(&client, bot, &input).await;
    let mut stream = ReplyStream::new(response);
    let error = tokio::select! {
        error = stream.expect("error") => error,
        _ = provider.next() => panic!("an oversized active Turn must not reach the provider"),
    };
    assert_eq!(error["code"], "turn_context_retryable");
    let snapshot = daemon.snapshot(&client, bot).await;
    assert_eq!(snapshot["items"][0]["work"]["status"], "interrupted");
    assert_eq!(
        snapshot["items"][0]["work"]["problem"]["code"],
        error["code"]
    );
    let source = &snapshot["items"][0]["message"]["id"];
    // An independent Turn fits the 64K fallback even though it exceeds the old 8K window.
    let independent = "Independent context. ".repeat(1_000).trim_end().to_owned();
    let mut follow_up = ReplyStream::new(daemon.send(&client, bot, &independent).await);
    let chat = tokio::select! {
        call = provider.next() => call,
        error = follow_up.expect("error") => panic!("independent input was refused: {error}"),
    };
    chat.assert_model_messages(UNLISTED_MODEL, &[("user", &independent)]);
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
    assert_eq!(retry.status(), reqwest::StatusCode::CONFLICT);
    let conflict: serde_json::Value = retry.json().await.unwrap();
    assert_eq!(conflict["code"], "turn_retry_unavailable");
    let after = daemon.snapshot(&client, bot).await;
    assert_eq!(
        after["items"][0]["work"]["problem"]["code"],
        "turn_context_retryable"
    );
    daemon.stop().await;
}

fn system_prompt(call: &ProviderCall) -> &str {
    call.body["messages"][0]["content"][0]["text"]
        .as_str()
        .expect("Chat Completions system text block")
}

#[tokio::test]
async fn dense_tool_result_is_compacted_without_replaying_a_completed_write() {
    use super::host_tools::{latest_result, start_for_model, tool};
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    // The 32K catalog window fits the tool definitions, while the dense read exceeds its input budget.
    let (daemon, workspace) = start_for_model(directory.path(), &provider, "gpt-4-32k").await;
    // Keep each line below the read tool's per-line truncation limit.
    let dense_line = format!("{}\n", "🫠".repeat(500));
    std::fs::write(workspace.join("dense.txt"), dense_line.repeat(16)).unwrap();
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
        json!({"target":"bot_computer", "path":"note.txt", "content":"saved"}),
    )
    .await;
    let chat = provider.next().await;
    assert!(latest_result(&chat).contains("note.txt"));
    tool(
        chat,
        2,
        "read",
        json!({"target":"bot_computer", "path":"dense.txt"}),
    )
    .await;
    let continued = tokio::select! {
        error = stream.expect("error") => panic!("compaction should let this Turn continue: {error}"),
        call = provider.next() => call,
    };
    let result = latest_result(&continued);
    assert!(result.contains("[Tool result truncated to fit the model context]"));
    assert!(result.len() <= 1024);
    chat_reply(
        continued,
        &mut stream,
        "Saved the note and read an excerpt.",
    )
    .await;
    assert_eq!(
        std::fs::read_to_string(workspace.join("note.txt")).unwrap(),
        "saved"
    );
    daemon.stop().await;
}

async fn observation_and_chat(provider: &mut Provider) -> (ProviderCall, ProviderCall) {
    memory_and_chat(provider, ProviderCall::is_observation).await
}

async fn memory_and_chat(
    provider: &mut Provider,
    is_worker: impl Fn(&ProviderCall) -> bool,
) -> (ProviderCall, ProviderCall) {
    let first = provider.next().await;
    let second = provider.next().await;
    assert_ne!(
        is_worker(&first),
        is_worker(&second),
        "expected one worker request and one chat request"
    );
    if is_worker(&first) {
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
        // Cross the activation target while leaving room for later raw turns.
        "sample notes ".repeat(220)
    );
    let mut stream = ReplyStream::new(daemon.send(client, bot, &text).await);
    chat_reply(provider.next().await, &mut stream, "Catalog label saved").await;
    text
}

#[tokio::test]
async fn reflection_replaces_its_prefix_and_keeps_newer_observations() {
    let mut provider = Provider::start_with_observers(ObserverReplies::Scripted).await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("daemon/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut command = Daemon::command(&db, &provider);
    command
        .env("METHEUS_AGENT_MODEL", MODEL)
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
        .env("METHEUS_AGENT_OBSERVATION_MESSAGE_TOKENS", "250")
        .env("METHEUS_AGENT_REFLECTION_OBSERVATION_TOKENS", "420");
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
                    reflector = Some(call);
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
            // The actor can be held while the newer observation arrives.
            // Release the reflector when the newer batch has replied.
            if observed >= 3
                && let Some(held) = reflector.take()
            {
                held.text("Reflected notebooks one and two").await;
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
        if call.response.is_closed() {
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

#[tokio::test]
async fn cadence_counts_pending_sources_before_limiting_the_transcript() {
    let mut provider = Provider::start_with_observers(ObserverReplies::Scripted).await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("daemon/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut command = Daemon::command(&db, &provider);
    command
        .env("METHEUS_AGENT_MODEL", "gpt-4.1-mini")
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
        .env("METHEUS_AGENT_OBSERVATION_MESSAGE_TOKENS", "70000")
        .env("METHEUS_AGENT_OBSERVATION_BATCH_TOKENS", "45000");
    let daemon = Daemon::launch(command).await;
    let created = daemon.create(&client).await;
    let bot = bot_id(&created);
    let pages = ["ALPHA", "BETA", "GAMMA", "DELTA"]
        .map(|label| format!("Shelf {label}: {}", "shelf datum ".repeat(2500)));
    seed_history(
        &db,
        bot,
        &pages.each_ref().map(|text| (text.as_str(), None)),
    );

    let mut stream = ReplyStream::new(daemon.send(&client, bot, "Check the shelves").await);
    let (observer, chat) = observation_and_chat(&mut provider).await;
    let transcript = transcript_sent_to_observer(&observer);
    assert!(transcript.len() <= 64 * 1024);
    assert!(transcript.contains(&pages[0]));
    assert!(transcript.contains(&pages[1]));
    assert!(!transcript.contains("GAMMA"));
    let raw = chat.body["messages"].to_string();
    for page in &pages {
        assert_eq!(raw.matches(page.trim_end()).count(), 1);
    }
    chat_reply(chat, &mut stream, "Shelves checked").await;
    daemon.stop().await;
}

#[tokio::test]
async fn prepared_observation_waits_for_activation_and_retains_the_raw_tail() {
    let mut provider = Provider::start_with_observers(ObserverReplies::Scripted).await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("daemon/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut command = Daemon::command(&db, &provider);
    command
        .env("METHEUS_AGENT_MODEL", MODEL)
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
        .env("METHEUS_AGENT_OBSERVATION_MESSAGE_TOKENS", "2200");
    let daemon = Daemon::launch(command).await;
    let created = daemon.create(&client).await;
    let bot = bot_id(&created);
    let oldest = format!("Original ledger A41. {}", "note ".repeat(220));
    seed_history(&db, bot, &[(&oldest, None)]);

    let mut stream = ReplyStream::new(daemon.send(&client, bot, "Check the ledger").await);
    let (observer, chat) = observation_and_chat(&mut provider).await;
    let raw = chat.body["messages"].to_string();
    assert_eq!(raw.matches(oldest.trim_end()).count(), 1);
    assert_eq!(raw.matches("Check the ledger").count(), 1);
    chat_reply(chat, &mut stream, "Checked").await;
    observer.text("Ledger A41 was recorded.").await;
    wait_for_staged_work(
        &db,
        "SELECT count(*) FROM memory_observations WHERE active = 0",
    )
    .await;

    let mut stream = ReplyStream::new(daemon.send(&client, bot, "Still below activation").await);
    let chat = provider.next().await;
    assert!(!system_prompt(&chat).contains("Ledger A41 was recorded."));
    assert_eq!(
        chat.body["messages"]
            .to_string()
            .matches(oldest.trim_end())
            .count(),
        1
    );
    chat_reply(chat, &mut stream, "Ready").await;

    let tail = format!("Exact ledger Z59. {}", "detail ".repeat(510));
    seed_history(&db, bot, &[(&tail, None)]);
    let mut stream = ReplyStream::new(daemon.send(&client, bot, "Continue the ledger").await);
    let (_observer, chat) = observation_and_chat(&mut provider).await;
    assert!(system_prompt(&chat).contains("Ledger A41 was recorded."));
    let raw = chat.body["messages"].to_string();
    assert_eq!(raw.matches(tail.trim_end()).count(), 1);
    assert!(!raw.contains(oldest.trim_end()));
    chat_reply(chat, &mut stream, "Continued").await;
    assert_eq!(
        daemon.read(&client, bot).await["messages"][0]["text"],
        oldest
    );
    daemon.stop().await;
}

#[tokio::test]
async fn raw_backstop_waits_for_a_slow_observer_even_when_history_fits() {
    let mut provider = Provider::start_with_observers(ObserverReplies::Scripted).await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("daemon/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut command = Daemon::command(&db, &provider);
    command
        .env("METHEUS_AGENT_MODEL", MODEL)
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
        .env("METHEUS_AGENT_OBSERVATION_MESSAGE_TOKENS", "1000")
        .env("METHEUS_AGENT_OBSERVATION_BATCH_TOKENS", "700");
    let daemon = Daemon::launch(command).await;
    let created = daemon.create(&client).await;
    let bot = bot_id(&created);
    let oldest = format!("Original label G-17. {}", "notes ".repeat(240));
    seed_history(&db, bot, &[(&oldest, None)]);
    let mut stream = ReplyStream::new(daemon.send(&client, bot, "Below the raw backstop").await);
    let (observer, chat) = observation_and_chat(&mut provider).await;
    let raw = chat.body["messages"].to_string();
    assert_eq!(raw.matches(oldest.trim_end()).count(), 1);
    assert_eq!(raw.matches("Below the raw backstop").count(), 1);
    chat_reply(chat, &mut stream, "Checked").await;

    let tail = format!("Recent label F-19. {}", "notes ".repeat(175));
    seed_history(&db, bot, &[(&tail, None)]);
    let mut stream = ReplyStream::new(daemon.send(&client, bot, "Above the raw backstop").await);
    assert!(
        timeout(Duration::from_millis(80), provider.next())
            .await
            .is_err()
    );
    super::activity_status::expect_running_dispatch(&db, true).await;
    observer.text("Recorded label G-17.").await;
    let chat = provider.next().await;
    super::activity_status::expect_running_dispatch(&db, false).await;
    assert!(system_prompt(&chat).contains("Recorded label G-17."));
    let raw = chat.body["messages"].to_string();
    assert_eq!(raw.matches(tail.trim_end()).count(), 1);
    assert!(!raw.contains(oldest.trim_end()));
    chat_reply(chat, &mut stream, "Ready").await;
    daemon.stop().await;
}

#[tokio::test]
async fn catch_up_commits_multiple_disjoint_batches_before_dispatch() {
    let mut provider = Provider::start_with_observers(ObserverReplies::Scripted).await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("daemon/.metheus/metheus.sqlite3");
    let client = http_client();
    let daemon = Daemon::launch(memory_command(&db, &provider, SMALL_MODEL)).await;
    let created = daemon.create(&client).await;
    let bot = bot_id(&created);
    let pages = ["ALPHA", "BETA", "GAMMA", "DELTA"]
        .map(|label| format!("Shelf {label}: {}", "shelf datum ".repeat(750)));
    seed_history(
        &db,
        bot,
        &pages.each_ref().map(|text| (text.as_str(), None)),
    );

    let mut stream = ReplyStream::new(daemon.send(&client, bot, "Check the shelves").await);
    let labels = ["ALPHA", "BETA", "GAMMA", "DELTA"];
    for (index, label) in labels.iter().enumerate() {
        let observer = provider.next().await;
        assert!(observer.is_observation());
        let input = transcript_sent_to_observer(&observer);
        for (page_index, page) in pages.iter().enumerate() {
            assert_eq!(input.contains(page), page_index == index);
        }
        observer.text(&format!("Recorded shelf {label}.")).await;
    }
    let chat = provider.next().await;
    let raw = chat.body["messages"].to_string();
    assert_eq!(raw.matches("Check the shelves").count(), 1);
    assert!(pages.iter().all(|page| !raw.contains(page.trim_end())));
    for label in labels {
        assert_eq!(
            system_prompt(&chat)
                .matches(&format!("Recorded shelf {label}."))
                .count(),
            1
        );
    }
    chat_reply(chat, &mut stream, "Shelves checked").await;
    daemon.stop().await;
}

#[tokio::test]
async fn staged_reflection_survives_restart_and_waits_for_activation() {
    let mut provider = Provider::start_with_observers(ObserverReplies::Scripted).await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("daemon/.metheus/metheus.sqlite3");
    let client = http_client();
    let daemon = start_reflection_daemon(&db, &provider, MODEL, "1500").await;
    let created = daemon.create(&client).await;
    let bot = bot_id(&created);
    let notes = ["ALPHA", "BETA", "GAMMA", "DELTA"]
        .map(|label| format!("Observation {label}. {}", "fact ".repeat(120)));
    seed_history(
        &db,
        bot,
        &[
            ("Original ALPHA", Some(&notes[0])),
            ("Original BETA", Some(&notes[1])),
        ],
    );

    let mut stream = ReplyStream::new(daemon.send(&client, bot, "Start the notebook").await);
    let (reflector, chat) = memory_and_chat(&mut provider, ProviderCall::is_reflection).await;
    assert!(system_prompt(&chat).contains("Observation ALPHA."));
    assert!(system_prompt(&chat).contains("Observation BETA."));
    let input = transcript_sent_to_observer(&reflector);
    assert!(input.contains(&notes[0]));
    assert!(input.contains(&notes[1]));
    chat_reply(chat, &mut stream, "Started").await;

    seed_history(&db, bot, &[("Original GAMMA", Some(&notes[2]))]);
    let candidate = "Condensed facts for ALPHA and BETA.";
    reflector.text(candidate).await;
    wait_for_staged_work(&db, "SELECT count(*) FROM memory_staged_reflections").await;
    daemon.stop().await;

    let daemon = start_reflection_daemon(&db, &provider, MODEL, "1500").await;
    let mut stream = ReplyStream::new(daemon.send(&client, bot, "Read below activation").await);
    let chat = provider.next().await;
    assert!(!chat.is_reflection());
    let system = system_prompt(&chat);
    for label in ["ALPHA", "BETA", "GAMMA"] {
        assert_eq!(system.matches(&format!("Observation {label}.")).count(), 1);
    }
    assert!(!system.contains(candidate));
    chat_reply(chat, &mut stream, "Read").await;

    seed_history(&db, bot, &[("Original DELTA", Some(&notes[3]))]);
    let mut stream = ReplyStream::new(daemon.send(&client, bot, "Read after activation").await);
    let chat = provider.next().await;
    let system = system_prompt(&chat);
    assert_eq!(system.matches(candidate).count(), 1);
    assert!(!system.contains("Observation ALPHA."));
    assert!(!system.contains("Observation BETA."));
    for label in ["GAMMA", "DELTA"] {
        assert_eq!(system.matches(&format!("Observation {label}.")).count(), 1);
    }
    chat_reply(chat, &mut stream, "Read again").await;
    let history = daemon.read(&client, bot).await;
    for label in ["ALPHA", "BETA", "GAMMA", "DELTA"] {
        assert_eq!(
            transcript(&history)
                .iter()
                .filter(|(_, text)| *text == format!("Original {label}"))
                .count(),
            1
        );
    }
    daemon.stop().await;
}

#[tokio::test]
async fn reflection_backstop_waits_and_a_failed_reflector_keeps_the_complete_log() {
    let mut provider = Provider::start_with_observers(ObserverReplies::Scripted).await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("daemon/.metheus/metheus.sqlite3");
    let client = http_client();
    let daemon = start_reflection_daemon(&db, &provider, MODEL, "1500").await;
    let created = daemon.create(&client).await;
    let bot = bot_id(&created);
    let notes = ["ALPHA", "BETA", "GAMMA", "DELTA", "EPSILON"]
        .map(|label| format!("Observation {label}. {}", "fact ".repeat(120)));
    seed_history(
        &db,
        bot,
        &[
            ("Original ALPHA", Some(&notes[0])),
            ("Original BETA", Some(&notes[1])),
        ],
    );
    let mut stream = ReplyStream::new(daemon.send(&client, bot, "Begin reflection").await);
    let (reflector, chat) = memory_and_chat(&mut provider, ProviderCall::is_reflection).await;
    chat_reply(chat, &mut stream, "Ready").await;

    seed_history(
        &db,
        bot,
        &[
            ("Original GAMMA", Some(&notes[2])),
            ("Original DELTA", Some(&notes[3])),
        ],
    );
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, bot, "Below the reflection backstop")
            .await,
    );
    let chat = provider.next().await;
    assert!(!chat.is_reflection());
    assert!(system_prompt(&chat).contains("Observation DELTA."));
    chat_reply(chat, &mut stream, "Read").await;

    seed_history(&db, bot, &[("Original EPSILON", Some(&notes[4]))]);
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, bot, "Above the reflection backstop")
            .await,
    );
    // Keep the first reflection pending while this turn reaches the backstop.
    // If it finishes before preparation, the new turn can start its own reflection.
    assert_waits_for_slow_worker(&mut provider, &mut stream).await;
    let invalid_label = "Unchanged-size reflection";
    let padding = notes[0].len() + notes[1].len() - invalid_label.len();
    let invalid_result = format!("{invalid_label}{}", "x".repeat(padding));
    reflector.text(&invalid_result).await;
    let chat = provider.next().await;
    assert!(!chat.is_reflection(), "the held turn retried reflection");
    let system = system_prompt(&chat);
    assert!(!system.contains("Unchanged-size reflection"));
    for label in ["ALPHA", "BETA", "GAMMA", "DELTA", "EPSILON"] {
        assert_eq!(system.matches(&format!("Observation {label}.")).count(), 1);
    }
    chat_reply(chat, &mut stream, "Complete log retained").await;
    daemon.stop().await;
}

#[tokio::test]
async fn smaller_model_reflects_a_fitting_prefix_with_its_own_output_budget() {
    let mut provider = Provider::start_with_observers(ObserverReplies::Scripted).await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("daemon/.metheus/metheus.sqlite3");
    let client = http_client();
    let daemon = start_reflection_daemon(&db, &provider, "gpt-4.1-mini", "130000").await;
    let created = daemon.create(&client).await;
    let bot = bot_id(&created);
    let notes = ["ALPHA", "BETA", "GAMMA", "DELTA"].map(|label| {
        // Only the first three fit together in one Reflector transcript.
        // Chat needs their condensed output to fit DELTA at the alias budget.
        let repeats = if label == "DELTA" { 8_000 } else { 2_900 };
        format!("Observation {label}. {}", "detail ".repeat(repeats))
    });
    seed_history(
        &db,
        bot,
        &notes
            .each_ref()
            .map(|text| ("Original notebook page", Some(text.as_str()))),
    );
    let mut stream = ReplyStream::new(daemon.send(&client, bot, "Read with the large model").await);
    let chat = provider.next().await;
    assert!(system_prompt(&chat).contains("Observation DELTA."));
    chat_reply(chat, &mut stream, "Ready").await;
    put_settings(
        &client,
        &daemon,
        json!({"provider":"openai", "model":UNLISTED_MODEL, "apiKey":BOOTSTRAP_KEY}),
        reqwest::StatusCode::OK,
    )
    .await;

    let mut stream = ReplyStream::new(
        daemon
            .send(&client, bot, "Read with the smaller model")
            .await,
    );
    let reflector = provider.next().await;
    assert!(
        reflector.is_reflection(),
        "unexpected model {} with instructions {:.100}",
        reflector.body["model"],
        system_prompt(&reflector)
    );
    assert!(reflector.body["max_tokens"].as_u64().unwrap() > 512);
    let input = transcript_sent_to_observer(&reflector);
    assert!(input.contains("Observation ALPHA."));
    assert!(input.contains("Observation GAMMA."));
    assert!(!input.contains("Observation DELTA."));
    let condensed = format!("Condensed ALPHA, BETA, GAMMA. {}", "facts ".repeat(360));
    assert!(condensed.len() > 2048);
    assert_waits_for_slow_worker(&mut provider, &mut stream).await;
    reflector.text(&condensed).await;

    let chat = provider.next().await;
    assert!(
        !chat.is_observation() && !chat.is_reflection(),
        "unexpected additional Memory inference after catch-up"
    );
    let system = system_prompt(&chat);
    assert!(system.contains(condensed.trim_end()));
    assert!(system.contains("Observation DELTA."));
    assert!(!system.contains("Observation ALPHA."));
    chat_reply(chat, &mut stream, "Ready on the smaller model").await;
    daemon.stop().await;
}

#[tokio::test]
async fn smaller_model_compacts_one_oversized_active_reflection_atomically() {
    let mut provider = Provider::start_with_observers(ObserverReplies::Scripted).await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("daemon/.metheus/metheus.sqlite3");
    let client = http_client();
    let daemon = start_reflection_daemon(&db, &provider, "gpt-4.1-mini", "9000").await;
    let created = daemon.create(&client).await;
    let bot = bot_id(&created);
    let source = "Original notebook page";
    let notes = "Notebook details. ".repeat(250);
    seed_history(&db, bot, &[(source, Some(notes.as_str())); 7]);
    let mut stream = ReplyStream::new(daemon.send(&client, bot, "Read the notebook").await);
    let reflector = provider.next().await;
    assert!(reflector.is_reflection());
    assert_eq!(
        transcript_sent_to_observer(&reflector)
            .matches(&notes)
            .count(),
        7
    );
    let oversized = format!(
        "First notebook fact. {} Final notebook fact.",
        "🗃".repeat(3475)
    );
    reflector.text(&oversized).await;
    let chat = provider.next().await;
    assert!(system_prompt(&chat).contains(&oversized));
    chat_reply(chat, &mut stream, "Ready on the large model").await;

    let tail = "Separate active tail observation.";
    seed_history(&db, bot, &[("Original tail", Some(tail))]);
    let active = || saved_observations(&db);
    let original = active();
    assert_eq!(original.len(), 2);
    assert_eq!(original[0].2, oversized);
    let (after, through, _, _) = original[0];
    let whole = format!("After committed message {after} through {through}:\n{oversized}\n\n");
    put_settings(
        &client,
        &daemon,
        json!({"provider":"openai", "model":SMALL_MODEL, "apiKey":BOOTSTRAP_KEY}),
        reqwest::StatusCode::OK,
    )
    .await;

    for succeeds in [false, true] {
        let live = if succeeds {
            "Recheck the notebook"
        } else {
            "Read with the smaller model"
        };
        let mut stream = ReplyStream::new(daemon.send(&client, bot, live).await);
        let first = next_reflection_fragment(&mut provider, &mut stream, SMALL_MODEL).await;
        let first_input = transcript_sent_to_observer(&first);
        let (_, prefix) = first_input
            .split_once("\n\nSource continuation:\n")
            .expect("the oversized range must reach the Reflector as fragments");
        assert!(whole.starts_with(prefix) && whole.len() > prefix.len());
        let prefix_len = prefix.len();
        first.text("First notebook fact.").await;

        let last = next_reflection_fragment(&mut provider, &mut stream, SMALL_MODEL).await;
        let input = transcript_sent_to_observer(&last);
        let (prior, suffix) = input.split_once("\n\nSource continuation:\n").unwrap();
        assert!(prior.ends_with("First notebook fact."));
        assert_eq!(suffix, &whole[prefix_len..]);
        assert_eq!(active(), original);
        if !succeeds {
            last.chat(
                json!({"role":"assistant", "content":"Partial result must stay private."}),
                "length",
            )
            .await;
            tokio::select! {
                error = stream.expect("error") => assert_eq!(error["code"], "turn_context_retryable"),
                _ = provider.next() => panic!("a failed fragment must not allow actor dispatch or retry"),
            }
            assert_eq!(active(), original);
            let staged: i64 = rusqlite::Connection::open(&db)
                .unwrap()
                .query_row(
                    "SELECT count(*) FROM memory_staged_reflections",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(staged, 0);
            continue;
        }

        let condensed = "First notebook fact. Final notebook fact.";
        last.text(condensed).await;
        let chat = provider.next().await;
        chat.assert_request(CHAT_PATH, SMALL_MODEL, BOOTSTRAP_KEY);
        let system = system_prompt(&chat);
        assert_eq!(system.matches(condensed).count(), 1);
        assert_eq!(system.matches(tail).count(), 1);
        assert!(!system.contains("Partial result"));
        assert!(!system.contains(&oversized));
        let raw = chat.body["messages"].to_string();
        assert_eq!(raw.matches(live).count(), 1);
        assert!(!raw.contains(source));
        assert!(!raw.contains("Original tail"));
        assert_eq!(
            active(),
            [
                (after, through, condensed.to_owned(), true),
                original[1].clone()
            ]
        );
        chat_reply(chat, &mut stream, "Ready on the smaller model").await;
    }
    let history = daemon.read(&client, bot).await;
    assert_eq!(
        transcript(&history)
            .iter()
            .filter(|(_, text)| *text == source)
            .count(),
        7
    );
    assert_eq!(
        transcript(&history)
            .iter()
            .filter(|(_, text)| *text == "Original tail")
            .count(),
        1
    );
    daemon.stop().await;
}

#[tokio::test]
async fn smaller_model_skips_an_older_unchanged_observation_when_the_oversized_range_is_enough() {
    oversized_range_is_enough(1, "25000").await;
}

#[tokio::test]
async fn smaller_model_skips_eight_older_singletons_when_the_oversized_range_is_enough() {
    // The compacted log fits the request even though it stays above the backstop.
    oversized_range_is_enough(8, "700").await;
}

async fn oversized_range_is_enough(older_count: usize, threshold: &str) {
    let mut provider = Provider::start_with_observers(ObserverReplies::Scripted).await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("daemon/.metheus/metheus.sqlite3");
    let client = http_client();
    let daemon = start_reflection_daemon(&db, &provider, "gpt-4.1-mini", threshold).await;
    let created = daemon.create(&client).await;
    let bot = bot_id(&created);
    let older: Vec<_> = (1..=older_count)
        .map(|index| format!("Appointment {index} on Monday."))
        .collect();
    // This range needs two fragments at the Reflector's 64 KiB transcript limit.
    let oversized = format!("First late fact. {} Last late fact.", "🗃".repeat(17_000));
    let mut entries = Vec::new();
    for note in &older {
        entries.push(("Original appointment", Some(note.as_str())));
        entries.push(("Raw note between appointments", None));
    }
    entries.push(("Original late source", Some(oversized.as_str())));
    seed_history(&db, bot, &entries);
    let mut expected = saved_observations(&db);
    let late = expected.last_mut().unwrap();
    let condensed = "First late fact and last late fact retained.";
    let whole = reflection_transcript(late);
    late.2 = condensed.to_owned();
    put_settings(
        &client,
        &daemon,
        json!({"provider":"openai", "model":UNLISTED_MODEL, "apiKey":BOOTSTRAP_KEY}),
        reqwest::StatusCode::OK,
    )
    .await;

    // The live Turn leaves too little input budget for the uncondensed range.
    let live = format!(
        "Read the appointments and the late notes. {}",
        "More background for the catalog. ".repeat(1_600)
    );
    let live = live.trim_end();
    let mut stream = ReplyStream::new(daemon.send(&client, bot, live).await);
    let first = next_reflection_fragment(&mut provider, &mut stream, UNLISTED_MODEL).await;
    finish_late_reflection(
        first,
        &mut provider,
        &mut stream,
        &whole,
        condensed,
        UNLISTED_MODEL,
    )
    .await;

    let chat = tokio::select! {
        error = stream.expect("error") => panic!("request failed after compacting the oversized range: {error}"),
        call = provider.next() => call,
    };
    chat.assert_request(CHAT_PATH, UNLISTED_MODEL, BOOTSTRAP_KEY);
    assert!(!chat.is_reflection() && !chat.is_observation());
    let system = system_prompt(&chat);
    for note in &older {
        assert_eq!(system.matches(note).count(), 1);
    }
    assert_eq!(system.matches(condensed).count(), 1);
    let raw = chat.body["messages"].to_string();
    assert_eq!(
        raw.matches("Raw note between appointments").count(),
        older_count
    );
    assert_eq!(raw.matches(live).count(), 1);
    assert!(!raw.contains("Original appointment"));
    assert!(!raw.contains("Original late source"));
    assert_eq!(saved_observations(&db), expected);
    chat_reply(chat, &mut stream, "All ranges retained").await;
    let history = daemon.read(&client, bot).await;
    assert_eq!(
        &transcript(&history)[..entries.len()],
        &entries
            .iter()
            .map(|(source, _)| ("user", *source))
            .collect::<Vec<_>>()
    );
    daemon.stop().await;
}

#[tokio::test]
async fn smaller_model_compacts_older_ranges_and_a_later_oversized_range_in_one_turn() {
    compact_both_ranges(None).await;
}

#[tokio::test]
async fn smaller_model_can_use_another_range_after_a_valid_reflection_does_not_shrink() {
    compact_both_ranges(Some("Appointment Monday.")).await;
}

async fn compact_both_ranges(unchanged: Option<&str>) {
    let mut provider = Provider::start_with_observers(ObserverReplies::Scripted).await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("daemon/.metheus/metheus.sqlite3");
    let client = http_client();
    let daemon = start_reflection_daemon(&db, &provider, "gpt-4.1-mini", "25000").await;
    let created = daemon.create(&client).await;
    let bot = bot_id(&created);
    let older = ["Alpha", "Beta", "Gamma"]
        .map(|name| format!("{name} observation. {}", "detail ".repeat(300)));
    let oversized = format!("First late fact. {} Last late fact.", "🗃".repeat(3475));
    let mut entries = Vec::new();
    if let Some(note) = unchanged {
        entries.extend([("Original appointment", Some(note)), ("Raw gap", None)]);
    }
    entries.extend([
        ("Original Alpha", Some(older[0].as_str())),
        ("Original Beta", Some(older[1].as_str())),
        ("Original Gamma", Some(older[2].as_str())),
        ("Original late source", Some(oversized.as_str())),
    ]);
    seed_history(&db, bot, &entries);
    let original = saved_observations(&db);
    let late = original.last().unwrap();
    let whole = reflection_transcript(late);
    put_settings(
        &client,
        &daemon,
        json!({"provider":"openai", "model":SMALL_MODEL, "apiKey":BOOTSTRAP_KEY}),
        reqwest::StatusCode::OK,
    )
    .await;

    let mut stream = ReplyStream::new(daemon.send(&client, bot, "Read all ranges").await);
    let old_summary = "Alpha, Beta, and Gamma observations retained.";
    let late_summary = "First late fact and last late fact retained.";
    let mut saw_older = false;
    let mut saw_late = false;
    let mut saw_unchanged = false;
    for _ in 0..2 + usize::from(unchanged.is_some()) {
        let call = next_reflection_fragment(&mut provider, &mut stream, SMALL_MODEL).await;
        let input = transcript_sent_to_observer(&call);
        if input.contains("Source continuation:") {
            assert!(!saw_late);
            finish_late_reflection(
                call,
                &mut provider,
                &mut stream,
                &whole,
                late_summary,
                SMALL_MODEL,
            )
            .await;
            saw_late = true;
        } else if let Some(note) = unchanged.filter(|note| input.contains(note)) {
            assert!(!saw_unchanged);
            assert_eq!(
                input,
                format!(
                    "Historical observations:\n{}",
                    reflection_transcript(&original[0])
                )
            );
            call.text(note).await;
            saw_unchanged = true;
        } else {
            assert!(!saw_older);
            for notes in &older {
                assert!(input.contains(notes.trim_end()));
            }
            assert!(!input.contains("First late fact."));
            call.text(old_summary).await;
            saw_older = true;
        }
    }
    assert!(saw_older && saw_late);
    assert_eq!(saw_unchanged, unchanged.is_some());

    let chat = tokio::select! {
        error = stream.expect("error") => panic!("request failed after both ranges were compacted: {error}"),
        call = provider.next() => call,
    };
    if let Some(note) = unchanged {
        let raw = chat.body["messages"].to_string();
        assert_eq!(raw.matches("Raw gap").count(), 1);
        assert_eq!(raw.matches("Read all ranges").count(), 1);
        assert!(!raw.contains("Original "));
        assert_eq!(system_prompt(&chat).matches(note).count(), 1);
    } else {
        chat.assert_model_messages(SMALL_MODEL, &[("user", "Read all ranges")]);
    }
    let system = system_prompt(&chat);
    assert_eq!(system.matches(old_summary).count(), 1);
    assert_eq!(system.matches(late_summary).count(), 1);
    let first = usize::from(unchanged.is_some());
    let mut expected = original[..first].to_vec();
    expected.extend([
        (original[first].0, late.0, old_summary.to_owned(), true),
        (late.0, late.1, late_summary.to_owned(), true),
    ]);
    assert_eq!(saved_observations(&db), expected);
    chat_reply(chat, &mut stream, "All ranges retained").await;
    daemon.stop().await;
}

async fn finish_late_reflection(
    first: ProviderCall,
    provider: &mut Provider,
    stream: &mut ReplyStream,
    whole: &str,
    condensed: &str,
    model: &str,
) {
    let (_, part) = transcript_sent_to_observer(&first)
        .split_once("\n\nSource continuation:\n")
        .expect("the oversized range needs fragmented reflection");
    assert!(whole.starts_with(part) && part.len() < whole.len());
    let prefix_len = part.len();
    first.text("First late fact.").await;
    let last = next_reflection_fragment(provider, stream, model).await;
    let (prior, suffix) = transcript_sent_to_observer(&last)
        .split_once("\n\nSource continuation:\n")
        .unwrap();
    assert!(prior.ends_with("First late fact."));
    assert_eq!(suffix, &whole[prefix_len..]);
    last.text(condensed).await;
}

fn reflection_transcript((after, through, text, _): &(i64, i64, String, bool)) -> String {
    format!("After committed message {after} through {through}:\n{text}\n\n")
}

async fn next_reflection_fragment(
    provider: &mut Provider,
    stream: &mut ReplyStream,
    model: &str,
) -> ProviderCall {
    let call = tokio::select! {
        error = stream.expect("error") => panic!("request failed before reflection completed: {error}"),
        call = provider.next() => call,
    };
    assert!(call.is_reflection());
    call.assert_request(CHAT_PATH, model, BOOTSTRAP_KEY);
    let transcript_limit = if model == SMALL_MODEL {
        12_000
    } else {
        64 * 1024
    };
    assert!(transcript_sent_to_observer(&call).len() < transcript_limit);
    call
}

fn memory_command(db: &Path, provider: &Provider, model: &str) -> Command {
    let mut command = Daemon::command(db, provider);
    // Keep the unrelated HTTP tool schema out of the memory request budget.
    std::fs::write(
        daemon_home(db).join("config.toml"),
        "listen_port = 0\nhttp_request_enabled = false\n",
    )
    .unwrap();
    command
        .env("METHEUS_AGENT_MODEL", model)
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY);
    command
}

async fn start_reflection_daemon(
    db: &Path,
    provider: &Provider,
    model: &str,
    threshold: &str,
) -> Daemon {
    let mut command = memory_command(db, provider, model);
    command.env("METHEUS_AGENT_REFLECTION_OBSERVATION_TOKENS", threshold);
    Daemon::launch(command).await
}

// Seed settled history and optional active observations without having to
// script inference for every historical Turn in the pressure fixtures.
fn seed_history(db: &Path, bot: &str, entries: &[(&str, Option<&str>)]) {
    let mut fixture = rusqlite::Connection::open(db).unwrap();
    let tx = fixture.transaction().unwrap();
    let bot = Uuid::parse_str(bot).unwrap();
    let key = bot.as_bytes().as_slice();
    let mut after = tx
        .query_row(
            "SELECT coalesce(max(id), 0) FROM messages WHERE bot_id = ?1",
            [key],
            |row| row.get::<_, i64>(0),
        )
        .unwrap();
    for (source, observation) in entries {
        let through = tx
            .query_row(
                "INSERT INTO messages (id, bot_id, role, text, created_at)
             SELECT high_water + 1, ?1, 0, ?2, 1704110400000 FROM message_order WHERE one = 1 RETURNING id",
                params![key, source],
                |row| row.get::<_, i64>(0),
            )
            .unwrap();
        tx.execute(
            "INSERT INTO conversation_timeline (bot_id, kind, message_id, settled)
             VALUES (?1, 'message', ?2, 1)",
            params![key, through],
        )
        .unwrap();
        if let Some(text) = observation {
            tx.execute(
                "INSERT INTO memory_observations (bot_id, after_id, through_id, text, active)
                 VALUES (?1, ?2, ?3, ?4, 1)",
                params![key, after, through, text],
            )
            .unwrap();
        }
        after = through;
    }
    tx.commit().unwrap();
}

fn saved_observations(db: &Path) -> Vec<(i64, i64, String, bool)> {
    let fixture = rusqlite::Connection::open(db).unwrap();
    let mut query = fixture
        .prepare("SELECT after_id, through_id, text, active FROM memory_observations ORDER BY through_id")
        .unwrap();
    query
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
}

async fn wait_for_staged_work(db: &Path, pending: &str) {
    timeout(DEADLINE, async {
        loop {
            let count = rusqlite::Connection::open(db)
                .unwrap()
                .query_row(pending, [], |row| row.get::<_, i64>(0))
                .unwrap();
            if count == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the worker persisted a staged result");
}

async fn start_memory_daemon(db: &Path, provider: &Provider) -> Daemon {
    let mut command = memory_command(db, provider, UNLISTED_MODEL);
    command
        .env("METHEUS_AGENT_OBSERVATION_MESSAGE_TOKENS", "1450")
        // Keep the short continuation turns below the next observation batch.
        .env("METHEUS_AGENT_OBSERVATION_BATCH_TOKENS", "500");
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
#[ignore = "requires the verified Recall model in METHEUS_AGENT_RECALL_TEST_MODEL_DIR"]
async fn recall_returns_the_original_after_observation_and_restart() {
    let model = std::env::var_os("METHEUS_AGENT_RECALL_TEST_MODEL_DIR")
        .expect("provide the pinned Recall model directory");
    observe_committed_prefix(Some(model)).await;
}

async fn observe_committed_prefix(recall_model: Option<OsString>) {
    let mut provider = Provider::start_with_observers(ObserverReplies::Scripted).await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("daemon/.metheus/metheus.sqlite3");
    let client = http_client();
    let daemon = start_memory_daemon(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let started = chrono::Utc::now();
    let oldest = record_catalog(&daemon, &client, &mut provider, bot, CATALOG_ID).await;
    let recorded = chrono::Utc::now();
    let history = daemon.read(&client, bot).await;

    let recent = "Recent envelope is violet";
    let mut stream = ReplyStream::new(daemon.send(&client, bot, recent).await);
    let (observation, chat) = observation_and_chat(&mut provider).await;
    let observed = transcript_sent_to_observer(&observation);
    let first = &history["messages"][0]["id"];
    let through = &history["messages"][1]["id"];
    let transcript_body = observed.split_once("New committed messages:\n").unwrap().1;
    let (user_time, assistant_time) = transcript_body
        .strip_prefix(&format!("Committed user message {first} at "))
        .unwrap()
        .strip_suffix(":\nCatalog label saved\n\n")
        .unwrap()
        .split_once(&format!(
            ":\n{oldest}\n\nCommitted assistant message {through} at "
        ))
        .unwrap();
    super::assert_host_time(user_time, started, recorded);
    super::assert_host_time(assistant_time, started, recorded);
    let user_time = user_time.to_owned();
    assert!(!observed.contains(recent));
    chat.assert_model_messages(
        UNLISTED_MODEL,
        &[
            ("user", &oldest),
            ("assistant", "Catalog label saved"),
            ("user", recent),
        ],
    );
    chat_reply(chat, &mut stream, "Envelope saved").await;

    let during = "Check the envelope again";
    let mut stream = ReplyStream::new(daemon.send(&client, bot, during).await);
    let chat = provider.next().await;
    chat.assert_model_messages(
        UNLISTED_MODEL,
        &[
            ("user", &oldest),
            ("assistant", "Catalog label saved"),
            ("user", recent),
            ("assistant", "Envelope saved"),
            ("user", during),
        ],
    );
    chat_reply(chat, &mut stream, "Checked").await;

    let summary = "Historical catalog observation";
    observation.text(summary).await;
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
        let mut command = memory_command(&db, &provider, UNLISTED_MODEL);
        command.env("METHEUS_AGENT_RECALL_MODEL_DIR", path);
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
        let requested = chrono::Utc::now();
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
        assert_eq!(original["created_at"], user_time);
        super::assert_host_time(
            result["current_time"].as_str().unwrap(),
            requested,
            chrono::Utc::now(),
        );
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
        &directory.path().join("daemon/.metheus/metheus.sqlite3"),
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
    failed
        .chat(json!({"role":"assistant", "content":partial}), "length")
        .await;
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
    let (mut stream, chat) =
        request_with_summary(&daemon, &client, &mut provider, first, first_summary).await;
    assert!(!system_prompt(&chat).contains(second_summary));
    chat_reply(chat, &mut stream, "Opal catalog checked").await;
    let conversation = daemon.read(&client, first).await;
    assert_eq!(conversation["messages"][0]["text"], original_first);
    daemon.stop().await;
}

#[tokio::test]
async fn a_slow_observation_resumes_the_request_without_blocking_another_bot() {
    let mut provider = Provider::start_with_observers(ObserverReplies::Scripted).await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("daemon/.metheus/metheus.sqlite3");
    let client = http_client();
    let daemon = start_memory_daemon(&db, &provider).await;
    let first = daemon.create(&client).await;
    let second = daemon.create(&client).await;
    let first = bot_id(&first);
    let second = bot_id(&second);
    record_catalog(&daemon, &client, &mut provider, first, CATALOG_ID).await;
    let mut stream = ReplyStream::new(daemon.send(&client, first, "Confirm the label").await);
    let (observer, chat) = observation_and_chat(&mut provider).await;
    // The live input fits with the observation and recent tail after activation.
    let pending_text = pressure_text(
        &chat,
        "More background for the catalog. ",
        OBSERVATION_PRESSURE,
    );
    chat_reply(chat, &mut stream, "Label confirmed").await;

    let mut pending = ReplyStream::new(daemon.send(&client, first, &pending_text).await);
    let mut other = ReplyStream::new(daemon.send(&client, second, "Independent request").await);
    let chat = tokio::select! {
        call = provider.next() => call,
        error = pending.expect("error") => panic!("the first Bot was refused before the independent request: {error}"),
    };
    chat.assert_model_messages(UNLISTED_MODEL, &[("user", "Independent request")]);
    chat_reply(chat, &mut other, "Independent reply").await;
    assert_waits_for_slow_worker(&mut provider, &mut pending).await;
    observer.text("The historical catalog was confirmed.").await;
    let chat = provider.next().await;
    let resumed = chat.last_message()["content"].as_str().unwrap();
    assert!(
        resumed == pending_text.trim(),
        "the complete held input must resume"
    );
    assert!(system_prompt(&chat).contains("The historical catalog was confirmed."));
    chat_reply(chat, &mut pending, "Catalog reply").await;
    daemon.stop().await;
}

async fn assert_waits_for_slow_worker(provider: &mut Provider, stream: &mut ReplyStream) {
    assert!(
        timeout(Duration::from_millis(700), async {
            tokio::select! {
                error = stream.expect("error") => panic!("held request failed before the worker replied: {error}"),
                _ = provider.next() => panic!("actor dispatched before the worker replied"),
            }
        })
        .await
        .is_err()
    );
}

#[tokio::test]
async fn observation_stops_before_interrupted_work_after_restart() {
    const INTERRUPTED: &str = "Check the unfinished swatch";
    let mut provider = Provider::start_with_observers(ObserverReplies::Scripted).await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("daemon/.metheus/metheus.sqlite3");
    let client = http_client();
    let daemon = start_memory_daemon(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let oldest = record_catalog(&daemon, &client, &mut provider, bot, CATALOG_ID).await;

    let interrupted = daemon.send(&client, bot, INTERRUPTED).await;
    let (observation, chat) = observation_and_chat(&mut provider).await;
    let original_transcript = transcript_sent_to_observer(&observation).to_owned();
    chat.assert_model_messages(
        UNLISTED_MODEL,
        &[
            ("user", &oldest),
            ("assistant", "Catalog label saved"),
            ("user", INTERRUPTED),
        ],
    );
    daemon.stop().await;
    drop((interrupted, observation, chat));

    let daemon = start_memory_daemon(&db, &provider).await;
    let later = "Later catalog label G7.".to_owned();
    let mut stream = ReplyStream::new(daemon.send(&client, bot, &later).await);
    let (observation, chat) = observation_and_chat(&mut provider).await;
    chat.assert_model_messages(
        UNLISTED_MODEL,
        &[
            ("user", &oldest),
            ("assistant", "Catalog label saved"),
            ("user", &later),
        ],
    );
    chat_reply(chat, &mut stream, "G7 recorded").await;
    daemon.stop().await;
    drop(observation);

    let daemon = start_memory_daemon(&db, &provider).await;
    let history = daemon.read(&client, bot).await;
    assert_eq!(history["messages"][2]["text"], INTERRUPTED);
    let recent = "Check the current catalog";
    let mut stream = ReplyStream::new(daemon.send(&client, bot, recent).await);
    let (observation, chat) = observation_and_chat(&mut provider).await;
    chat.assert_model_messages(
        UNLISTED_MODEL,
        &[
            ("user", &oldest),
            ("assistant", "Catalog label saved"),
            ("user", &later),
            ("assistant", "G7 recorded"),
            ("user", recent),
        ],
    );
    let input = transcript_sent_to_observer(&observation);
    assert_eq!(input, original_transcript);
    assert!(input.contains(&oldest));
    assert!(input.contains("Catalog label saved"));
    assert!(!input.contains(INTERRUPTED));
    assert!(!input.contains("Later catalog label G7"));
    chat_reply(chat, &mut stream, "Checked").await;

    let summary = "Historical catalog before the interrupted work";
    observation.text(summary).await;
    let (mut stream, chat) =
        request_with_summary(&daemon, &client, &mut provider, bot, summary).await;
    let through = &history["messages"][1]["id"];
    assert!(system_prompt(&chat).contains(&format!("through committed message {through} (")));
    chat_reply(chat, &mut stream, "Ready").await;

    // Fit the live notes beside the first summary and the unobserved tail.
    let notes = format!("Settled notes after the gap. {}", "catalog ".repeat(305));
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
    let db = directory.path().join("daemon/.metheus/metheus.sqlite3");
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
    let (mut stream, chat) =
        request_with_summary(&daemon, &client, &mut provider, saved, summary).await;
    chat_reply(chat, &mut stream, "Ready.").await;

    let mut stream = ReplyStream::new(
        daemon
            .send(&client, pending, "Check the second catalog.")
            .await,
    );
    let (held_observation, chat) = observation_and_chat(&mut provider).await;
    let pressure = pressure_text(
        &chat,
        "More background for the catalog. ",
        OBSERVATION_PRESSURE,
    );
    chat_reply(chat, &mut stream, "Checked.").await;
    let _held = daemon.send(&client, pending, &pressure).await;
    assert!(
        timeout(Duration::from_millis(80), provider.next())
            .await
            .is_err()
    );
    for id in [pending, saved] {
        let result = client
            .delete(format!("{}/bots/{id}", daemon.url))
            .send()
            .await
            .unwrap();
        assert_eq!(result.status(), reqwest::StatusCode::NO_CONTENT);
    }
    timeout(DEADLINE, held_observation.response.closed())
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
