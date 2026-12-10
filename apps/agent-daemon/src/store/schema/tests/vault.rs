use std::fs;

use rusqlite::{Connection, params};
use serde_json::json;

use super::{KeySource, MIGRATIONS, Migration, backup_paths, initialize, open, pragma};
use crate::store::Store;
use crate::store::schema::{OpenError, initialize_with_key, open_with_key};
use crate::store::vault::{ProtectionError, References};

const HANDLE: &str = "vault:fixture";
const SECRET: &str = "legacy-vault-secret-marker";
const KEY: &[u8; 32] = b"legacy-fixture-vault-key-bytes-v";

fn ciphertext(db: &Connection) -> Vec<u8> {
    db.query_row(
        "SELECT secret_ciphertext FROM vault_fields WHERE handle = ?1 AND name = 'password'",
        [HANDLE],
        |row| row.get(0),
    )
    .unwrap()
}

fn assert_secret_free(bytes: &[u8]) {
    for marker in [SECRET.as_bytes(), KEY.as_slice()] {
        assert!(!bytes.windows(marker.len()).any(|window| window == marker));
    }
}

#[tokio::test]
async fn populated_v7_upgrade_retries_and_later_migration_snapshots_contain_only_ciphertext() {
    let directory = tempfile::tempdir().unwrap();
    let home = directory.path().join(".metheus");
    fs::create_dir(&home).unwrap();
    let database = home.join("metheus.sqlite3");
    let mut db = Connection::open(&database).unwrap();
    initialize(&mut db, Some(&database), &MIGRATIONS[..7]).unwrap();
    let metadata = json!({"kind":"login","name":"Fixture","description":null,
        "allowedHosts":["api.example.test"],"requireApprovalOnUse":false,"allowInQuery":false});
    db.execute(
        "INSERT INTO vault_credentials (handle, revision, metadata, created_at, updated_at)
         VALUES (?1, 1, ?2, 'now', 'now')",
        params![HANDLE, metadata.to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO vault_fields (handle, name, label, secret, public_value, secret_value)
         VALUES (?1, 'password', 'Password', 1, NULL, ?2),
                (?1, 'username', 'Username', 0, 'fixture-account', NULL),
                (?1, 'totp', 'TOTP', 1, NULL, NULL)",
        params![HANDLE, SECRET],
    )
    .unwrap();
    drop(db);

    let failure = open(&database).unwrap_err();
    let cause = super::migration_failure(failure, (7, 8));
    assert!(matches!(
        cause.downcast_ref::<ProtectionError>(),
        Some(ProtectionError::KeyUnavailable)
    ));
    let db = Connection::open(&database).unwrap();
    assert_eq!(pragma::<i32>(&db, "user_version"), 7);
    let legacy: String = db
        .query_row(
            "SELECT secret_value FROM vault_fields WHERE name = 'password'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(legacy, SECRET);
    drop(db);

    let path = directory.path().join("vault.key");
    fs::write(&path, KEY).unwrap();
    let source = KeySource::select(&home, Some(&path));
    let db = open_with_key(&database, &source).unwrap();
    assert_eq!(pragma::<i32>(&db, "user_version"), 8);
    assert_secret_free(&fs::read(&database).unwrap());
    let first_envelope = ciphertext(&db);
    let store = Store::recover_on_startup(db, source.clone()).unwrap();
    let vault = store.vault();
    let refs = References::from([(HANDLE.into(), ["password".into(), "username".into()].into())]);
    let saved = vault.resolve_saved(refs.clone()).await.unwrap().unwrap();
    assert_eq!(saved[HANDLE].fields["password"].value(), SECRET);
    assert_eq!(saved[HANDLE].fields["username"].value(), "fixture-account");
    let absent = References::from([(HANDLE.into(), ["totp".into()].into())]);
    assert!(vault.resolve_saved(absent).await.unwrap().is_none());
    vault
        .update(
            HANDLE.into(),
            serde_json::from_value(json!({
                "fields": [{"name": "password", "value": SECRET}],
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    drop(vault);
    drop(store);

    let mut db = Connection::open(&database).unwrap();
    let envelope = ciphertext(&db);
    assert_ne!(envelope, first_envelope);
    let mut migrations = MIGRATIONS.to_vec();
    migrations.push(Migration {
        apply: |_, _| Ok(()),
        disable_foreign_keys: false,
    });
    initialize_with_key(&mut db, Some(&database), &migrations, &source).unwrap();
    assert!(matches!(
        initialize_with_key(&mut db, Some(&database), MIGRATIONS, &source),
        Err(OpenError::SchemaTooNew {
            found_version: 9,
            supported_version: 8,
        })
    ));
    assert_eq!(pragma::<i32>(&db, "user_version"), 9);
    assert_eq!(ciphertext(&db), envelope);
    drop(db);

    let snapshot = backup_paths(&home.join("backups"))
        .into_iter()
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("metheus.sqlite3.v8-")
        })
        .unwrap();
    assert_secret_free(&fs::read(&snapshot).unwrap());
    let rollback_db = home.join("rollback.sqlite3");
    fs::copy(&snapshot, &rollback_db).unwrap();
    let restored = open_with_key(&rollback_db, &source).unwrap();
    assert_eq!(pragma::<i32>(&restored, "user_version"), 8);
    assert_eq!(ciphertext(&restored), envelope);

    let store = Store::recover_on_startup(restored, source).unwrap();
    let vault = store.vault();
    let saved = vault.resolve_saved(refs).await.unwrap().unwrap();
    assert_eq!(saved[HANDLE].fields["password"].value(), SECRET);
    let mut unknown_version = envelope.clone();
    unknown_version[0] = 255;
    let mut modified_tag = envelope.clone();
    *modified_tag.last_mut().unwrap() ^= 1;
    for (field, invalid) in [
        ("totp", envelope),
        ("password", modified_tag),
        ("password", unknown_version),
        ("password", vec![1]),
    ] {
        store
            .with_connection(move |db| {
                db.execute(
                    "UPDATE vault_fields SET secret_ciphertext = ?1 WHERE name = ?2",
                    params![invalid, field],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let refs = References::from([(HANDLE.into(), [field.into()].into())]);
        let result = vault.resolve_saved(refs).await;
        assert!(matches!(
            result
                .err()
                .and_then(|error| error.downcast::<ProtectionError>().ok()),
            Some(ProtectionError::CiphertextUnreadable)
        ));
    }
}
