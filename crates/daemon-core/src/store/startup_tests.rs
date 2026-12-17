use std::sync::{Arc, Mutex};

use rusqlite::Connection;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use uuid::Uuid;

use super::{Store, vault::CredentialKind};
use crate::approvals::Reason as ApprovalReason;
use crate::credential_requests::{Persistence, RequestDraft, RequestedField};
use crate::{approvals, credential_requests};

#[test]
fn library_submissions_follow_messages_but_deletion_outlives_the_bot() -> anyhow::Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let db = super::schema::open(file.path())?;
    db.execute_batch(
        "INSERT INTO bots(id, name) VALUES (zeroblob(16), 'Owner'), (randomblob(16), 'Other');
         INSERT INTO messages(id, bot_id, role, text, created_at) VALUES (1, zeroblob(16), 0, 'Upload', 100);
         INSERT INTO pending_library_submissions (message_id, bot_id, asset_id) VALUES (1, zeroblob(16), randomblob(16));",
    )?;
    assert!(
        db.execute(
            "INSERT INTO pending_library_submissions (message_id, bot_id, asset_id)
             SELECT 1, id, randomblob(16) FROM bots WHERE name = 'Other'",
            [],
        )
        .is_err()
    );
    drop(db);
    let db = super::schema::open(file.path())?;
    assert_eq!(
        db.query_row(
            "SELECT message_id FROM pending_library_submissions",
            [],
            |row| row.get::<_, i64>(0)
        )?,
        1
    );
    db.execute_batch(
        "BEGIN;
         INSERT INTO pending_library_deletions(bot_id) VALUES (zeroblob(16));
         DELETE FROM messages;
         DELETE FROM bots;
         COMMIT;",
    )?;
    drop(db);
    let db = super::schema::open(file.path())?;
    assert_eq!(
        db.execute("DELETE FROM pending_library_submissions", [])?,
        0
    );
    assert_eq!(
        db.execute(
            "DELETE FROM pending_library_deletions WHERE bot_id = zeroblob(16)",
            []
        )?,
        1
    );
    Ok(())
}

#[tokio::test]
async fn drain_waits_for_a_cancelled_callers_transaction_and_refuses_queued_work() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let (entered, busy) = oneshot::channel();
    let (release, resume) = std::sync::mpsc::channel();
    let worker = store.clone();
    let operation = tokio::spawn(async move {
        worker
            .with_connection(move |db| {
                let tx = db.transaction()?;
                tx.execute("CREATE TABLE committed (id INTEGER)", [])?;
                entered.send(()).unwrap();
                resume.recv()?;
                Ok(tx.commit()?)
            })
            .await
    });
    busy.await.unwrap();
    operation.abort();
    assert!(operation.await.unwrap_err().is_cancelled());
    let mut queued = std::pin::pin!(store.paired_devices());
    let mut drain = std::pin::pin!(store.drain());
    tokio::select! {
        biased;
        _ = &mut queued => panic!("a second operation entered the busy connection"),
        () = &mut drain => panic!("drain returned before the blocking worker"),
        () = tokio::task::yield_now() => {}
    }
    assert!(store.shutdown().storage_closed());
    release.send(()).unwrap();
    drain.await;
    assert_eq!(
        queued.await.err().unwrap().to_string(),
        "daemon_shutting_down"
    );
    let db = Connection::open(file.path()).unwrap();
    db.prepare("SELECT id FROM committed").unwrap();
}

#[tokio::test]
async fn storage_fails_closed_after_a_worker_panics() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let failure = store
        .with_connection::<()>(|db| {
            let _tx = db.transaction()?;
            panic!("simulate an interrupted Store update");
        })
        .await;
    assert!(failure.is_err());
    assert!(store.has_mcp_connections().is_err());
    assert!(store.paired_devices().await.is_err());
    store.drain().await;
}

fn release_request(id: Uuid, bot: Uuid) -> RequestDraft {
    RequestDraft {
        id,
        bot,
        kind: CredentialKind::ApiToken,
        persistence: Persistence::Ephemeral,
        label: "Release API".into(),
        reason: "Read release notes".into(),
        url: None,
        suggested_name: None,
        allowed_hosts: Vec::new(),
        fields: vec![RequestedField {
            name: "custom".into(),
            label: "Custom".into(),
            placeholder: None,
            requested_public: true,
        }],
    }
}

