mod vault;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use tempfile::NamedTempFile;

use super::{BUSY_TIMEOUT, METHEUS_APP_ID, MIGRATIONS, Migration, OpenError, backup, open};

fn initialize(
    db: &mut Connection,
    path: Option<&Path>,
    migrations: &[Migration],
) -> Result<(), OpenError> {
    super::MAIN.initialize(db, path, migrations)
}

#[test]
fn knowledge_upgrade_retries_retain_both_snapshots() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let main = home.path().join("metheus.sqlite3");
    let mut db = open_v1(&main);
    initialize(&mut db, Some(&main), &[MIGRATIONS[0], ADD_SETTINGS])?;
    let main_snapshot = home.path().join("backups/metheus.sqlite3.pre-upgrade.bak");
    let original = fs::read(&main_snapshot)?;

    let path = home.path().join("knowledge.db");
    fs::File::create(&path)?;
    let v1 = &super::KNOWLEDGE_MIGRATIONS[..1];
    let mut library = super::KNOWLEDGE.open(&path, v1)?;
    assert_eq!(pragma::<i32>(&library, "application_id"), 0x4D54_4B31);
    assert_eq!(pragma::<i32>(&library, "user_version"), 1);
    assert_eq!(pragma::<String>(&library, "journal_mode"), "delete");
    assert_eq!(pragma::<i32>(&library, "secure_delete"), 1);
    assert_eq!(pragma::<i32>(&library, "foreign_keys"), 1);
    assert_eq!(pragma::<i32>(&library, "synchronous"), 2);
    assert_eq!(pragma::<u64>(&library, "busy_timeout"), 5000);
    let before = schema(&library);
    let failing = Migration {
        apply: |tx| {
            tx.execute_batch("CREATE TABLE partial(value); INSERT INTO absent VALUES(1);")?;
            Ok(())
        },
        disable_foreign_keys: false,
    };
    let mut steps = v1.to_vec();
    steps.push(failing);
    let err = super::KNOWLEDGE
        .initialize(&mut library, Some(&path), &steps)
        .unwrap_err();
    migration_failure(err, (1, 2));
    drop(library);
    let library = super::KNOWLEDGE.open(&path, v1)?;
    assert_eq!(schema(&library), before);
    let snapshot = home.path().join("backups/knowledge.db.pre-upgrade.bak");
    let saved = fs::read(&snapshot)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&snapshot)?.permissions().mode() & 0o777, 0o600);
    }
    assert_eq!(schema(&Connection::open(&snapshot)?), before);
    drop(library);
    let library = super::open_knowledge(&path)?;
    assert_eq!(
        pragma::<usize>(&library, "user_version"),
        super::KNOWLEDGE_MIGRATIONS.len()
    );
    library.prepare("SELECT page_number, extraction_method FROM pdf_pages")?;
    assert!(fs::read(&snapshot)? == saved);
    assert!(fs::read(&main_snapshot)? == original);
    Ok(())
}

#[test]
fn knowledge_v4_migration_marks_legacy_evidence_and_cascades_cells() -> anyhow::Result<()> {
    let file = NamedTempFile::new()?;
    let library = super::KNOWLEDGE.open(file.path(), &super::KNOWLEDGE_MIGRATIONS[..4])?;
    let bot = [1_u8; 16];
    let asset = [2_u8; 16];
    let document = [3_u8; 16];
    library.execute(
        "INSERT INTO library_assets (asset_id, bot_id, filename, media_type, byte_size,
                                    content_hash, created_at)
         VALUES (?1, ?2, 'legacy.csv', 'text/csv', 10, x'01', 1)",
        (asset, bot),
    )?;
    library.execute(
        "INSERT INTO documents (document_id, bot_id, asset_id, origin, storage_mode,
                                title, kind, created_at, updated_at)
         VALUES (?1, ?2, ?3, 'chat_upload', 'private_asset', 'Legacy', 'csv', 1, 1)",
        (document, bot, asset),
    )?;
    library.execute(
        "INSERT INTO document_chunks (document_id, chunk_index, text, extraction_method)
         VALUES (?1, 0, 'Legacy body', 'parser')",
        [document],
    )?;
    drop(library);

    let library = super::open_knowledge(file.path())?;
    let evidence_kind: String = library.query_row(
        "SELECT evidence_kind FROM document_chunks WHERE document_id=?1",
        [document],
        |row| row.get(0),
    )?;
    assert_eq!(evidence_kind, "unverifiable");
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
             VALUES (?1, 1, ?2, 0, 1, 'Legacy', 0, 6)",
            (document, chunk_id),
        )
        .is_err());
    library.execute(
        "INSERT INTO document_cells (document_id, document_revision, chunk_id, physical_row,
                                    physical_column, value, source_span_start, source_span_end)
         VALUES (?1, 1, ?2, 1, 1, 'Legacy', 0, 6)",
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
        (METHEUS_APP_ID, 0, false, "database_schema_unversioned"),
        (METHEUS_APP_ID, i32::MAX, true, "database_schema_too_new"),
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

