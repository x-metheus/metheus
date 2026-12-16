use std::fs;

use anyhow::Result;
use serde_json::json;
use uuid::Uuid;

use super::{MemoryWrite, Store, UserMessageSource};

#[tokio::test]
async fn deleting_a_bot_overwrites_its_records_but_keeps_shared_facts_and_other_conversations()
-> Result<()> {
    let directory = tempfile::tempdir()?;
    let file = tempfile::NamedTempFile::new_in(&directory)?;
    let store = Store::open(file.path())?;
    let bot = Uuid::nil();
    store
        .with_connection(|db| {
            let tx = db.transaction()?;
            tx.execute_batch(PRIVATE_RECORDS)?;
            Ok(tx.commit()?)
        })
        .await?;
    let fact = serde_json::from_value(json!({
        "key": "facts.address", "value": "17 Elm Lane", "evidence": "I live at 17 Elm Lane."
    }))?;
    assert!(matches!(
        store
            .remember(UserMessageSource { bot, message_id: 1 }, fact)
            .await?,
        MemoryWrite::Applied
    ));
    let other = store.create_bot("Other Bot".into()).await?.id;
    let repeated = "The parcel arrives on Tuesday.";
    for id in [bot, other] {
        store
            .commit_reply(
                id,
                Uuid::new_v4(),
                repeated.into(),
                None,
                Default::default(),
            )
            .await?;
    }

    // Populate recall_fts with the Bot's private messages so deletion must also clear FTS5 shadow tables.
    let fts_hits = store
        .search_recall(
            crate::recall::RecallScope {
                bot_id: bot,
                through: i64::MAX,
            },
            crate::recall::LookupScope::CurrentBot,
            "private-message".into(),
            None,
        )
        .await?;
    assert!(!fts_hits.is_empty(), "recall_fts indexed private-message");

    let before = fs::read(file.path())?;
    for marker in [
        "name",
        "duties",
        "avatar",
        "message",
        "reply",
        "attachment",
        "overflow",
        "filename",
        "vector",
        "card",
        "revision",
        "action",
        "response",
        "event",
        "work",
        "delegation",
        "timeline",
        "approval",
        "credential",
        "observation",
        "reflection",
        "report",
        "evidence",
        "task",
        "instructions",
        "finding",
        "autonomous",
        "trigger",
        "precheck",
        "run",
        "failure",
        "guard",
        "receipt",
    ] {
        let marker = format!("private-{marker}");
        assert!(contains(&before, &marker), "fixture missing {marker}");
    }
    assert!(store.delete_bot(bot).await?);

    // Inspect the database and any sidecars before closing the connection or writing again.
    for entry in fs::read_dir(&directory)? {
        let path = entry?.path();
        if path.is_file() {
            let bytes = fs::read(&path)?;
            assert!(!contains(&bytes, "private-"), "deleted content in {path:?}");
        }
    }
    assert_eq!(store.inspect_memory(None).await?[0]["value"], "17 Elm Lane");
    assert_eq!(
        store.conversation(other).await?.unwrap().messages[0].text,
        repeated
    );
    Ok(())
}

fn contains(bytes: &[u8], text: &str) -> bool {
    bytes
        .windows(text.len())
        .any(|window| window == text.as_bytes())
}

// zeroblob(16) is the deleted Bot's nil UUID. Give each copy its own marker so a
// surviving derived record can't be mistaken for the shared fact or repeated text.
const PRIVATE_RECORDS: &str = r#"
INSERT INTO bots (id, name, duties, avatar)
    VALUES (zeroblob(16), 'private-name', 'private-duties',
        '{"seed":"private-avatar","style":"metheus","palette":"blue","colors":{},"variants":{},"personality":"calm"}');
INSERT INTO messages (id, bot_id, role, text, created_at) VALUES
    (1, zeroblob(16), 0, 'I live at 17 Elm Lane. private-message', 1000),
    (2, zeroblob(16), 1, 'private-reply', 2000),
    (3, zeroblob(16), 0, 'Confirmed', 3000);
INSERT INTO attachments VALUES (zeroblob(16), 'private-filename', 'text/plain',
    CAST('private-attachment' || zeroblob(16384) || 'private-overflow' AS BLOB));
INSERT INTO message_attachments VALUES (1, 0, zeroblob(16));
INSERT INTO recall_vectors VALUES (1, 'v1', CAST('private-vector' AS BLOB));
INSERT INTO message_cards VALUES (2, '[{"kind":"bot_card","id":"c","revision":2,"title":"private-card"}]');
INSERT INTO bot_card_revisions VALUES ('c', 1, 'private-revision', '[]');
INSERT INTO card_responses (message_id, bot_id, request_id, response)
    VALUES (3, zeroblob(16), zeroblob(16), 'private-response');
INSERT INTO card_requests (message_id, card_id, group_id, item_key, blocking, repeatable, response_id)
    VALUES (2, zeroblob(16), 'private-action', '', 1, 0, 3);
INSERT INTO conversation_events (bot_id, name, data) VALUES (zeroblob(16), 'committed', 'private-event');
INSERT INTO conversation_work (message_id, status, problem) VALUES (1, 'failed', 'private-work');
INSERT INTO conversation_delegations (bot_id, agent, request, message_id)
    VALUES (zeroblob(16), 'worker', 'private-delegation', 1);
INSERT INTO conversation_timeline (bot_id, kind, item_id, data, settled)
    VALUES (zeroblob(16), 'approval', 'a', 'private-timeline', 0);
INSERT INTO pending_bot_approvals VALUES (zeroblob(16), zeroblob(16), 'private-approval');
INSERT INTO pending_credential_requests VALUES (zeroblob(16), zeroblob(16), 'private-credential');
INSERT INTO memory_observations VALUES (zeroblob(16), 0, 1, 'private-observation', 1);
INSERT INTO memory_staged_reflections VALUES (zeroblob(16), 1, '[1]', 'private-reflection');
INSERT INTO memory_reports VALUES (2, 'worker', 'private-report');
INSERT INTO bot_duty_revisions (message_id, bot_id, evidence) VALUES (1, zeroblob(16), 'private-evidence');
INSERT INTO scheduled_tasks (id, bot_id, name, instructions, time_zone, deadline, duty_revision_id)
    VALUES (zeroblob(16), zeroblob(16), 'private-task', 'private-instructions', 'UTC', 1000, 1);
INSERT INTO scheduled_task_reported_findings VALUES (zeroblob(16), 'private-finding');
INSERT INTO scheduled_autonomous_reported_findings VALUES (zeroblob(16), zeroblob(16), 'private-autonomous');
INSERT INTO scheduled_pending_triggers (task_id, input) VALUES (zeroblob(16), 'private-trigger');
INSERT INTO scheduled_prechecks (task_id, revision, definition) VALUES (zeroblob(16), zeroblob(16), 'private-precheck');
INSERT INTO scheduled_precheck_runs VALUES (zeroblob(16), zeroblob(16), zeroblob(16), 'private-run', 'precheck');
INSERT INTO scheduled_run_failures (bot_id, task_id, run_id, problem, deleted_one_time_plan)
    VALUES (zeroblob(16), zeroblob(16), zeroblob(16), 'private-failure', 0);
INSERT INTO external_effect_guards (bot_id, call_id, effect_key, state)
    VALUES (zeroblob(16), zeroblob(16), 'private-guard', 'in_flight');
INSERT INTO completed_effect_receipts (bot_id, owner_kind, owner_id, effect_key, completed_at)
    VALUES (zeroblob(16), 'turn', zeroblob(16), 'private-receipt', 1000);
"#;
