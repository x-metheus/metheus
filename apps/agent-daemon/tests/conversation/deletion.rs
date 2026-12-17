use std::fs;

use base64::Engine;
use metheus_daemon_core::instance::LIBRARY_ASSETS;
use metheus_protocol::Health;
use reqwest::StatusCode;
use tokio::time::timeout;

use super::host_tools::pair;
use super::{
    BOOTSTRAP_KEY, DEADLINE, Daemon, MODEL, Provider, ReplyStream, bot_id, chat_reply, daemon_home,
    http_client, json, recall_status, unauthenticated_client,
};

#[tokio::test]
async fn paired_desktops_receive_bot_list_changes_with_and_without_previews() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let provider = Provider::start().await;
    let daemon = Daemon::start(&db, &provider).await;
    let writer = unauthenticated_client();
    let reader = unauthenticated_client();
    let health: Health = reader
        .get(format!("{}/health", daemon.url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        health.protocol_version >= 17,
        "Bot list sync requires protocol 17"
    );
    let first = pair(&daemon, &writer, "Writer").await;
    let second = pair(&daemon, &reader, "Reader").await;
    let existing = daemon.create(&writer).await;
    let mut conversation = daemon.events(&reader, bot_id(&existing), 0).await;
    let mut plain = daemon.notifications(&writer, &first).await;
    let mut previews = ReplyStream::new(
        reader
            .get(format!("{}/conversations/events", daemon.url))
            .bearer_auth(&second)
            .header(metheus_protocol::conversation::PREVIEWS_HEADER, "1")
            .send()
            .await
            .unwrap(),
    );
    previews.expect("caught_up").await;
    assert_eq!(
        previews.expect("conversation_previews").await[0]["bot"],
        existing["id"]
    );

    let bots = format!("{}/bots", daemon.url);
    let created = writer
        .post(&bots)
        .bearer_auth(&first)
        .json(&json!({"name": "New"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);
    let created: serde_json::Value = created.json().await.unwrap();
    for stream in [&mut previews, &mut plain] {
        assert_eq!(stream.expect("bot_list_changed").await, json!(null));
        assert_eq!(stream.cursor, None);
    }
    assert_eq!(
        previews.expect("conversation_previews").await[0]["bot"],
        created["id"]
    );

    let edited = writer
        .patch(format!("{bots}/{}", bot_id(&existing)))
        .bearer_auth(&first)
        .json(&json!({"name": "Still open"}))
        .send()
        .await
        .unwrap();
    assert_eq!(edited.status(), StatusCode::OK);
    assert_eq!(conversation.expect("bot").await["name"], "Still open");
    for stream in [&mut plain, &mut previews] {
        assert_eq!(stream.expect("bot_profile_changed").await, existing["id"]);
    }

    let spaces = format!("{}/spaces", daemon.url);
    let read_list = async |url: &str| {
        reader
            .get(url)
            .bearer_auth(&second)
            .send()
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap()
    };
    let mut expected_spaces = Vec::new();
    for name in ["   ", "  Work ", "Work"] {
        let response = writer
            .post(&spaces)
            .bearer_auth(&first)
            .json(&json!({"name": name}))
            .send()
            .await
            .unwrap();
        if name.trim().is_empty() {
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            continue;
        }
        assert_eq!(response.status(), StatusCode::CREATED);
        let space = response.json::<serde_json::Value>().await.unwrap();
        assert_eq!(space["name"], "Work");
        for stream in [&mut plain, &mut previews] {
            assert_eq!(stream.expect("bot_list_changed").await, json!(null));
        }
        expected_spaces.push(space);
        assert_eq!(read_list(&spaces).await, json!(expected_spaces));
    }
    assert_ne!(expected_spaces[0]["id"], expected_spaces[1]["id"]);
    let work = format!("{spaces}/{}", expected_spaces[0]["id"].as_str().unwrap());
    for name in ["  ", "  Projects  "] {
        let response = writer
            .patch(&work)
            .bearer_auth(&first)
            .json(&json!({"name": name}))
            .send()
            .await
            .unwrap();
        if name.trim().is_empty() {
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            continue;
        }
        assert_eq!(response.status(), StatusCode::OK);
        expected_spaces[0]["name"] = json!("Projects");
        assert_eq!(
            response.json::<serde_json::Value>().await.unwrap(),
            expected_spaces[0]
        );
        for stream in [&mut plain, &mut previews] {
            assert_eq!(stream.expect("bot_list_changed").await, json!(null));
        }
        assert_eq!(read_list(&spaces).await, json!(expected_spaces));
    }

    let pinned = writer
        .patch(format!("{bots}/{}", bot_id(&created)))
        .bearer_auth(&first)
        .json(&json!({
            "pin": {"kind": "pin"},
            "space": {"kind": "space", "id": expected_spaces[0]["id"]}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(pinned.status(), StatusCode::OK);
    let mut expected = created.clone();
    expected["pinned"] = json!(true);
    expected["space"] = expected_spaces[0]["id"].clone();
    assert_eq!(pinned.json::<serde_json::Value>().await.unwrap(), expected);
    for stream in [&mut plain, &mut previews] {
        assert_eq!(stream.expect("bot_profile_changed").await, created["id"]);
    }
    let list = read_list(&bots).await;
    assert_eq!(list[0], expected);
    assert_eq!(list[1]["name"], "Still open");

    let deleted = writer
        .delete(&work)
        .bearer_auth(&first)
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    for stream in [&mut plain, &mut previews] {
        assert_eq!(stream.expect("bot_list_changed").await, json!(null));
    }
    assert_eq!(read_list(&spaces).await, json!([expected_spaces[1]]));
    expected.as_object_mut().unwrap().remove("space");
    assert_eq!(read_list(&bots).await[0], expected);

    let bot_url = format!("{bots}/{}", bot_id(&existing));
    let receipt: serde_json::Value = writer
        .post(format!("{bot_url}/uploads?target=library"))
        .bearer_auth(&first)
        .header("idempotency-key", uuid::Uuid::new_v4().to_string())
        .header(
            "x-metheus-filename",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode("inventory.md"),
        )
        .body("# Inventory\n\nShip the persimmons to Shanghai.")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    // Upload, parser claim and completed indexing are separate commits.
    for revision in 1..=3 {
        for stream in [&mut plain, &mut previews] {
            assert_eq!(
                stream.expect("library_changed").await,
                json!({"bot_id": existing["id"], "library_revision": revision})
            );
            assert_eq!(stream.cursor, None);
        }
    }
    let page = read_list(&format!("{bot_url}/library")).await;
    assert_eq!(page["library_revision"], 3);
    assert_eq!(page["items"][0]["document_id"], receipt["document_id"]);
    assert_eq!(page["items"][0]["parse_status"], "ready");

    let deleted = writer
        .delete(bot_url)
        .bearer_auth(&first)
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    for stream in [&mut plain, &mut previews] {
        let events = [stream.next().await.unwrap(), stream.next().await.unwrap()];
        assert!(events.contains(&("bot_list_changed".into(), json!(null))));
        assert!(events.contains(&(
            "library_changed".into(),
            json!({"bot_id": existing["id"], "library_revision": 4})
        )));
        assert_eq!(stream.cursor, None);
    }
    assert!(conversation.next().await.is_none());
    daemon.stop().await;
}

#[tokio::test]
async fn paired_desktops_can_retry_an_exhausted_deletion_without_repeating_either_cleanup() {
    use std::time::Duration;

    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let provider = Provider::start().await;
    let daemon = Daemon::start(&db, &provider).await;
    let writer = unauthenticated_client();
    let reader = unauthenticated_client();
    let first = pair(&daemon, &writer, "Writer").await;
    let second = pair(&daemon, &reader, "Reader").await;
    let existing = daemon.create(&writer).await;
    let bot = bot_id(&existing);
    let url = format!("{}/bot-deletions", daemon.url);
    let retry = format!("{url}/{bot}/retry");
    let pending = async || {
        reader
            .get(&url)
            .bearer_auth(&second)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap()
    };
    let delete = async || {
        writer
            .delete(format!("{}/bots/{bot}", daemon.url))
            .bearer_auth(&first)
            .send()
            .await
            .unwrap()
            .status()
    };
    let main = rusqlite::Connection::open(&db).unwrap();
    main.execute_batch(
        "CREATE TRIGGER reject_marker BEFORE INSERT ON pending_library_deletions
                        BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
    )
    .unwrap();
    assert!(delete().await.is_server_error());
    assert_eq!(pending().await, json!([]));
    main.execute_batch("DROP TRIGGER reject_marker").unwrap();
    drop(main);

    let profile = daemon_home(&db).join("chromium").join(bot);
    fs::create_dir_all(profile.parent().unwrap()).unwrap();
    fs::write(&profile, b"not a directory").unwrap();
    let assets = daemon_home(&db).join(LIBRARY_ASSETS).join(bot);
    fs::create_dir_all(assets.parent().unwrap()).unwrap();
    fs::write(&assets, b"not a directory").unwrap();
    assert_eq!(delete().await, StatusCode::NO_CONTENT);
    // Only the Library fault is transient. The automatic worker must finish
    // that half even though the profile fault persists until manual retry.
    fs::remove_file(&assets).unwrap();
    fs::create_dir(&assets).unwrap();
    assert_eq!(pending().await, json!([{"bot": bot, "state": "cleaning"}]));
    timeout(DEADLINE, async {
        while pending().await != json!([{"bot": bot, "state": "failed"}]) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    assert!(!assets.exists());
    fs::create_dir(&assets).unwrap();
    fs::remove_file(&profile).unwrap();
    fs::create_dir(&profile).unwrap();
    let request = |token: &str| reader.post(&retry).bearer_auth(token).send();
    let (a, b) = tokio::join!(request(&first), request(&second));
    for response in [a, b] {
        assert_eq!(response.unwrap().status(), StatusCode::NO_CONTENT);
    }
    timeout(DEADLINE, async {
        while pending().await != json!([]) {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    assert!(!profile.exists());
    fs::create_dir(&profile).unwrap();
    assert_eq!(
        request(&second).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(pending().await, json!([]));
    assert!(profile.exists());
    assert!(assets.exists());
    daemon.stop().await;
}

#[tokio::test]
async fn deleting_an_active_bot_closes_its_streams_and_stops_its_subagent() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let client = http_client();
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let survivor = daemon.create(&client).await;
    let survivor = bot_id(&survivor);

    let mut active = ReplyStream::new(daemon.send(&client, bot, "Check the first swatch.").await);
    let prompt = "Inspect swatch A.";
    provider
        .next()
        .await
        .tools(&[(
            "delegate",
            "task",
            json!({"description": "Read first swatch", "prompt": prompt}),
        )])
        .await;
    let first = provider.next().await;
    let second = provider.next().await;
    let (root, child) = if first.last_message()["role"] == "tool" {
        (first, second)
    } else {
        (second, first)
    };
    assert!(child.last_message().to_string().contains(prompt));

    let mut queued = ReplyStream::new(daemon.send(&client, bot, "Check the next swatch.").await);
    let history = daemon.read(&client, bot).await;
    let queued_id = history["messages"][1]["id"].as_i64().unwrap();
    let snapshot = daemon.snapshot(&client, bot).await;
    let cursor = snapshot["cursor"].as_str().unwrap().parse().unwrap();
    let mut events = daemon.events(&client, bot, cursor).await;
    assert_eq!(snapshot["provisional"], serde_json::json!([]));

    let mut other = ReplyStream::new(daemon.send(&client, survivor, "Record violet.").await);
    let other_call = provider.next().await;
    other_call.assert_messages(&[("user", "Record violet.")]);
    // A failure after the main commit must not prevent runtime or profile teardown.
    let profile = daemon_home(&db).join("chromium").join(bot);
    let assets = daemon_home(&db).join(LIBRARY_ASSETS).join(bot);
    fs::create_dir_all(&profile).unwrap();
    fs::create_dir_all(&assets).unwrap();
    fs::write(assets.join("upload"), b"private").unwrap();
    let knowledge = daemon_home(&db).join("knowledge.db");
    let library = rusqlite::Connection::open(&knowledge).unwrap();
    library
        .execute(
            "INSERT INTO library_revisions VALUES (?1, 1)",
            [uuid::Uuid::parse_str(bot).unwrap().as_bytes()],
        )
        .unwrap();
    library
        .execute_batch(
            "CREATE TRIGGER interrupt_cleanup BEFORE DELETE ON library_revisions
                           BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )
        .unwrap();
    drop(library);
    let url = format!("{}/bots/{bot}", daemon.url);
    let response = client.delete(&url).send().await.unwrap();
    assert!(!profile.exists());
    assert!(assets.join("upload").exists());
    let pending = client
        .get(format!("{}/bot-deletions", daemon.url))
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    assert_eq!(pending, json!([{"bot": bot, "state": "cleaning"}]));
    // Startup may retry only the Library half, never this replacement profile.
    fs::create_dir(&profile).unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    timeout(DEADLINE, async {
        root.response.closed().await;
        child.response.closed().await;
    })
    .await
    .expect("deletion cancels the root and delegated provider calls");
    assert!(active.next().await.is_none(), "active POST stream closes");
    assert!(queued.next().await.is_none(), "queued POST stream closes");
    assert!(events.next().await.is_none(), "Conversation stream closes");
    chat_reply(other_call, &mut other, "Violet recorded.").await;
    let surviving_history = daemon.read(&client, survivor).await;
    assert_eq!(
        client.delete(url).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    daemon.stop().await;

    let library = rusqlite::Connection::open(&knowledge).unwrap();
    library
        .execute_batch("DROP TRIGGER interrupt_cleanup")
        .unwrap();
    drop(library);
    let daemon = Daemon::start(&db, &provider).await;
    assert!(!assets.exists());
    assert!(profile.exists());
    assert_eq!(
        client
            .get(format!("{}/bot-deletions", daemon.url))
            .send()
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap(),
        json!([])
    );
    let library = rusqlite::Connection::open(&knowledge).unwrap();
    assert_eq!(
        library
            .query_row("SELECT count(*) FROM library_revisions", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    drop(library);
    let url = format!("{}/bots/{bot}", daemon.url);
    for path in [url.clone(), format!("{url}/events")] {
        assert_eq!(
            client.get(path).send().await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
    }
    let retry = client
        .post(format!("{url}/work/{queued_id}/retry"))
        .send()
        .await
        .unwrap();
    assert_eq!(retry.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        daemon.send(&client, bot, "Still there?").await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(daemon.read(&client, survivor).await, surviving_history);
    let mut follow_up = ReplyStream::new(daemon.send(&client, survivor, "Which color?").await);
    let call = provider.next().await;
    call.assert_messages(&[
        ("user", "Record violet."),
        ("assistant", "Violet recorded."),
        ("user", "Which color?"),
    ]);
    chat_reply(call, &mut follow_up, "Violet.").await;
    daemon.stop().await;
}

#[tokio::test]
#[ignore = "requires the verified Recall model in METHEUS_AGENT_RECALL_TEST_MODEL_DIR"]
async fn deleted_originals_disappear_from_cross_bot_recall_and_stay_gone_after_restart() {
    let model = std::env::var_os("METHEUS_AGENT_RECALL_TEST_MODEL_DIR")
        .expect("provide the pinned Recall model directory");
    check_cross_bot_deletion(Some(model)).await;
}

#[tokio::test]
async fn deleting_one_library_preserves_other_bots_and_lexical_recall() {
    check_cross_bot_deletion(None).await;
}

async fn check_cross_bot_deletion(model: Option<std::ffi::OsString>) {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let client = http_client();
    let command = |provider: &Provider| {
        let mut command = Daemon::command(&db, provider);
        command
            .env("METHEUS_AGENT_MODEL", MODEL)
            .env("OPENAI_API_KEY", BOOTSTRAP_KEY);
        if let Some(model) = &model {
            command.env("METHEUS_AGENT_RECALL_MODEL_DIR", model);
        }
        command
    };
    let daemon = Daemon::launch(command(&provider)).await;
    if model.is_some() {
        recall_status(&client, &daemon, "ready").await;
    }
    let deleted = daemon.create(&client).await;
    let deleted = bot_id(&deleted);
    let survivor = daemon.create(&client).await;
    let survivor = bot_id(&survivor);
    let reader = daemon.create(&client).await;
    let reader = bot_id(&reader);
    let token = super::host_tools::pair(&daemon, &client, "Catalog").await;
    for (bot, text) in [
        (deleted, "Label CAT-1849 was on the old catalog."),
        (survivor, "The replacement catalog uses CAT-1849."),
    ] {
        let file = super::attachments::stage(
            &daemon,
            &client,
            bot,
            &token,
            "目录-CAT-1849.txt",
            "Private catalog code: cobalt-667",
        )
        .await;
        let mut stream = ReplyStream::new(
            super::attachments::send(
                &daemon,
                &client,
                bot,
                json!({"text":text,"attachments":[file]}),
            )
            .await,
        );
        chat_reply(provider.next().await, &mut stream, "Catalog recorded.").await;
    }

    let assets = daemon_home(&db).join(LIBRARY_ASSETS);
    for owner in [deleted, survivor] {
        fs::create_dir_all(assets.join(owner)).unwrap();
        fs::write(assets.join(owner).join("catalog"), b"CAT-1849").unwrap();
    }
    let before = lookup_reference(&daemon, &client, &mut provider, reader, "catalog-before").await;
    assert_eq!(before.len(), 2);
    let removed = before.iter().find(|hit| hit["bot_id"] == deleted).unwrap();
    let removed_message = removed["message_id"].as_i64().unwrap();
    let kept = before
        .into_iter()
        .find(|hit| hit["bot_id"] == survivor)
        .unwrap();
    let response = client
        .delete(format!("{}/bots/{deleted}", daemon.url))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(!assets.join(deleted).exists());
    assert_eq!(
        fs::read(assets.join(survivor).join("catalog")).unwrap(),
        b"CAT-1849"
    );
    let after = lookup_reference(&daemon, &client, &mut provider, reader, "catalog-after").await;
    assert_eq!(after, std::slice::from_ref(&kept));
    daemon.stop().await;

    let fixture = rusqlite::Connection::open(&db).unwrap();
    let still_indexed: bool = fixture
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM recall_vectors WHERE message_id = ?1)",
            [removed_message],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!still_indexed, "the deleted original's vector was removed");
    drop(fixture);
    let daemon = Daemon::launch(command(&provider)).await;
    if model.is_some() {
        recall_status(&client, &daemon, "ready").await;
    }
    let after_restart =
        lookup_reference(&daemon, &client, &mut provider, reader, "catalog-restarted").await;
    assert_eq!(after_restart, [kept]);
    daemon.stop().await;
}

async fn lookup_reference(
    daemon: &Daemon,
    client: &reqwest::Client,
    provider: &mut Provider,
    reader: &str,
    call_id: &str,
) -> Vec<serde_json::Value> {
    let mut stream = ReplyStream::new(
        daemon
            .send(client, reader, "Which other Bot discussed CAT-1849?")
            .await,
    );
    let call = provider.next().await;
    let call = super::tool_discovery_search::load_native(provider, call, "library_search").await;
    let search_id = format!("search_{call_id}");
    call.tools(&[
        (
            call_id,
            "recall",
            json!({"query": "CAT-1849", "scope": "source_bot"}),
        ),
        (
            &search_id,
            "library_search",
            json!({"query": "目录", "scope": "source_bot"}),
        ),
    ])
    .await;
    let call = provider.next().await;
    assert!(!call.body.to_string().contains("cobalt-667"));
    let mut output: serde_json::Value =
        serde_json::from_str(&super::library_tools::output(&call, call_id)).unwrap();
    let page: serde_json::Value =
        serde_json::from_str(&super::library_tools::output(&call, &search_id)).unwrap();
    chat_reply(call, &mut stream, "Catalog checked.").await;
    let serde_json::Value::Array(matches) = output["messages"].take() else {
        panic!("Recall must return original message matches: {output}");
    };
    let hits = page["hits"].as_array().unwrap();
    assert_eq!(hits.len(), matches.len());
    for message in &matches {
        let hit = hits
            .iter()
            .find(|h| h["bot_id"] == message["bot_id"])
            .unwrap();
        assert_eq!(hit["document_id"], message["attachments"][0]["id"]);
        assert_eq!(hit["source_message_ids"], json!([message["message_id"]]));
        assert_eq!(
            hit["source_message_created_at"],
            json!([message["created_at"]])
        );
    }
    matches
}
