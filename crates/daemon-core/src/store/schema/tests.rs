mod vault;

use std::fs;

use rusqlite::Connection;
use tempfile::NamedTempFile;

use super::{KNOWLEDGE, MAIN, Schema, open};

#[test]
fn plain_chunks_default_to_plain_evidence_and_cascade_cells() -> anyhow::Result<()> {
    let file = NamedTempFile::new()?;
    let library = super::open_knowledge(file.path())?;
    let bot = [1_u8; 16];
    let asset = [2_u8; 16];
    let document = [3_u8; 16];
    library.execute(
        "INSERT INTO library_assets (asset_id, bot_id, filename, media_type, byte_size,
                                    content_hash, created_at)
         VALUES (?1, ?2, 'sample.csv', 'text/csv', 10, x'01', 1)",
        (asset, bot),
    )?;
    library.execute(
        "INSERT INTO documents (document_id, bot_id, asset_id, origin, storage_mode,
                                title, kind, created_at, updated_at)
         VALUES (?1, ?2, ?3, 'chat_upload', 'private_asset', 'Sample', 'csv', 1, 1)",
        (document, bot, asset),
    )?;
    library.execute(
        "INSERT INTO document_chunks (document_id, chunk_index, text, extraction_method)
         VALUES (?1, 0, 'Sample body', 'parser')",
        [document],
    )?;
    drop(library);

    let library = super::open_knowledge(file.path())?;
    let evidence_kind: String = library.query_row(
        "SELECT evidence_kind FROM document_chunks WHERE document_id=?1",
        [document],
        |row| row.get(0),
    )?;
    assert_eq!(evidence_kind, "plain");
    assert_eq!(
        library.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name='document_cells'",
            [],
            |row| row.get::<_, i64>(0),
        )?,
        1
    );
    assert!(
        library
            .execute(
                "UPDATE document_chunks SET evidence_kind='invalid' WHERE document_id=?1",
                [document],
            )
            .is_err()
    );
    let chunk_id: i64 = library.query_row(
        "SELECT chunk_id FROM document_chunks WHERE document_id=?1",
        [document],
        |row| row.get(0),
    )?;
    assert!(library
        .execute(
            "INSERT INTO document_cells (document_id, document_revision, chunk_id, physical_row,
                                        physical_column, value, source_span_start, source_span_end)
             VALUES (?1, 1, ?2, 0, 1, 'Sample', 0, 6)",
            (document, chunk_id),
        )
        .is_err());
    library.execute(
        "INSERT INTO document_cells (document_id, document_revision, chunk_id, physical_row,
                                    physical_column, value, source_span_start, source_span_end)
         VALUES (?1, 1, ?2, 1, 1, 'Sample', 0, 6)",
        (document, chunk_id),
    )?;
    library.execute("DELETE FROM document_chunks WHERE chunk_id=?1", [chunk_id])?;
    assert_eq!(
        library.query_row(
            "SELECT count(*) FROM document_cells WHERE chunk_id=?1",
            [chunk_id],
            |row| row.get::<_, i64>(0),
        )?,
        0
    );
    Ok(())
}

#[test]
fn private_documents_have_one_owner_and_can_link_multiple_messages() -> anyhow::Result<()> {
    let file = NamedTempFile::new()?;
    let library = super::open_knowledge(file.path())?;
    let owner = [1_u8; 16];
    let other = [2_u8; 16];
    let asset = [3_u8; 16];
    let document = [4_u8; 16];
    library.execute(
        "INSERT INTO library_assets (asset_id, bot_id, filename, media_type, byte_size, content_hash, created_at)
         VALUES (?1, ?2, 'report.pdf', 'application/pdf', 50, x'01', 1)",
        (asset, owner),
    )?;
    let insert = |bot, origin: &str, storage: &str| {
        library.execute(
            "INSERT INTO documents (document_id, bot_id, asset_id, origin, storage_mode,
                                    title, kind, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'Report', 'pdf', 1, 1)",
            (document, bot, asset, origin, storage),
        )
    };
    assert!(insert(other, "chat_upload", "private_asset").is_err());
    assert!(insert(owner, "scratch", "private_asset").is_err());
    assert!(insert(owner, "workspace_snapshot", "inline").is_err());
    assert!(insert(owner, "workspace_link", "private_asset").is_err());
    insert(owner, "workspace_snapshot", "private_asset")?;
    for origin in ["bot_reply", "library_upload", "web_snapshot", "chat_upload"] {
        library.execute("UPDATE documents SET origin = ?1", [origin])?;
    }
    library.execute(
        "INSERT INTO document_messages VALUES (?1, 10, 1), (?1, 11, 2)",
        [document],
    )?;
    assert_eq!(
        library.execute(
            "INSERT OR IGNORE INTO document_messages VALUES (?1, 10, 3)",
            [document]
        )?,
        0
    );
    library.execute(
        "UPDATE documents SET removed_from_library = 1, document_revision = document_revision + 1",
        [],
    )?;
    let links: i64 =
        library.query_row("SELECT count(*) FROM document_messages", [], |r| r.get(0))?;
    assert_eq!(links, 2);
    library.execute("DELETE FROM documents", [])?;
    assert_eq!(library.execute("DELETE FROM document_messages", [])?, 0);
    Ok(())
}