#[tokio::test]
async fn requests_without_a_live_scope_stay_vault_only_through_restart() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Release Bot".to_owned()).await.unwrap();
    let id = Uuid::new_v4();
    let (response, _waiter) = oneshot::channel();
    let admission = store
        .record_credential_request(
            release_request(id, bot.id),
            Arc::new(Mutex::new(false)),
            None,
            None,
            response,
        )
        .await
        .unwrap();
    assert!(matches!(admission, credential_requests::Admission::Started));
    let pending = store
        .pending_credential_requests(bot.id)
        .await
        .unwrap()
        .unwrap();
    let mut expected = serde_json::to_value(&pending[0]).unwrap();
    assert_eq!(expected["persistence"], "vault");
    assert_eq!(expected["vaultOnly"], true);
    assert_eq!(
        expected["fields"],
        json!([
            {"name":"custom", "label":"Custom", "secret":true},
            {"name":"token", "secret":true}
        ])
    );
    drop(store);

    let store = Store::open(file.path()).unwrap();
    let events = store.events_after(bot.id, 0).await.unwrap();
    let mut requests = events
        .iter()
        .filter(|event| event.name == "credential_request")
        .map(|event| serde_json::from_str::<Value>(&event.data).unwrap());
    assert_eq!(requests.next(), Some(expected.clone()));
    expected["status"] = json!("stale");
    assert_eq!(requests.next(), Some(expected));
    assert!(requests.next().is_none());
}

#[tokio::test]
async fn startup_recovery_rolls_back_on_publication_failure_and_retries() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Release Bot".to_owned()).await.unwrap();
    let approval = Uuid::new_v4();
    let credential = Uuid::new_v4();
    let (approval_response, _approval_waiter) = oneshot::channel();
    assert!(
        store
            .record_pending_approval(
                approvals::Event {
                    id: approval,
                    bot: bot.id,
                    bot_name: bot.name,
                    target: "Daemon".into(),
                    tool: "write_file".to_owned(),
                    operation: "Write release notes".to_owned(),
                    status: approvals::Status::Pending,
                    reason: ApprovalReason::Legacy("Approval required.".to_owned()),
                    resolution: None,
                    display: None,
                    credential_detail: None,
                    outcome_unknown: None,
                },
                None,
                crate::approvals::Check::database(|_| Ok(true)),
                approval_response,
            )
            .await
            .unwrap()
    );
    let (credential_response, _credential_waiter) = oneshot::channel();
    assert!(matches!(
        store
            .record_credential_request(
                release_request(credential, bot.id),
                Arc::new(Mutex::new(false)),
                None,
                None,
                credential_response,
            )
            .await
            .unwrap(),
        credential_requests::Admission::Started
    ));
    drop(store);

    let db = Connection::open(file.path()).unwrap();
    let cursor: i64 = db
        .query_row("SELECT max(id) FROM conversation_events", [], |row| {
            row.get(0)
        })
        .unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_publication BEFORE INSERT ON conversation_events
         WHEN NEW.name = 'item' AND json_extract(NEW.data, '$.credentialRequest.status') = 'stale'
         BEGIN SELECT RAISE(ABORT, 'publication failed'); END;",
    )
    .unwrap();
    let error = Store::open(file.path()).err().expect("startup should fail");
    let super::schema::OpenError::OpenFailed(error) = error else {
        panic!("unexpected startup error: {error}");
    };
    assert!(
        matches!(
            error.downcast_ref::<rusqlite::Error>(),
            Some(rusqlite::Error::SqliteFailure(_, Some(message))) if message == "publication failed"
        ),
        "unexpected startup error: {error:#}"
    );
    let published: i64 = db
        .query_row(
            "SELECT count(*) FROM conversation_events WHERE id > ?1",
            [cursor],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(published, 0, "failed recovery must publish no events");
    super::schema::open(file.path()).expect("schema open must succeed while recovery is blocked");

    db.execute_batch("DROP TRIGGER fail_publication;").unwrap();
    let store = Store::open(file.path()).expect("startup should retry recovery");
    let events = store.events_after(bot.id, cursor).await.unwrap();
    let event_names: Vec<_> = events.iter().map(|event| event.name.as_str()).collect();
    assert_eq!(
        event_names,
        [approvals::EVENT, "item", credential_requests::EVENT, "item"]
    );
    let payloads: Vec<Value> = events
        .iter()
        .map(|event| serde_json::from_str(&event.data).unwrap())
        .collect();
    for (event, id) in [(&payloads[0], approval), (&payloads[2], credential)] {
        assert_eq!(event["id"], json!(id));
        assert_eq!(event["status"], "stale");
    }
    let snapshot =
        serde_json::to_value(store.conversation_snapshot(bot.id).await.unwrap().unwrap()).unwrap();
    let items = [&payloads[1], &payloads[3]];
    assert_eq!(snapshot["items"], json!(items));
    for item in items {
        assert_eq!(item["settled"], true);
    }
    assert_eq!(payloads[1]["approval"], payloads[0]);
    assert_eq!(payloads[0]["reason"], "Approval required.");
    assert_eq!(
        payloads[0]["resolution"]["code"],
        "approval_interrupted_by_restart"
    );
    assert_eq!(payloads[3]["credentialRequest"], payloads[2]);
}

