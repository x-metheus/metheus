mod mcp;
mod v4;
mod vault;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use tempfile::NamedTempFile;

use super::{
    BUSY_TIMEOUT, KeySource, METHEUS_APP_ID, MIGRATIONS, Migration, OpenError, backup, initialize,
    open,
};

#[test]
fn private_computer_schemas_are_refused_before_backup_or_migration() {
    // The private builds appended only pause, help and handback to schema 9.
    let private = [&MIGRATIONS[..9], &MIGRATIONS[13..16]].concat();
    for (version, wal) in [(10, false), (11, false), (12, false), (12, true)] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("daemon.db");
        let mut db = Connection::open(&path).unwrap();
        if wal {
            db.pragma_update(None, "journal_mode", "WAL").unwrap();
            db.set_db_config(
                rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
                true,
            )
            .unwrap();
        }
        initialize(&mut db, None, &private[..version]).unwrap();
        db.execute_batch(
            "INSERT INTO bots (id, name) VALUES (zeroblob(16), 'Bot');
             INSERT INTO bot_computer_pauses (bot_id) VALUES (zeroblob(16));",
        )
        .unwrap();
        drop(db);
        let before = fs::read(&path).unwrap();
        let wal_path = directory.path().join("daemon.db-wal");
        let before_wal = wal.then(|| fs::read(&wal_path).unwrap());
        let error = open(&path).unwrap_err();
        assert_eq!(error.code(), "database_private_computer_schema");
        assert!(
            fs::read(&path).unwrap() == before,
            "database changed at v{version}"
        );
        assert!(
            fs::read(&wal_path).ok() == before_wal,
            "WAL changed at v{version}"
        );
        assert!(!directory.path().join("backups").exists());
    }
}

#[tokio::test]
async fn v13_pending_card_and_new_computer_help_share_the_timeline() -> anyhow::Result<()> {
    use crate::store::Store;
    use crate::store::timeline::{ComputerHelp, HelpReason, HelpStatus};
    use serde_json::json;
    use uuid::Uuid;

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("daemon.db");
    let mut db = Connection::open(&path)?;
    initialize(&mut db, None, &MIGRATIONS[..13])?;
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
         INSERT INTO messages VALUES (1, zeroblob(16), 0, 'Review this');
         INSERT INTO messages VALUES (2, zeroblob(16), 1, 'Ready');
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

    let mut db = Connection::open(&path)?;
    assert_eq!(pragma::<i32>(&db, "user_version"), 20);
    let fresh = super::open_in_memory()?;
    assert_eq!(schema(&db), schema(&fresh));
    let before = fs::read(&path)?;
    assert!(matches!(
        initialize(&mut db, Some(&path), &MIGRATIONS[..13]),
        Err(OpenError::SchemaTooNew {
            found_version: 20,
            supported_version: 13
        })
    ));
    drop(db);
    assert_eq!(fs::read(&path)?, before);
    Ok(())
}

#[tokio::test]
async fn upgrading_v18_preserves_name_order_and_appends_new_bots() -> anyhow::Result<()> {
    use crate::store::Store;
    use uuid::Uuid;

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("daemon.db");
    let mut db = Connection::open(&path)?;
    initialize(&mut db, None, &MIGRATIONS[..18])?;
    for (id, name) in [(3, "ALPHA"), (1, "Beta"), (2, "alpha")] {
        db.execute(
            "INSERT INTO bots (id, name) VALUES (?1, ?2)",
            rusqlite::params![Uuid::from_u128(id).as_bytes(), name],
        )?;
    }
    drop(db);

    let store = Store::open(&path)?;
    store.create_bot("Aardvark".into()).await?;
    let bots = store.list_bots().await?;
    assert_eq!(
        bots.iter().map(|bot| bot.name.as_str()).collect::<Vec<_>>(),
        ["alpha", "ALPHA", "Beta", "Aardvark"]
    );
    for bot in bots {
        let profile = serde_json::to_value(bot)?;
        assert!(profile.get("pinned").is_none());
        assert!(profile.get("space").is_none());
    }
    Ok(())
}