#[test]
fn workspace_links_require_authorization_and_own_their_search_data() -> anyhow::Result<()> {
    let file = NamedTempFile::new()?;
    let library = super::open_knowledge(file.path())?;
    let insert = "INSERT INTO documents (document_id, bot_id, origin, storage_mode, title, kind,
                   created_at, updated_at, workspace_root_id, workspace_relative_path, authorized_at)
                   VALUES (zeroblob(16), randomblob(16), 'workspace_link', 'workspace_link',
                   'Notes', 'text', 1, 1, 'root', 'notes.txt', ?1)";
    assert!(library.execute(insert, [None::<i64>]).is_err());
    library.execute(insert, [1])?;
    library.execute_batch(
        "INSERT INTO documents_fts(rowid, tokens) SELECT id, 'notes' FROM documents;
         INSERT INTO document_chunks (document_id, chunk_index, text, extraction_method)
            VALUES (zeroblob(16), 0, 'Body', 'text');
         INSERT INTO document_chunks_fts(rowid, tokens) SELECT chunk_id, 'body' FROM document_chunks;
         INSERT INTO chunk_embeddings(chunk_id, model_id, embedding)
            VALUES (1, 'model-a:1', zeroblob(4)), (1, 'model-b:2', zeroblob(8));",
    )?;
    for index in ["documents_fts", "document_chunks_fts"] {
        let sql = format!("SELECT count(*) FROM {index} WHERE {index} MATCH 'notes OR body'");
        assert_eq!(library.query_row(&sql, [], |row| row.get::<_, i64>(0))?, 1);
    }
    library.execute_batch(
        "UPDATE documents SET authorization_revoked = 1, source_status = 'disconnected';
         DELETE FROM documents;
         INSERT INTO documents_fts(documents_fts) VALUES ('rebuild');
         INSERT INTO document_chunks_fts(document_chunks_fts) VALUES ('rebuild');",
    )?;
    for table in [
        "document_chunks",
        "chunk_embeddings",
        "documents_fts",
        "document_chunks_fts",
    ] {
        let sql = format!("SELECT count(*) FROM {table}");
        assert_eq!(
            library.query_row(&sql, [], |r| r.get::<_, i64>(0))?,
            0,
            "{table}"
        );
    }
    Ok(())
}