const ADD_SETTINGS: Migration = Migration {
    apply: |tx| {
        tx.execute_batch(
            "CREATE TABLE migration_settings (
                bot_id BLOB PRIMARY KEY NOT NULL REFERENCES bots(id),
                value TEXT NOT NULL
            );
            INSERT INTO migration_settings SELECT id, name FROM bots;
            CREATE TABLE migration_history (
                bot_id BLOB NOT NULL REFERENCES migration_settings(bot_id) ON DELETE CASCADE,
                event TEXT NOT NULL
            );
            INSERT INTO migration_history SELECT bot_id, 'created' FROM migration_settings;",
        )?;
        Ok(())
    },
    disable_foreign_keys: false,
};

const ENCODE_SETTINGS: Migration = Migration {
    apply: |tx| {
        let mut statement = tx.prepare("SELECT bot_id, value FROM migration_settings")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (bot_id, value) = row?;
            tx.execute(
                "UPDATE migration_settings SET value = ?1 WHERE bot_id = ?2",
                (serde_json::to_string(&value)?, bot_id),
            )?;
        }
        Ok(())
    },
    disable_foreign_keys: false,
};

const REBUILD_SETTINGS: Migration = Migration {
    apply: |tx| {
        tx.execute_batch(
            "CREATE TABLE migration_settings_new (
                bot_id BLOB PRIMARY KEY NOT NULL REFERENCES bots(id),
                value TEXT NOT NULL,
                enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1))
            );
            INSERT INTO migration_settings_new (bot_id, value) SELECT bot_id, value FROM migration_settings;
            DROP TABLE migration_settings;
            ALTER TABLE migration_settings_new RENAME TO migration_settings;",
        )?;
        Ok(())
    },
    disable_foreign_keys: true,
};

