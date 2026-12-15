use super::{MIGRATIONS, Migration, OpenError, backup_paths, initialize, open, pragma};
use crate::store::Store;
use crate::store::vault::{KeySource, ProtectionError, References};
use rusqlite::{Connection, params};
use serde_json::json;
use std::fs;

const SECRET: &str = "vault-secret-marker";
const KEY: &[u8; 32] = b"schema-fixture-vault-key-bytes-v";

fn ciphertext(db: &Connection, handle: &str) -> Vec<u8> {
    db.query_row(
        "SELECT secret_ciphertext FROM vault_fields WHERE handle = ?1 AND name = 'password'",
        [handle],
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
async fn migration_snapshots_contain_only_ciphertext() {
    let directory = tempfile::tempdir().unwrap();
    let home = directory.path().join(".metheus");
    fs::create_dir(&home).unwrap();
    let database = home.join("metheus.sqlite3");
    fs::File::create(&database).unwrap();
    let path = directory.path().join("vault.key");
    fs::write(&path, KEY).unwrap();
    let source = KeySource::select(&home, Some(&path));
    let store = Store::recover_on_startup(open(&database).unwrap(), source.clone()).unwrap();
    let credential = store.vault().create(serde_json::from_value(json!({
        "kind":"login", "name":"Fixture", "allowedHosts":["api.example.test"],
        "fields":[{"name":"password", "value":SECRET}, {"name":"username", "value":"fixture-account"}, {"name":"totp", "value":null}]
    })).unwrap()).await.unwrap();
    let credential = serde_json::to_value(credential).unwrap();
    let handle = credential["handle"].as_str().unwrap();
    drop(store);
    let db = open(&database).unwrap();
    let current = i32::try_from(MIGRATIONS.len()).unwrap();
    assert_eq!(pragma::<i32>(&db, "user_version"), current);
    assert_secret_free(&fs::read(&database).unwrap());
    let first_envelope = ciphertext(&db, handle);
    let store = Store::recover_on_startup(db, source.clone()).unwrap();
    let vault = store.vault();
    let refs = References::from([(handle.into(), ["password".into(), "username".into()].into())]);
    let saved = vault.resolve_saved(refs.clone()).await.unwrap().unwrap();
    assert_eq!(saved[handle].fields["password"].value(), SECRET);
    assert_eq!(saved[handle].fields["username"].value(), "fixture-account");
    let absent = References::from([(handle.into(), ["totp".into()].into())]);
    assert!(vault.resolve_saved(absent).await.unwrap().is_none());
    vault
        .update(
            handle.into(),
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
    let envelope = ciphertext(&db, handle);
    assert_ne!(envelope, first_envelope);
    let mut migrations = MIGRATIONS.to_vec();
    migrations.push(Migration {
        apply: |_| Ok(()),
        disable_foreign_keys: false,
    });
    initialize(&mut db, Some(&database), &migrations).unwrap();
    assert!(matches!(
        initialize(&mut db, Some(&database), MIGRATIONS),
        Err(OpenError::SchemaTooNew {
            found_version,
            supported_version,
        }) if found_version == current + 1 && supported_version == current
    ));
    assert_eq!(pragma::<i32>(&db, "user_version"), current + 1);
    assert_eq!(ciphertext(&db, handle), envelope);
    drop(db);

    let snapshot = backup_paths(&home.join("backups"))
        .into_iter()
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(&format!("metheus.sqlite3.v{current}-"))
        })
        .unwrap();
    assert_secret_free(&fs::read(&snapshot).unwrap());
    let rollback_db = home.join("rollback.sqlite3");
    fs::copy(&snapshot, &rollback_db).unwrap();
    let restored = open(&rollback_db).unwrap();
    assert_eq!(pragma::<i32>(&restored, "user_version"), current);
    assert_eq!(ciphertext(&restored, handle), envelope);

    let store = Store::recover_on_startup(restored, source).unwrap();
    let vault = store.vault();
    let saved = vault.resolve_saved(refs).await.unwrap().unwrap();
    assert_eq!(saved[handle].fields["password"].value(), SECRET);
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
        let refs = References::from([(handle.into(), [field.into()].into())]);
        let result = vault.resolve_saved(refs).await;
        assert!(matches!(
            result
                .err()
                .and_then(|error| error.downcast::<ProtectionError>().ok()),
            Some(ProtectionError::CiphertextUnreadable)
        ));
    }
}