#[test]
fn refused_databases_and_their_wal_are_unchanged() {
    for (marker, version, wal, code) in [
        (
            0x4D54_4853_i32,
            i32::MAX,
            false,
            "database_schema_unversioned",
        ),
        (
            0x4D54_4853_i32,
            i32::MAX,
            true,
            "database_schema_unversioned",
        ),
        (0x4D54_4832_i32, 2, true, "database_schema_unversioned"),
        (MAIN.application_id, 0, false, "database_schema_unversioned"),
        (
            MAIN.application_id,
            MAIN.version - 1,
            true,
            "database_rebuild_required",
        ),
        (
            MAIN.application_id,
            MAIN.version - 1,
            false,
            "database_rebuild_required",
        ),
        (
            MAIN.application_id,
            i32::MAX,
            true,
            "database_schema_too_new",
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("daemon.db");
        let db = Connection::open(&path).unwrap();
        if wal {
            db.pragma_update(None, "journal_mode", "WAL").unwrap();
            db.set_db_config(
                rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
                true,
            )
            .unwrap();
        }
        db.pragma_update(None, "application_id", marker).unwrap();
        db.pragma_update(None, "user_version", version).unwrap();
        db.execute_batch(
            "CREATE TABLE saved(value TEXT); INSERT INTO saved VALUES ('still here');",
        )
        .unwrap();
        drop(db);
        let before = fs::read(&path).unwrap();
        let wal_path = directory.path().join("daemon.db-wal");
        let before_wal = wal.then(|| fs::read(&wal_path).unwrap());
        assert_eq!(open(&path).unwrap_err().code(), code);
        assert!(fs::read(&path).unwrap() == before);
        assert!(fs::read(&wal_path).ok() == before_wal);
        assert!(!directory.path().join("backups").exists());
    }
}

#[test]
fn current_databases_reopen_without_replacing_data_or_recovery_key() -> anyhow::Result<()> {
    for schema in [MAIN, KNOWLEDGE] {
        let file = NamedTempFile::new()?;
        let db = schema.open(file.path())?;
        assert_eq!(pragma::<i32>(&db, "user_version"), schema.version);
        assert_eq!(pragma::<i32>(&db, "application_id"), schema.application_id);
        assert!(pragma::<bool>(&db, "foreign_keys"));
        assert!(pragma::<bool>(&db, "secure_delete"));
        assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
        if schema.application_id == KNOWLEDGE.application_id {
            assert_eq!(pragma::<String>(&db, "journal_mode"), "delete");
        } else {
            assert_eq!(
                db.query_row(
                    "SELECT length(key) FROM recovery_fingerprint_key",
                    [],
                    |row| row.get::<_, i32>(0)
                )?,
                32
            );
        }
        drop(db);
        let before = fs::read(file.path())?;
        drop(schema.open(file.path())?);
        assert!(fs::read(file.path())? == before);
    }
    Ok(())
}

#[test]
fn a_run_requires_an_enabled_plan_and_a_complete_input_pair() -> anyhow::Result<()> {
    let db = super::open_in_memory()?;
    db.execute_batch(
        "INSERT INTO bots(id, name) VALUES (zeroblob(16), 'Bot');
         INSERT INTO scheduled_tasks(id, bot_id, name, instructions, time_zone, deadline)
         VALUES (zeroblob(16), zeroblob(16), 'Check', 'Read status', 'UTC', 0);",
    )?;
    for assignments in [
        "active_run = zeroblob(16)",
        "active_run_input = '{}'",
        "active_run = zeroblob(16), active_run_input = 'invalid'",
        "active_run = zeroblob(16), active_run_input = '{}', enabled = 0",
    ] {
        let error = db
            .execute(&format!("UPDATE scheduled_tasks SET {assignments}"), [])
            .unwrap_err();
        assert_eq!(
            error.sqlite_error_code(),
            Some(rusqlite::ErrorCode::ConstraintViolation)
        );
    }
    db.execute_batch(
        "UPDATE scheduled_tasks SET active_run = zeroblob(16), active_run_input = '{}';
         INSERT INTO scheduled_precheck_runs VALUES (zeroblob(16), zeroblob(16), zeroblob(16), '{}', 'precheck');
         DELETE FROM scheduled_tasks;",
    )?;
    assert!(
        !db.prepare("SELECT 1 FROM scheduled_precheck_runs")?
            .exists([])?
    );
    Ok(())
}

#[test]
fn failed_creation_rolls_back_tables_and_both_header_pragmas() -> anyhow::Result<()> {
    let file = NamedTempFile::new()?;
    let invalid = Schema {
        sql: "CREATE TABLE parent (id INTEGER PRIMARY KEY);
              CREATE TABLE child (id INTEGER REFERENCES parent(id) DEFERRABLE INITIALLY DEFERRED);
              INSERT INTO child VALUES (1);",
        ..KNOWLEDGE
    };
    let err = invalid.open(file.path()).unwrap_err();
    let super::OpenError::OpenFailed(cause) = err else {
        panic!("{err}")
    };
    assert_eq!(
        cause
            .downcast_ref::<rusqlite::Error>()
            .and_then(rusqlite::Error::sqlite_error_code),
        Some(rusqlite::ErrorCode::ConstraintViolation)
    );
    let db = Connection::open(file.path())?;
    assert_eq!(pragma::<i32>(&db, "user_version"), 0);
    assert_eq!(pragma::<i32>(&db, "application_id"), 0);
    assert!(!db.prepare("SELECT 1 FROM sqlite_schema")?.exists([])?);
    drop(db);
    let reopened = KNOWLEDGE.open(file.path())?;
    assert_eq!(pragma::<i32>(&reopened, "user_version"), KNOWLEDGE.version);
    Ok(())
}

fn pragma<T: rusqlite::types::FromSql>(db: &Connection, name: &str) -> T {
    db.pragma_query_value(None, name, |row| row.get(0)).unwrap()
}