#[tokio::test]
async fn pending_card_and_computer_help_share_the_timeline_across_restart() -> anyhow::Result<()> {
    use crate::store::timeline::{ComputerHelp, HelpReason, HelpStatus};

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("daemon.db");
    std::fs::File::create(&path)?;
    let db = super::schema::open(&path)?;
    let bot = Uuid::nil();
    let id = Uuid::new_v4();
    let cards = json!([{
        "kind": "bot_card", "id": id, "summary": "Approve draft",
        "responses": [{"componentId": "root", "groupId": "confirm", "blocking": true, "lifetime": "single_use"}],
        "catalogVersion": crate::cards::catalog_version(), "revision": 1, "messages": [
            {"version": "1.0", "createSurface": {"surfaceId": id, "catalogId": "https://metheus.app/bot-card/v1"}},
            {"version": "1.0", "updateComponents": {"surfaceId": id, "components": [
                {"id": "root", "component": "Button", "child": "label", "action": {"event": {"name": "confirm"}}},
                {"id": "label", "component": "Text", "text": "Confirm"}
            ]}},
            {"version": "1.0", "updateDataModel": {"surfaceId": id, "path": "/", "value": {}}}
        ]
    }]);
    db.execute_batch(
        "INSERT INTO bots (id, name) VALUES (zeroblob(16), 'Bot');
         INSERT INTO messages VALUES (1, zeroblob(16), 0, 'Review this', 1704110400000);
         INSERT INTO messages VALUES (2, zeroblob(16), 1, 'Ready', 1704110401000);
         INSERT INTO conversation_timeline (position, bot_id, kind, message_id, settled)
         VALUES (4, zeroblob(16), 'message', 1, 1), (7, zeroblob(16), 'message', 2, 0);
         INSERT INTO conversation_timeline (position, bot_id, kind, item_id, data, settled)
         VALUES (12, zeroblob(16), 'approval', 'deleted', '{}', 1);
         DELETE FROM conversation_timeline WHERE position = 12;",
    )?;
    db.execute(
        "INSERT INTO message_cards VALUES (2, ?1)",
        [cards.to_string()],
    )?;
    db.execute(
        "INSERT INTO card_requests (message_id, card_id, group_id, item_key, blocking, repeatable)
         VALUES (2, ?1, 'confirm', '', 1, 0)",
        [id.as_bytes()],
    )?;
    drop(db);

    let store = Store::open(&path)?;
    store
        .computer_help(
            bot,
            ComputerHelp {
                id: Uuid::new_v4(),
                reason: HelpReason::Verification,
                status: HelpStatus::Pending,
            },
        )
        .await?;
    let snapshot = serde_json::to_value(store.conversation_snapshot(bot).await?)?;
    assert!(snapshot["bot"].get("avatar").is_none());
    let items = &snapshot["items"];
    assert_eq!(items[0]["position"], "4");
    assert_eq!(items[0]["message"]["text"], "Review this");
    assert_eq!(items[1]["position"], "7");
    assert_eq!(items[1]["message"]["cards"][0]["id"], json!(id));
    assert_eq!(items[1]["cardStates"][0]["outcome"], "pending");
    assert_eq!(items[1]["settled"], false);
    assert_eq!(items[2]["position"], "13");
    assert_eq!(items[2]["kind"], "computer_help");
    assert_eq!(items[2]["help"]["status"], "pending");
    drop(store);

    let store = Store::open(&path)?;
    let recovered = serde_json::to_value(store.conversation_snapshot(bot).await?)?;
    assert_eq!(recovered["items"][1], items[1]);
    assert_eq!(recovered["items"][2]["help"]["status"], "stale");
    assert_eq!(recovered["items"][2]["settled"], true);
    drop(store);
    Ok(())
}

#[tokio::test]
async fn reopening_keeps_pins_and_appends_new_bots_in_home() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("daemon.db");
    std::fs::File::create(&path)?;
    let db = super::schema::open(&path)?;
    db.execute_batch(
        "INSERT INTO bots (id, name, position, pin_position) VALUES
         (randomblob(16), 'A', 4, NULL), (randomblob(16), 'B', 1, 2),
         (randomblob(16), 'C', 3, NULL), (randomblob(16), 'D', 2, 1);",
    )?;
    drop(db);

    let store = Store::open(&path)?;
    store.create_bot("Aardvark".into()).await?;
    let bots = store.list_bots().await?;
    assert_eq!(
        bots.iter()
            .map(|b| (b.name.as_str(), b.pinned, b.space))
            .collect::<Vec<_>>(),
        [
            ("D", true, None),
            ("B", true, None),
            ("C", false, None),
            ("A", false, None),
            ("Aardvark", false, None)
        ]
    );
    Ok(())
}