fn schema(db: &Connection) -> Vec<(String, String, Option<String>)> {
    let mut statement = db
        .prepare("SELECT type, name, sql FROM sqlite_schema ORDER BY type, name")
        .unwrap();
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn pragma<T: rusqlite::types::FromSql>(db: &Connection, name: &str) -> T {
    db.pragma_query_value(None, name, |row| row.get(0)).unwrap()
}

fn open_v1(path: &Path) -> Connection {
    let mut db = Connection::open(path).unwrap();
    initialize(&mut db, Some(path), &MIGRATIONS[..1]).unwrap();
    db
}

#[test]
fn collaboration_upgrade_preserves_wal_work_order_and_evidence() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let path = home.path().join("metheus.sqlite3");
    let mut legacy = Connection::open(&path)?;
    initialize(&mut legacy, Some(&path), &MIGRATIONS[..3])?;
    legacy.pragma_update(None, "journal_mode", "WAL")?;
    legacy.pragma_update(None, "wal_autocheckpoint", 0)?;
    legacy.execute_batch(
        r#"
        INSERT INTO bots(id,name) VALUES(x'01','Bot');
        INSERT INTO messages VALUES(41,x'01',0,'question',123),(90,x'01',1,'deleted',124);
        INSERT INTO conversation_work VALUES(41,'queued',NULL,x'11',41,1);
        INSERT INTO desktop_work VALUES(41,x'02');
        INSERT INTO conversation_delegations VALUES(5,x'01','agent','request',41);
        INSERT INTO conversation_timeline(position,bot_id,kind,message_id,settled)
            VALUES(55,x'01','message',41,0),(100,x'01','message',90,1);
        DELETE FROM messages WHERE id = 90;
        INSERT INTO attachments VALUES(x'03','name','text/plain');
        INSERT INTO message_attachments VALUES(41,0,x'03');
        INSERT INTO message_citations VALUES(41,'[{"revision":7}]');
        INSERT INTO pending_library_deletions VALUES(zeroblob(16));
    "#,
    )?;
    let upgraded = open(&path)?;
    assert_eq!(pragma::<usize>(&upgraded, "user_version"), MIGRATIONS.len());
    let backup = Connection::open(home.path().join("backups/metheus.sqlite3.pre-upgrade.bak"))?;
    assert_eq!(pragma::<i32>(&backup, "user_version"), 3);
    for db in [&backup, &upgraded] {
        assert!(db.prepare(r#"SELECT 1 FROM conversation_work w JOIN desktop_work USING(message_id)
            JOIN conversation_delegations USING(message_id) JOIN conversation_timeline USING(message_id)
            JOIN message_attachments USING(message_id) JOIN message_citations USING(message_id)
            WHERE w.message_id=41 AND w.status='queued' AND w.turn_id=x'11' AND w.retry_leader=41
            AND awaiting_first_dispatch=1 AND sender=x'02' AND conversation_timeline.position=55
            AND attachment_id=x'03' AND citations='[{"revision":7}]'
            AND EXISTS(SELECT 1 FROM pending_library_deletions WHERE bot_id=zeroblob(16))
            AND (SELECT high_water FROM message_order)=90
            AND (SELECT seq FROM sqlite_sequence WHERE name='conversation_timeline')=100"#)?.exists([])?);
        assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
    }
    assert_eq!(schema(&super::open_in_memory()?), schema(&upgraded));
    Ok(())
}

#[test]
fn legacy_queued_work_is_not_awaiting_first_dispatch() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("metheus.sqlite3");
    let v1 = open_v1(&path);
    v1.execute_batch(
        "INSERT INTO bots (id, name) VALUES (x'01', 'Bot');
         INSERT INTO messages VALUES (1, x'01', 0, 'legacy', 123);
         INSERT INTO conversation_work (message_id, status) VALUES (1, 'queued');",
    )
    .unwrap();
    drop(v1);

    let db = open(&path).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT awaiting_first_dispatch FROM conversation_work WHERE message_id = 1",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap(),
        0
    );
    assert!(
        db.execute(
            "UPDATE conversation_work SET awaiting_first_dispatch = 2",
            []
        )
        .is_err()
    );
    assert_eq!(backup_paths(&directory.path().join("backups")).len(), 1);
}

