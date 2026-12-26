use std::fs;

use anyhow::Result;
use metheus_daemon_instance::DaemonHome;
use serde_json::json;
use uuid::Uuid;

use super::knowledge::KnowledgeIndex;
use super::{MemoryWrite, Store, UserMessageSource, schema, vault};
use crate::instance::{Instance, LIBRARY_ASSETS};

#[tokio::test]
async fn deleting_a_bot_overwrites_its_records_but_keeps_shared_facts_and_other_conversations()
-> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut home = DaemonHome::at(directory.path())?.lock()?;
    let instance = Instance::initialize(&mut home)?;
    let file = instance.database;
    let knowledge = instance.knowledge_database;
    let library = schema::open_knowledge(&knowledge)?;
    library.execute_batch(PRIVATE_LIBRARY)?;
    let store =
        Store::recover_on_startup(schema::open(&file)?, library, vault::KeySource::Fixture)?;
    store.recover_library_deletions(&home).await?;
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
    store
        .with_library(other, move |db, assets, _| {
            assets()?.write("upload", b"other")?;
            db.execute(
                "INSERT INTO documents (id, document_id, bot_id, origin, storage_mode, title, kind,
                     created_at, updated_at, workspace_root_id, workspace_relative_path, authorized_at)
                 VALUES (3, ?1, ?1, 'workspace_link', 'workspace_link', 'other', 'file', 1, 1, 'root', 'original', 1)",
                [other.as_bytes()],
            )?;
            db.execute(
                "INSERT INTO document_chunks (chunk_id, document_id, chunk_index, text, extraction_method)
                 VALUES (3, ?1, 0, 'other', 'text')",
                [other.as_bytes()],
            )?;
            db.execute_batch(
                "INSERT INTO documents_fts(rowid, tokens) VALUES (3, 'retained');
                 INSERT INTO document_chunks_fts(rowid, tokens) VALUES (3, 'retained');
                 INSERT INTO chunk_embeddings VALUES (3, 'model', X'12');",
            )?;
            Ok(())
        })
        .await?;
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

    store
        .with_library(bot, |_, assets, _| {
            let dir = assets()?;
            dir.write("upload", b"private-upload")?;
            dir.write(format!("{}.original", Uuid::nil()), b"private-attachment")?;
            dir.create_dir("thumbnails")?;
            dir.write("thumbnails/preview", b"private-preview")?;
            Ok(())
        })
        .await?;
    let workspace = instance.workspace;
    fs::write(workspace.join("original"), b"original")?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        &workspace,
        directory
            .path()
            .join(LIBRARY_ASSETS)
            .join(bot.to_string())
            .join("link"),
    )?;
    let before = fs::read(&knowledge)?;
    for marker in [
        "private-document",
        "private-tombstone",
        "private-chunk",
        "private-embedding",
        "private_metadata",
        "private_terms",
        "private-staged",
    ] {
        assert!(contains(&before, marker), "fixture missing {marker}");
    }
    let before = fs::read(&file)?;
    for marker in [
        "name",
        "duties",
        "avatar",
        "message",
        "reply",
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
            for marker in ["private-", "private_metadata", "private_terms"] {
                assert!(!contains(&bytes, marker), "deleted {marker} in {path:?}");
            }
        }
    }
    let root = directory.path().join(LIBRARY_ASSETS);
    assert!(!root.join(bot.to_string()).try_exists()?);
    assert_eq!(
        fs::read(root.join(other.to_string()).join("upload"))?,
        b"other"
    );
    assert_eq!(fs::read(workspace.join("original"))?, b"original");
    store
        .with_library(other, |db, _, _| {
            let hits = db.query_row(
                "SELECT count(*) FROM documents_fts('retained') d
                 JOIN documents ON documents.id = d.rowid
                 JOIN document_chunks USING(document_id)
                 JOIN document_chunks_fts('retained') c ON c.rowid = chunk_id
                 JOIN chunk_embeddings USING(chunk_id) WHERE embedding = X'12'",
                [],
                |row| row.get::<_, i64>(0),
            )?;
            assert_eq!(hits, 1);
            for table in ["library_revisions", "library_assets", "document_messages"] {
                let count = db.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                    row.get::<_, i64>(0)
                })?;
                assert_eq!(count, 0, "deleted Bot still present in {table}");
            }
            Ok(())
        })
        .await?;
    // The surviving Bot's Workspace Link points to the same user-owned original.
    let index = store.knowledge_index(other);
    assert_eq!(index.remove(other).await?, Some(1));
    assert!(index.search("retained", 1).await?.documents.is_empty());
    assert_eq!(fs::read(workspace.join("original"))?, b"original");
    assert_eq!(store.inspect_memory(None).await?[0]["value"], "17 Elm Lane");
    assert_eq!(
        store.conversation(other).await?.unwrap().messages[0].text,
        repeated
    );
    Ok(())
}

