use std::sync::{Arc, Mutex};

use rusqlite::Connection;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use uuid::Uuid;

use super::Store;
use crate::approvals::Reason as ApprovalReason;
use crate::{approvals, credential_requests};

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
                credential_requests::Event {
                    id: credential,
                    bot: bot.id,
                    status: credential_requests::Status::Pending,
                    request: serde_json::from_value(json!({
                        "kind": "api_token",
                        "persistence": "vault",
                        "label": "Release API",
                        "reason": "Read release notes",
                        "fields": [{"name": "token", "label": "Token", "secret": true}],
                    }))
                    .unwrap(),
                    fulfillment: None,
                },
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
        .query_row("SELECT max(id) FROM conversation_events", [], |row| row.get(0))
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
        [
            approvals::EVENT,
            "item",
            credential_requests::EVENT,
            "item"
        ]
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