#[test]
fn fresh_and_wal_upgrade_share_a_lossless_migration_sequence() {
    let directory = tempfile::tempdir().unwrap();
    let existing = directory.path().join("metheus.sqlite3");
    fs::File::create(&existing).unwrap();
    let v1 = open_v1(&existing);
    let backups = directory.path().join("backups");
    assert!(!backups.exists());
    v1.execute("INSERT INTO bots (id, name) VALUES (x'01', 'Bot')", [])
        .unwrap();
    v1.pragma_update(None, "journal_mode", "WAL").unwrap();
    v1.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    v1.execute("INSERT INTO bots (id, name) VALUES (x'02', 'WAL Bot')", [])
        .unwrap();
    assert!(
        fs::metadata(directory.path().join("metheus.sqlite3-wal"))
            .unwrap()
            .len()
            > 32
    );

    let migrations = [
        MIGRATIONS[0],
        ADD_SETTINGS,
        ENCODE_SETTINGS,
        REBUILD_SETTINGS,
    ];
    fs::create_dir(&backups).unwrap();
    let staging = backups.join(".metheus.sqlite3.pre-upgrade.tmp");
    fs::write(&staging, b"interrupted snapshot").unwrap();
    let mut upgraded = Connection::open(&existing).unwrap();
    initialize(&mut upgraded, Some(&existing), &migrations).unwrap();
    assert!(!staging.exists());
    let [backup] = backup_paths(&backups).try_into().unwrap();
    assert_eq!(backup, backups.join("metheus.sqlite3.pre-upgrade.bak"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        assert_eq!(
            fs::metadata(&backups).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&backup).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_TEMPORARY;

        assert_eq!(
            fs::metadata(&backup).unwrap().file_attributes() & FILE_ATTRIBUTE_TEMPORARY,
            0,
            "a published backup must have normal file attributes"
        );
    }
    let clean = tempfile::tempdir().unwrap();
    let standalone = clean.path().join(backup.file_name().unwrap());
    fs::copy(&backup, &standalone).unwrap();
    let snapshot =
        Connection::open_with_flags(standalone, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    assert_eq!(pragma::<i32>(&snapshot, "user_version"), 1);
    assert_eq!(pragma::<i32>(&snapshot, "application_id"), METHEUS_APP_ID);
    assert!(
        !schema(&snapshot)
            .iter()
            .any(|(_, name, _)| name == "migration_settings")
    );
    let rows: Vec<(Vec<u8>, String)> = snapshot
        .prepare("SELECT id, name FROM bots ORDER BY id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(rows, [(vec![1], "Bot".into()), (vec![2], "WAL Bot".into())]);
    assert_eq!(pragma::<i32>(&upgraded, "user_version"), 4);
    assert_eq!(pragma::<i32>(&upgraded, "application_id"), METHEUS_APP_ID);
    assert_eq!(pragma::<String>(&upgraded, "journal_mode"), "wal");
    assert_eq!(pragma::<i32>(&upgraded, "foreign_keys"), 1);
    assert_eq!(
        pragma::<u64>(&upgraded, "busy_timeout"),
        BUSY_TIMEOUT.as_millis() as u64
    );
    assert!(
        !upgraded
            .prepare("PRAGMA foreign_key_check")
            .unwrap()
            .exists([])
            .unwrap()
    );
    let settings: (String, String, i32, String) = upgraded
        .query_row(
            "SELECT bots.name, settings.value, settings.enabled, history.event FROM bots
             JOIN migration_settings AS settings ON settings.bot_id = bots.id
             JOIN migration_history AS history ON history.bot_id = settings.bot_id
             WHERE bots.id = x'01'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("rebuilding settings must preserve dependent history");
    assert_eq!(
        settings,
        ("Bot".into(), r#""Bot""#.into(), 1, "created".into())
    );

    let empty = NamedTempFile::new().unwrap();
    let mut fresh = Connection::open(empty.path()).unwrap();
    initialize(&mut fresh, Some(empty.path()), &migrations).unwrap();
    assert_eq!(pragma::<i32>(&fresh, "user_version"), 4);
    assert_eq!(pragma::<i32>(&fresh, "application_id"), METHEUS_APP_ID);
    assert_eq!(pragma::<String>(&fresh, "journal_mode"), "delete");
    assert_eq!(schema(&fresh), schema(&upgraded));
}

fn backup_paths(directory: &Path) -> Vec<PathBuf> {
    fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "bak"))
        .collect()
}

fn capture_logs(run: impl FnOnce()) -> String {
    let output = NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(output.reopen().unwrap())
        .finish();
    tracing::subscriber::with_default(subscriber, run);
    fs::read_to_string(output.path()).unwrap()
}

fn assert_logged_migration_failure(error: OpenError) {
    let logs = capture_logs(|| {
        // Exercise the same logging path as a failure coming out of daemon startup.
        crate::logging::startup_failure(&anyhow::Error::new(error));
    });
    assert!(
        logs.contains("error_code=\"database_migration_failed\""),
        "{logs}"
    );
    assert!(logs.contains("from=2 to=3"), "{logs}");
    assert!(
        logs.contains("sqlite_code=Some(ConstraintViolation)"),
        "{logs}"
    );
    assert!(!logs.contains("NOT NULL constraint failed"), "{logs}");
    assert!(!logs.contains("INSERT INTO"), "{logs}");
    assert!(logs.contains("backup_path="), "{logs}");
}

#[test]
fn migration_startup_logging_reports_io_kind_without_raw_error_text() {
    let error = OpenError::MigrationFailed {
        from: 1,
        to: 2,
        backup_path: None,
        cause: std::io::Error::new(std::io::ErrorKind::PermissionDenied, "private error detail")
            .into(),
    };
    let logs = capture_logs(|| crate::logging::startup_failure(&anyhow::Error::new(error)));
    assert!(logs.contains("from=1 to=2"), "{logs}");
    assert!(logs.contains("io_kind=Some(PermissionDenied)"), "{logs}");
    assert!(!logs.contains("private error detail"), "{logs}");
}

fn migration_failure(error: OpenError, versions: (i32, i32)) -> anyhow::Error {
    assert_eq!(error.code(), "database_migration_failed");
    let OpenError::MigrationFailed {
        from, to, cause, ..
    } = error
    else {
        panic!("expected a migration failure, got {error:?}");
    };
    assert_eq!((from, to), versions);
    cause
}

fn failed_rebuild(migration: Migration) -> anyhow::Error {
    let directory = tempfile::tempdir().unwrap();
    let file = NamedTempFile::new_in(directory.path()).unwrap();
    let mut db = open_v1(file.path());
    db.execute("INSERT INTO bots (id, name) VALUES (x'01', 'Bot')", [])
        .unwrap();
    let before = schema(&db);
    let err = initialize(&mut db, Some(file.path()), &[MIGRATIONS[0], migration]).unwrap_err();
    let cause = migration_failure(err, (1, 2));
    assert!(db.is_autocommit());
    assert_eq!(pragma::<i32>(&db, "foreign_keys"), 1);
    drop(db);

    let reopened = open_v1(file.path());
    assert_eq!(pragma::<i32>(&reopened, "user_version"), 1);
    assert_eq!(pragma::<i32>(&reopened, "application_id"), METHEUS_APP_ID);
    assert_eq!(schema(&reopened), before);
    let name: String = reopened
        .query_row("SELECT name FROM bots", [], |row| row.get(0))
        .unwrap();
    assert_eq!(name, "Bot");
    cause
}

#[test]
fn foreign_key_violation_rolls_back_and_restores_enforcement() {
    let cause = failed_rebuild(Migration {
        apply: |tx| {
            tx.execute_batch(
                "UPDATE bots SET name = 'changed';
                CREATE TABLE migration_child (bot_id BLOB REFERENCES bots(id));
                INSERT INTO migration_child VALUES (x'02');",
            )?;
            Ok(())
        },
        disable_foreign_keys: true,
    });
    assert!(
        cause.downcast_ref::<rusqlite::Error>().is_none(),
        "{cause:#}"
    );
}

#[test]
fn foreign_key_check_query_error_rolls_back_and_restores_enforcement() {
    let cause = failed_rebuild(Migration {
        apply: |tx| {
            tx.execute_batch(
                "UPDATE bots SET name = 'changed';
                CREATE TABLE migration_child (bot_name TEXT REFERENCES bots(name));
                INSERT INTO migration_child VALUES ('changed');",
            )?;
            Ok(())
        },
        disable_foreign_keys: true,
    });
    let sqlite_error = cause
        .downcast_ref::<rusqlite::Error>()
        .expect("SQLite must reject the check query");
    assert!(
        sqlite_error.to_string().contains("foreign key mismatch"),
        "{sqlite_error}"
    );
}

#[test]
fn failed_upgrade_restores_the_original_version_schema_and_rows() {
    let directory = tempfile::tempdir().unwrap();
    let file = NamedTempFile::new_in(directory.path()).unwrap();
    let mut db = open_v1(file.path());
    db.pragma_update(None, "journal_mode", "WAL").unwrap();
    db.execute("INSERT INTO bots (id, name) VALUES (x'01', 'Bot')", [])
        .unwrap();
    let backups = directory.path().join("backups");
    let before = schema(&db);
    let first_step = Migration {
        apply: |tx| {
            (ADD_SETTINGS.apply)(tx)?;
            // A later step needs enforcement off for the whole upgrade.
            tx.execute("UPDATE bots SET id = x'02', name = 'discard'", [])?;
            Ok(())
        },
        disable_foreign_keys: false,
    };
    let failing_step = Migration {
        apply: |tx| {
            tx.execute(
                "INSERT INTO migration_history (bot_id, event) VALUES (x'01', NULL)",
                [],
            )?;
            Ok(())
        },
        disable_foreign_keys: true,
    };
    let err = initialize(
        &mut db,
        Some(file.path()),
        &[MIGRATIONS[0], first_step, failing_step],
    )
    .unwrap_err();
    assert_eq!(err.code(), "database_migration_failed");
    assert!(db.is_autocommit());
    assert_eq!(pragma::<i32>(&db, "foreign_keys"), 1);
    drop(db);

    let mut reopened = open_v1(file.path());
    assert_eq!(pragma::<i32>(&reopened, "user_version"), 1);
    assert_eq!(pragma::<i32>(&reopened, "application_id"), METHEUS_APP_ID);
    assert_eq!(pragma::<String>(&reopened, "journal_mode"), "wal");
    assert_eq!(schema(&reopened), before);
    let name: String = reopened
        .query_row("SELECT name FROM bots", [], |row| row.get(0))
        .unwrap();
    assert_eq!(name, "Bot");
    assert_eq!(
        backup_paths(&backups),
        [backups.join("metheus.sqlite3.pre-upgrade.bak")]
    );
    assert_logged_migration_failure(err);

    initialize(
        &mut reopened,
        Some(file.path()),
        &[MIGRATIONS[0], ADD_SETTINGS, ENCODE_SETTINGS],
    )
    .unwrap();
    assert_eq!(pragma::<i32>(&reopened, "user_version"), 3);
    let value: String = reopened
        .query_row("SELECT value FROM migration_settings", [], |row| row.get(0))
        .unwrap();
    assert_eq!(value, r#""Bot""#);
}

#[test]
fn unconfirmed_rollback_preserves_the_backup_and_logs_its_path() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization, TransactionOperation};

    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("metheus.sqlite3");
    let mut db = open_v1(&database);
    db.authorizer(Some(|context: AuthContext<'_>| match context.action {
        AuthAction::Transaction {
            operation: TransactionOperation::Rollback,
        } => Authorization::Deny,
        _ => Authorization::Allow,
    }));
    let failure = Migration {
        apply: |tx| {
            (ADD_SETTINGS.apply)(tx)?;
            anyhow::bail!("cannot finish upgrade")
        },
        disable_foreign_keys: false,
    };
    let error = initialize(&mut db, Some(&database), &[MIGRATIONS[0], failure]).unwrap_err();
    assert!(!db.is_autocommit());
    let snapshot = directory
        .path()
        .join("backups/metheus.sqlite3.pre-upgrade.bak");
    assert!(snapshot.is_file());
    let logs = capture_logs(|| crate::logging::startup_failure(&anyhow::Error::new(error)));
    assert!(
        logs.contains(&format!("backup_path={}", snapshot.display())),
        "{logs}"
    );
}

#[test]
fn blocked_backup_destination_leaves_the_database_unchanged() {
    let directory = tempfile::tempdir().unwrap();
    let file = NamedTempFile::new_in(directory.path()).unwrap();
    let mut db = open_v1(file.path());
    db.execute("INSERT INTO bots (id, name) VALUES (x'01', 'Bot')", [])
        .unwrap();
    let original = fs::read(file.path()).unwrap();
    let backup_destination = directory.path().join("backups");
    fs::write(&backup_destination, b"operator file").unwrap();

    let error = initialize(&mut db, Some(file.path()), &[MIGRATIONS[0], ADD_SETTINGS]).unwrap_err();
    assert_eq!(error.code(), "database_backup_failed");
    let logs = capture_logs(|| crate::logging::startup_failure(&anyhow::Error::new(error)));
    assert!(
        logs.contains("operation=\"prepare backup directory\""),
        "{logs}"
    );
    assert!(logs.contains("io_kind=Some(AlreadyExists)"), "{logs}");
    assert_eq!(pragma::<i32>(&db, "user_version"), 1);
    assert_eq!(fs::read(file.path()).unwrap(), original);
    assert_eq!(fs::read(backup_destination).unwrap(), b"operator file");
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 2);
}