#[tokio::test]
async fn library_jobs_cannot_read_or_recreate_a_pending_or_deleted_bot() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut home = DaemonHome::at(directory.path())?.lock()?;
    let instance = Instance::initialize(&mut home)?;
    let store = Store::recover_on_startup(
        schema::open(&instance.database)?,
        schema::open_knowledge(&instance.knowledge_database)?,
        vault::KeySource::Fixture,
    )?;
    store.recover_library_deletions(&home).await?;
    let bot = store.create_bot("Owner".into()).await?.id;
    let other = store.create_bot("Other".into()).await?.id;
    let index = store.knowledge_index(bot);
    let mut job = store.watch_library_deletion(bot).await?;
    let survivor = store.watch_library_deletion(other).await?;
    let late_commit = || {
        store.with_library(bot, move |db, assets, _| {
            assets()?.write("thumbnail", b"late")?;
            db.execute(
                "INSERT INTO library_revisions VALUES (?1, 1)",
                [bot.as_bytes()],
            )?;
            Ok(())
        })
    };
    // A failed marker insert must roll back the Bot and leave its workers live.
    let main = rusqlite::Connection::open(&instance.database)?;
    main.execute_batch(
        "CREATE TRIGGER reject_marker BEFORE INSERT ON pending_library_deletions
                        BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
    )?;
    assert!(store.delete_bot(bot).await.is_err());
    assert!(store.pending_deletions().await?.is_empty());
    assert!(store.bot_exists(bot).await?);
    assert!(!job.has_changed()?);
    main.execute_batch("DROP TRIGGER reject_marker")?;
    // Even if a Bot row is present, a pending marker must suppress admission.
    main.execute(
        "INSERT INTO pending_library_deletions VALUES (?1)",
        [bot.as_bytes()],
    )?;
    assert!(store.watch_library_deletion(bot).await.is_err());
    assert!(index.search("private", 1).await.is_err());
    assert!(index.remove(Uuid::new_v4()).await.is_err());
    assert!(late_commit().await.is_err());
    main.execute_batch("DELETE FROM pending_library_deletions")?;
    assert_eq!(index.search("private", 1).await?.library_revision, 0);
    // Force the first cleanup to roll back after the main commit.
    store
        .with_library(bot, move |db, _, _| {
            db.execute(
                "INSERT INTO library_revisions VALUES (?1, 0)",
                [bot.as_bytes()],
            )?;
            db.execute_batch(
                "CREATE TRIGGER block_cleanup BEFORE DELETE ON library_revisions
                          BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
            )?;
            Ok(())
        })
        .await?;
    assert!(store.delete_bot(bot).await?);
    assert!(job.has_changed().is_err());
    assert!(job.changed().await.is_err());
    assert!(!survivor.has_changed()?);
    assert!(store.watch_library_deletion(bot).await.is_err());
    assert!(late_commit().await.is_err());
    let pending = || {
        main.query_row(
            "SELECT count(*) FROM pending_library_deletions",
            [],
            |row| row.get::<_, i64>(0),
        )
    };
    assert_eq!(pending()?, 1);
    assert_eq!(
        serde_json::to_value(store.pending_deletions().await?)?,
        json!([{"bot": bot, "state": "cleaning"}])
    );
    let knowledge = rusqlite::Connection::open(&instance.knowledge_database)?;
    knowledge.execute_batch("DROP TRIGGER block_cleanup")?;
    // A transient Library fault clears automatically on the bounded retry schedule.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !store.pending_deletions().await.unwrap().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await?;
    assert_eq!(pending()?, 0);
    assert!(store.pending_deletions().await?.is_empty());
    assert!(index.search("private", 1).await.is_err());
    assert!(late_commit().await.is_err());
    assert!(store.watch_library_deletion(bot).await.is_err());
    assert!(!directory.path().join(LIBRARY_ASSETS).exists());
    assert_eq!(
        knowledge.query_row("SELECT count(*) FROM library_revisions", [], |row| row
            .get::<_, i64>(0))?,
        0
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn marker_read_errors_release_cleaning_claim_after_retries_exhaust() -> Result<()> {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

    let directory = tempfile::tempdir()?;
    let mut home = DaemonHome::at(directory.path())?.lock()?;
    let instance = Instance::initialize(&mut home)?;
    let store = Store::recover_on_startup(
        schema::open(&instance.database)?,
        schema::open_knowledge(&instance.knowledge_database)?,
        vault::KeySource::Fixture,
    )?;
    store.recover_library_deletions(&home).await?;
    let bot = store.create_bot("Owner".into()).await?.id;
    store
        .with_library(bot, move |db, _, _| {
            db.execute(
                "INSERT INTO library_revisions VALUES (?1, 0)",
                [bot.as_bytes()],
            )?;
            db.execute_batch(
                "CREATE TRIGGER block_cleanup BEFORE DELETE ON library_revisions
                 BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
            )?;
            Ok(())
        })
        .await?;
    assert!(store.delete_bot(bot).await?);

    // Deny reading the marker table so every retry attempt hits a marker-read error.
    store
        .with_connection(|db| {
            db.authorizer(Some(|context: AuthContext<'_>| match context.action {
                AuthAction::Read {
                    table_name: "pending_library_deletions",
                    ..
                } => Authorization::Deny,
                _ => Authorization::Allow,
            }));
            Ok(())
        })
        .await?;

    // Let paused time advance between retries. Advancing the clock alone cannot
    // establish that the blocking SQLite worker has released its claim.
    let wait_for_release = async || -> Result<()> {
        while store.run(move |db| Ok(db.cleaning.contains(&bot))).await? {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        Ok(())
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), wait_for_release()).await??;

    // Clear both faults: the bot must have transitioned out of `cleaning` to `failed`
    // so a subsequent manual retry can claim and finish cleanup.
    store
        .with_connection(|db| {
            db.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
            Ok(())
        })
        .await?;
    let knowledge = rusqlite::Connection::open(&instance.knowledge_database)?;
    knowledge.execute_batch("DROP TRIGGER block_cleanup")?;

    assert_eq!(
        serde_json::to_value(store.pending_deletions().await?)?,
        json!([{"bot": bot, "state": "failed"}])
    );

    store.retry_deletion(bot).await?;
    tokio::time::timeout(std::time::Duration::from_secs(1), wait_for_release()).await??;
    assert!(store.pending_deletions().await?.is_empty());
    Ok(())
}

