use std::sync::{Arc, Mutex};

use rusqlite::Connection;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use uuid::Uuid;

use super::{Store, vault::CredentialKind};
use crate::approvals::Reason as ApprovalReason;
use crate::credential_requests::{Persistence, RequestDraft, RequestedField};
use crate::{approvals, credential_requests};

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