#[test]
fn contended_backup_times_out_and_removes_the_temporary_file() {
    let directory = tempfile::tempdir().unwrap();
    let file = NamedTempFile::new_in(directory.path()).unwrap();
    let flags =
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_SHARED_CACHE;
    let mut db = Connection::open_with_flags(file.path(), flags).unwrap();
    initialize(&mut db, Some(file.path()), &MIGRATIONS[..1]).unwrap();
    db.execute("INSERT INTO bots (id, name) VALUES (x'01', 'Bot')", [])
        .unwrap();

    // A shared-cache writer blocks backup while the schema pragmas can still read.
    let writer = Connection::open_with_flags(file.path(), flags).unwrap();
    writer
        .execute_batch("BEGIN IMMEDIATE; UPDATE bots SET name = 'uncommitted';")
        .unwrap();
    let original = fs::read(file.path()).unwrap();
    let error = initialize(&mut db, Some(file.path()), &[MIGRATIONS[0], ADD_SETTINGS]).unwrap_err();
    let OpenError::BackupFailed(cause) = error else {
        panic!("expected a backup failure, got {error:?}");
    };
    assert!(
        matches!(
            cause
                .downcast_ref::<rusqlite::Error>()
                .and_then(rusqlite::Error::sqlite_error_code),
            Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
        ),
        "{cause:#}"
    );
    assert_eq!(fs::read(file.path()).unwrap(), original);
    assert_eq!(pragma::<i32>(&db, "user_version"), 1);
    assert!(
        fs::read_dir(directory.path().join("backups"))
            .unwrap()
            .next()
            .is_none()
    );
}