fn contains(bytes: &[u8], text: &str) -> bool {
    bytes
        .windows(text.len())
        .any(|window| window == text.as_bytes())
}

const PRIVATE_LIBRARY: &str = r#"
BEGIN;
INSERT INTO library_revisions VALUES (zeroblob(16), 3);
INSERT INTO library_assets VALUES
    (zeroblob(16), zeroblob(16), 'private-upload', 'text/plain', 14, X'00', NULL, 1),
    (randomblob(16), zeroblob(16), 'private-staged', 'text/plain', 14, X'01', NULL, 2);
INSERT INTO documents (id, document_id, bot_id, origin, storage_mode, asset_id, title, kind,
                       created_at, updated_at, removed_from_library) VALUES
    (1, zeroblob(16), zeroblob(16), 'chat_upload', 'private_asset', zeroblob(16), 'private-document', 'file', 1, 1, 0),
    (2, randomblob(16), zeroblob(16), 'library_upload', 'private_asset', NULL, 'private-tombstone', 'file', 2, 2, 1);
INSERT INTO documents (id, document_id, bot_id, origin, storage_mode, title, kind, created_at,
                       updated_at, workspace_root_id, workspace_relative_path, authorized_at)
    VALUES (4, randomblob(16), zeroblob(16), 'workspace_link', 'workspace_link', 'private-link', 'file', 1, 1, 'root', 'original', 1);
INSERT INTO document_messages VALUES (zeroblob(16), 1, 1);
INSERT INTO document_chunks (chunk_id, document_id, chunk_index, text, extraction_method)
    VALUES (1, zeroblob(16), 0, 'private-chunk', 'text');
INSERT INTO chunk_embeddings VALUES (1, 'model', CAST('private-embedding' AS BLOB));
INSERT INTO documents_fts(rowid, tokens) VALUES (1, 'private_metadata');
INSERT INTO document_chunks_fts(rowid, tokens) VALUES (1, 'private_terms');
COMMIT;
"#;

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
INSERT INTO attachments VALUES (zeroblob(16), 'private-filename', 'text/plain');
INSERT INTO message_attachments VALUES (1, 0, zeroblob(16));
INSERT INTO recall_vectors VALUES (1, 'v1',
    CAST('private-vector' || zeroblob(16384) || 'private-overflow' AS BLOB));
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
INSERT INTO scheduled_run_failures (bot_id, task_id, run_id, task_name, problem, failed_at, deleted_one_time_plan)
    VALUES (zeroblob(16), zeroblob(16), zeroblob(16), 'private-task', 'private-failure', 1, 0);
INSERT INTO external_effect_guards (bot_id, call_id, effect_key, state)
    VALUES (zeroblob(16), zeroblob(16), 'private-guard', 'in_flight');
INSERT INTO completed_effect_receipts (bot_id, owner_kind, owner_id, effect_key, completed_at)
    VALUES (zeroblob(16), 'turn', zeroblob(16), 'private-receipt', 1000);
"#;