#[tokio::test]
async fn upgrading_v19_keeps_pins_and_order_in_home() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("daemon.db");
    let mut db = Connection::open(&path)?;
    initialize(&mut db, None, &MIGRATIONS[..19])?;
    db.execute_batch(
        "INSERT INTO bots (id, name, position, pin_position) VALUES
         (randomblob(16), 'A', 4, NULL), (randomblob(16), 'B', 1, 2),
         (randomblob(16), 'C', 3, NULL), (randomblob(16), 'D', 2, 1);",
    )?;
    drop(db);

    let store = crate::store::Store::open(&path)?;
    let bots = store.list_bots().await?;
    assert_eq!(
        bots.iter()
            .map(|b| (b.name.as_str(), b.pinned, b.space))
            .collect::<Vec<_>>(),
        [
            ("D", true, None),
            ("B", true, None),
            ("C", false, None),
            ("A", false, None)
        ]
    );
    Ok(())
}

#[test]
fn upgrading_v17_moves_question_work_to_the_card_and_removes_only_its_chat_output()
-> anyhow::Result<()> {
    let mut db = Connection::open_in_memory()?;
    initialize(&mut db, None, &MIGRATIONS[..17])?;
    db.execute_batch(r#"
        INSERT INTO bots (id, name) VALUES (zeroblob(16), 'Bot');
        INSERT INTO messages VALUES (1, zeroblob(16), 1, 'Choose'), (2, zeroblob(16), 0, ''), (3, zeroblob(16), 0, '');
        INSERT INTO message_cards VALUES (1, '[]');
        INSERT INTO card_responses (message_id, bot_id, request_id, response) VALUES
            (2, zeroblob(16), randomblob(16), '{}'), (3, zeroblob(16), randomblob(16), '{}');
        INSERT INTO card_requests (message_id, card_id, group_id, item_key, blocking, repeatable, response_id)
            VALUES (1, randomblob(16), '', '', 1, 0, 2), (1, randomblob(16), 'deploy', '', 0, 0, 3);
        INSERT INTO conversation_work (message_id, status) VALUES (2, 'interrupted'), (3, 'completed');
        INSERT INTO conversation_timeline (bot_id, kind, message_id, settled) VALUES
            (zeroblob(16), 'message', 1, 1), (zeroblob(16), 'message', 2, 0), (zeroblob(16), 'message', 3, 1);
        INSERT INTO conversation_events (bot_id, name, data) VALUES
            (zeroblob(16), 'message', '{"id":2}'), (zeroblob(16), 'item', '{"message":{"id":2}}'),
            (zeroblob(16), 'item', '{"message":{"id":1}}'), (zeroblob(16), 'message', '{"id":3}');
    "#)?;
    initialize(&mut db, None, MIGRATIONS)?;
    let ids = |sql| db.query_row(sql, [], |row| row.get::<_, String>(0));
    assert_eq!(
        ids("SELECT group_concat(message_id ORDER BY position) FROM conversation_timeline")?,
        "1,3"
    );
    assert_eq!(
        ids("SELECT group_concat(id ORDER BY id) FROM conversation_messages")?,
        "1,3"
    );
    assert_eq!(
        ids("SELECT group_concat(id ORDER BY id) FROM conversation_events")?,
        "3,4"
    );
    assert_eq!(
        ids("SELECT group_concat(message_id) FROM conversation_timeline WHERE settled = 0")?,
        "1"
    );
    assert_eq!(
        ids("SELECT status FROM conversation_work WHERE message_id = 2")?,
        "interrupted"
    );
    assert_eq!(
        ids("SELECT group_concat(response_id ORDER BY response_id) FROM card_requests")?,
        "2,3"
    );
    Ok(())
}

#[test]
fn upgrading_v15_keeps_existing_takeovers_paused() {
    let file = NamedTempFile::new().unwrap();
    let mut db = Connection::open(file.path()).unwrap();
    initialize(&mut db, Some(file.path()), &MIGRATIONS[..15]).unwrap();
    db.execute_batch(
        "INSERT INTO bots (id, name) VALUES (zeroblob(16), 'Bot');
         INSERT INTO bot_computer_pauses VALUES (zeroblob(16));",
    )
    .unwrap();
    drop(db);
    let db = open(file.path()).unwrap();
    let handed_back: bool = db
        .query_row("SELECT handed_back FROM bot_computer_pauses", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(!handed_back);
}

#[test]
fn a_v9_mcp_directory_upgrades_to_revision_aware_card_responses() {
    let mut db = Connection::open_in_memory().unwrap();
    initialize(&mut db, None, &MIGRATIONS[..9]).unwrap();
    let v9 = schema(&db);
    assert!(v9.iter().any(|(_, name, _)| name == "mcp_directory"));
    assert!(!v9.iter().any(|(_, name, _)| name == "card_requests"));

    initialize(&mut db, None, &MIGRATIONS[..13]).unwrap();
    assert_eq!(pragma::<i32>(&db, "user_version"), 13);
    let upgraded = schema(&db);
    assert!(upgraded.iter().any(|(_, name, _)| name == "mcp_directory"));
    assert!(
        upgraded
            .iter()
            .any(|(_, name, _)| name == "bot_card_sources")
    );
    db.prepare("SELECT displayed_revision, request_fingerprint FROM card_responses")
        .unwrap();
}

const ADD_SETTINGS: Migration = Migration {
    apply: |tx, _| {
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
    apply: |tx, _| {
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
    apply: |tx, _| {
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
    let mut upgraded = Connection::open(&existing).unwrap();
    initialize(&mut upgraded, Some(&existing), &migrations).unwrap();
    let [backup] = backup_paths(&backups).try_into().unwrap();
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

fn assert_logged_backup(error: OpenError, path: &Path) {
    let diagnostics = error.to_string();
    assert!(
        diagnostics.contains(&path.display().to_string()),
        "{diagnostics}"
    );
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
    assert!(
        logs.contains(&format!("backup_path={}", path.display())),
        "{logs}"
    );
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
        apply: |tx, _| {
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
        apply: |tx, _| {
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
fn failed_upgrade_keeps_the_previous_commit_and_retries_from_that_version() {
    let directory = tempfile::tempdir().unwrap();
    let file = NamedTempFile::new_in(directory.path()).unwrap();
    let mut db = open_v1(file.path());
    db.pragma_update(None, "journal_mode", "WAL").unwrap();
    db.execute("INSERT INTO bots (id, name) VALUES (x'01', 'Bot')", [])
        .unwrap();
    let backups = directory.path().join("backups");
    fs::create_dir(&backups).unwrap();
    for second in ["00", "01"] {
        let filename = format!(
            "metheus.sqlite3.v1-20000101T0000{second}.000000000Z-00000000000040008000000000000000.bak"
        );
        fs::write(backups.join(filename), b"older snapshot").unwrap();
    }
    let failing_step = Migration {
        apply: |tx, _| {
            tx.execute_batch(
                "UPDATE migration_settings SET value = 'discard';
                CREATE TABLE migration_uncommitted (id INTEGER);
                INSERT INTO migration_history (bot_id, event) VALUES (x'01', NULL);",
            )?;
            Ok(())
        },
        disable_foreign_keys: true,
    };
    let err = initialize(
        &mut db,
        Some(file.path()),
        &[MIGRATIONS[0], ADD_SETTINGS, failing_step],
    )
    .unwrap_err();
    assert_eq!(err.code(), "database_migration_failed");
    let v1_backup = backup_paths(&backups).into_iter().max().unwrap();
    assert_logged_backup(err, &v1_backup);
    assert_eq!(
        pragma::<i32>(&Connection::open(&v1_backup).unwrap(), "user_version"),
        1
    );
    assert_eq!(pragma::<i32>(&db, "foreign_keys"), 1);
    drop(db);

    let mut reopened = Connection::open(file.path()).unwrap();
    assert_eq!(pragma::<i32>(&reopened, "user_version"), 2);
    assert_eq!(pragma::<i32>(&reopened, "application_id"), METHEUS_APP_ID);
    assert_eq!(pragma::<String>(&reopened, "journal_mode"), "wal");
    assert!(
        !schema(&reopened)
            .iter()
            .any(|(_, name, _)| name == "migration_uncommitted")
    );
    let settings = |db: &Connection| {
        db.query_row("SELECT value FROM migration_settings", [], |row| {
            row.get::<_, String>(0)
        })
        .unwrap()
    };
    assert_eq!(settings(&reopened), "Bot");

    let err = initialize(
        &mut reopened,
        Some(file.path()),
        &[MIGRATIONS[0], ADD_SETTINGS, failing_step],
    )
    .unwrap_err();
    assert_eq!(err.code(), "database_migration_failed");
    let preserved = backup_paths(&backups);
    assert_eq!(preserved.len(), 4);
    assert!(preserved.contains(&v1_backup));
    let v2_backup = preserved.iter().max().unwrap();
    assert_logged_backup(err, v2_backup);
    let snapshot = Connection::open(v2_backup).unwrap();
    assert_eq!(pragma::<i32>(&snapshot, "user_version"), 2);
    assert_eq!(settings(&snapshot), "Bot");
    drop(snapshot);

    initialize(
        &mut reopened,
        Some(file.path()),
        &[MIGRATIONS[0], ADD_SETTINGS, ENCODE_SETTINGS],
    )
    .unwrap();
    assert_eq!(pragma::<i32>(&reopened, "user_version"), 3);
    assert_eq!(settings(&reopened), r#""Bot""#);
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
    let cause = backup::create(&db, file.path(), 1).unwrap_err();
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
fn successful_upgrades_keep_only_the_three_newest_automatic_backups() {
    let directory = tempfile::tempdir().unwrap();
    let seed = NamedTempFile::new_in(directory.path()).unwrap();
    drop(open_v1(seed.path()));
    let database = directory.path().join("metheus.sqlite3");
    let backups = directory.path().join("backups");
    fs::create_dir(&backups).unwrap();
    let operator_files = [
        "metheus.sqlite3.v1-20000101T000000.000000000Z-manual.bak",
        "metheus.sqlite3.v1-20000101T000000.000000000Z-00000000000000000000000000000000.bak",
        "metheus.sqlite3.v1-20000101T000000.000000000Z-0000000000004000c000000000000000.bak",
    ];
    for name in operator_files {
        fs::write(backups.join(name), b"operator snapshot").unwrap();
    }
    let subdirectory = backups
        .join("metheus.sqlite3.v1-20000101T000000.000000000Z-00000000000040008000000000000000.bak");
    fs::create_dir(&subdirectory).unwrap();

    let mut published = Vec::new();
    for _ in 0..5 {
        fs::copy(seed.path(), &database).unwrap();
        let before = backup_paths(&backups);
        let mut db = Connection::open(&database).unwrap();
        initialize(&mut db, Some(&database), &[MIGRATIONS[0], ADD_SETTINGS]).unwrap();
        let after = backup_paths(&backups);
        let [snapshot] = after
            .iter()
            .filter(|path| !before.contains(path))
            .cloned()
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        published.push(snapshot);
    }

    assert!(!published[0].exists());
    assert!(!published[1].exists());
    assert!(published[2..].iter().all(|path| path.is_file()));
    for name in operator_files {
        assert_eq!(
            fs::read(backups.join(name)).unwrap(),
            b"operator snapshot",
            "{name}"
        );
    }
    assert!(subdirectory.is_dir());
}

#[test]
fn pruning_io_failure_warns_after_committing_the_upgrade() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("metheus.sqlite3");
    fs::File::create(&database).unwrap();
    let mut db = open_v1(&database);
    let migration = Migration {
        apply: |tx, source| {
            (ADD_SETTINGS.apply)(tx, source)?;
            // Simulate the backup directory becoming unavailable during the migration.
            let parent = Path::new(tx.path().unwrap()).parent().unwrap();
            let backups = parent.join("backups");
            fs::rename(&backups, parent.join("moved-backups"))?;
            fs::write(backups, b"operator file")?;
            Ok(())
        },
        disable_foreign_keys: false,
    };
    let logs = capture_logs(|| {
        initialize(&mut db, Some(&database), &[MIGRATIONS[0], migration]).unwrap();
    });
    assert!(
        logs.lines()
            .any(|line| line.contains("WARN") && line.contains("database_backup_prune_failed")),
        "{logs}"
    );
    assert_eq!(pragma::<i32>(&db, "user_version"), 2);
    assert_eq!(
        backup_paths(&directory.path().join("moved-backups")).len(),
        1
    );
}

#[test]
fn failed_baseline_commit_rolls_back_schema_and_both_header_pragmas() {
    let file = NamedTempFile::new().unwrap();
    let mut db = Connection::open(file.path()).unwrap();
    let failing_baseline = Migration {
        apply: |tx, _| {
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