#[test]
fn online_backup_bounds_sqlite_busy_waits_and_restores_source_timeout() {
    let directory = tempfile::tempdir().unwrap();
    let file = NamedTempFile::new_in(directory.path()).unwrap();
    let db = open(file.path()).unwrap();
    let writer = Connection::open(file.path()).unwrap();
    writer.execute_batch("BEGIN EXCLUSIVE").unwrap();

    // Take the exclusive lock after schema validation, as if a writer raced the copy.
    let start = Instant::now();
    let cause = backup::create(&db, file.path(), super::MAIN).unwrap_err();
    let elapsed = start.elapsed();
    assert_eq!(
        cause
            .downcast_ref::<rusqlite::Error>()
            .and_then(rusqlite::Error::sqlite_error_code),
        Some(rusqlite::ErrorCode::DatabaseBusy),
        "{cause:#}"
    );
    assert!(
        (Duration::from_millis(900)..Duration::from_secs(2)).contains(&elapsed),
        "backup should retry for about one second, elapsed {elapsed:?}"
    );
    assert_eq!(
        pragma::<u64>(&db, "busy_timeout"),
        BUSY_TIMEOUT.as_millis() as u64
    );
    assert_eq!(
        fs::read_dir(directory.path().join("backups"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn publishing_a_backup_preserves_an_existing_destination() {
    let directory = tempfile::tempdir().unwrap();
    let temp = NamedTempFile::new_in(directory.path())
        .unwrap()
        .into_temp_path();
    let temp_path = temp.to_path_buf();
    let existing = directory.path().join("snapshot.bak");
    fs::write(&existing, b"existing backup").unwrap();

    let error = backup::publish(temp, &existing, || panic!("the rename must fail")).unwrap_err();
    assert_eq!(error.to_string(), "rename temporary backup");
    assert_eq!(fs::read(&existing).unwrap(), b"existing backup");
    assert!(!temp_path.exists());
}

#[test]
fn failed_backup_directory_sync_rolls_back_publication_and_logs_cleanup_failure() {
    let directory = tempfile::tempdir().unwrap();
    let temp = NamedTempFile::new_in(directory.path())
        .unwrap()
        .into_temp_path();
    let temp_path = temp.to_path_buf();
    let snapshot = directory.path().join("snapshot.bak");
    let sync_calls = std::cell::Cell::new(0);
    let logs = capture_logs(|| {
        let error = backup::publish(temp, &snapshot, || {
            sync_calls.set(sync_calls.get() + 1);
            if sync_calls.get() == 1 {
                assert!(snapshot.is_file());
                assert!(!temp_path.exists());
                return Err(std::io::ErrorKind::WriteZero.into());
            }
            assert!(!snapshot.exists());
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "private cleanup detail",
            ))
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "sync backup directory");
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::WriteZero
        );
    });
    assert_eq!(sync_calls.get(), 2);
    assert!(logs.contains("database_backup_cleanup_failed"), "{logs}");
    assert!(logs.contains("sync backup removal"), "{logs}");
    assert!(logs.contains("PermissionDenied"), "{logs}");
    assert!(!logs.contains("private cleanup detail"), "{logs}");
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);
}

#[test]
fn another_upgrade_before_startup_preserves_the_original_backup() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("metheus.sqlite3");
    let backups = directory.path().join("backups");
    let snapshot = backups.join("metheus.sqlite3.pre-upgrade.bak");
    let mut db = open_v1(&database);
    initialize(&mut db, Some(&database), &[MIGRATIONS[0], ADD_SETTINGS]).unwrap();
    drop(db);
    let original = fs::read(&snapshot).unwrap();

    let mut db = Connection::open(&database).unwrap();
    let failure = Migration {
        apply: |_| anyhow::bail!("later upgrade failed"),
        disable_foreign_keys: false,
    };
    let error = initialize(
        &mut db,
        Some(&database),
        &[MIGRATIONS[0], ADD_SETTINGS, failure],
    )
    .unwrap_err();
    migration_failure(error, (2, 3));
    assert_eq!(pragma::<i32>(&db, "user_version"), 2);
    assert_eq!(fs::read(&snapshot).unwrap(), original);

    initialize(
        &mut db,
        Some(&database),
        &[MIGRATIONS[0], ADD_SETTINGS, ENCODE_SETTINGS],
    )
    .unwrap();
    assert_eq!(pragma::<i32>(&db, "user_version"), 3);
    assert_eq!(fs::read(&snapshot).unwrap(), original);
    assert_eq!(backup_paths(&backups), [snapshot]);
}

