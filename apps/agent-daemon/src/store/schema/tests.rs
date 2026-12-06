use rusqlite::Connection;
use tempfile::NamedTempFile;

use super::{METHEUS_APP_ID, MIGRATIONS, Migration, OpenError, initialize, open};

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

#[test]
fn fresh_and_wal_upgrade_share_a_lossless_migration_sequence() {
    let existing = NamedTempFile::new().unwrap();
    let v1 = open(existing.path()).unwrap();
    v1.pragma_update(None, "journal_mode", "WAL").unwrap();
    v1.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    v1.execute("INSERT INTO bots (id, name) VALUES (x'01', 'Bot')", [])
        .unwrap();

    let migrations = [
        MIGRATIONS[0],
        ADD_SETTINGS,
        ENCODE_SETTINGS,
        REBUILD_SETTINGS,
    ];
    let mut upgraded = Connection::open(existing.path()).unwrap();
    initialize(&mut upgraded, &migrations).unwrap();
    assert_eq!(pragma::<i32>(&upgraded, "user_version"), 4);
    assert_eq!(pragma::<i32>(&upgraded, "application_id"), METHEUS_APP_ID);
    assert_eq!(pragma::<String>(&upgraded, "journal_mode"), "wal");
    assert_eq!(pragma::<i32>(&upgraded, "foreign_keys"), 1);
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
             JOIN migration_history AS history ON history.bot_id = settings.bot_id",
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
    initialize(&mut fresh, &migrations).unwrap();
    assert_eq!(pragma::<i32>(&fresh, "user_version"), 4);
    assert_eq!(pragma::<i32>(&fresh, "application_id"), METHEUS_APP_ID);
    assert_eq!(pragma::<String>(&fresh, "journal_mode"), "delete");
    assert_eq!(schema(&fresh), schema(&upgraded));
}

fn migration_failure(error: OpenError, versions: (i32, i32)) -> anyhow::Error {
    assert_eq!(error.code(), "database_migration_failed");
    let OpenError::MigrationFailed { from, to, cause } = error else {
        panic!("expected a migration failure, got {error:?}");
    };
    assert_eq!((from, to), versions);
    cause
}

fn failed_rebuild(migration: Migration) -> anyhow::Error {
    let file = NamedTempFile::new().unwrap();
    let mut db = open(file.path()).unwrap();
    db.execute("INSERT INTO bots (id, name) VALUES (x'01', 'Bot')", [])
        .unwrap();
    let before = schema(&db);
    let err = initialize(&mut db, &[MIGRATIONS[0], migration]).unwrap_err();
    let cause = migration_failure(err, (1, 2));
    assert!(db.is_autocommit());
    assert_eq!(pragma::<i32>(&db, "foreign_keys"), 1);
    drop(db);

    let reopened = open(file.path()).unwrap();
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
fn failed_upgrade_keeps_the_previous_commit_and_retries_from_that_version() {
    let file = NamedTempFile::new().unwrap();
    let mut db = open(file.path()).unwrap();
    db.pragma_update(None, "journal_mode", "WAL").unwrap();
    db.execute("INSERT INTO bots (id, name) VALUES (x'01', 'Bot')", [])
        .unwrap();
    let failing_step = Migration {
        apply: |tx| {
            tx.execute_batch(
                "UPDATE migration_settings SET value = 'discard';
                CREATE TABLE migration_uncommitted (id INTEGER);
                INSERT INTO migration_history (bot_id, event) VALUES (x'01', NULL);",
            )?;
            Ok(())
        },
        disable_foreign_keys: true,
    };
    let err = initialize(&mut db, &[MIGRATIONS[0], ADD_SETTINGS, failing_step]).unwrap_err();
    migration_failure(err, (2, 3));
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

    initialize(
        &mut reopened,
        &[MIGRATIONS[0], ADD_SETTINGS, ENCODE_SETTINGS],
    )
    .unwrap();
    assert_eq!(pragma::<i32>(&reopened, "user_version"), 3);
    assert_eq!(settings(&reopened), r#""Bot""#);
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
    let err = initialize(&mut db, &[failing_baseline]).unwrap_err();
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
    assert_eq!(pragma::<i32>(&reopened, "user_version"), 1);
    assert_eq!(pragma::<i32>(&reopened, "application_id"), METHEUS_APP_ID);
}