#[test]
fn failed_baseline_commit_rolls_back_schema_and_both_header_pragmas() {
    let file = NamedTempFile::new().unwrap();
    let mut db = Connection::open(file.path()).unwrap();
    let failing_baseline = Migration {
        apply: |tx| {
            tx.execute_batch(
                "CREATE TABLE parent (id INTEGER PRIMARY KEY);
                CREATE TABLE child (parent_id INTEGER REFERENCES parent(id) DEFERRABLE INITIALLY DEFERRED);
                INSERT INTO child VALUES (1);",
            )?;
            Ok(())
        },
        disable_foreign_keys: false,
    };
    let err = initialize(&mut db, Some(file.path()), &[failing_baseline]).unwrap_err();
    let cause = migration_failure(err, (0, 1));
    assert_eq!(
        cause
            .downcast_ref::<rusqlite::Error>()
            .and_then(rusqlite::Error::sqlite_error_code),
        Some(rusqlite::ErrorCode::ConstraintViolation),
    );
    assert!(db.is_autocommit());
    assert_eq!(pragma::<i32>(&db, "user_version"), 0);
    assert_eq!(pragma::<i32>(&db, "application_id"), 0);
    assert!(schema(&db).is_empty());
    drop(db);

    let reopened = open(file.path()).unwrap();
    assert_eq!(pragma::<usize>(&reopened, "user_version"), MIGRATIONS.len());
    assert_eq!(pragma::<i32>(&reopened, "application_id"), METHEUS_APP_ID);
}

#[cfg(unix)]
#[test]
fn discarding_a_backup_stays_in_the_locked_home_after_another_takes_its_path() {
    let directory = tempfile::tempdir().unwrap();
    let (path, moved) = (
        directory.path().join("home"),
        directory.path().join("moved"),
    );
    let names = [
        "backups/metheus.sqlite3.pre-upgrade.bak",
        "backups/.metheus.sqlite3.pre-upgrade.tmp",
    ];
    let fill = || {
        fs::create_dir_all(path.join("backups")).unwrap();
        for name in names {
            fs::write(path.join(name), b"snapshot").unwrap();
        }
    };
    fill();
    let home = cap_std::fs::Dir::open_ambient_dir(&path, cap_std::ambient_authority()).unwrap();
    fs::rename(&path, &moved).unwrap();
    fill();
    let logs = capture_logs(|| backup::discard_upgrade_backup(&home, &path));
    assert_eq!(logs, "");
    for name in names {
        assert!(!moved.join(name).exists());
        assert!(path.join(name).exists());
    }
}
