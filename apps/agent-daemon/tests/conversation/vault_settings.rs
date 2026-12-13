#[cfg(any(target_os = "macos", windows))]
#[path = "vault_settings/native.rs"]
mod native;

use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};

use super::host_tools::pair;
use super::{Daemon, Provider, settings_command, settings_json, unauthenticated_client};

pub(super) const SECRETS: &[&str] = &[
    "fixture-vault-api-token",
    "fixture-vault-login-password",
    "fixture-vault-login-totp",
    "fixture-vault-custom-value",
    "fixture-vault-rotated-password",
];
const PATH: &str = "/settings/credential-vault";

#[tokio::test]
async fn paired_settings_rotate_and_clear_vault_fields_across_daemon_restart() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let provider = Provider::start().await;
    let daemon = Daemon::launch(settings_command(&db, &provider)).await;
    let client = unauthenticated_client();
    let api_token = json!({
        "kind": "api_token", "name": "Git API", "allowedHosts": ["API.GitHub.COM."],
        "fields": [
            {"name": "token", "value": SECRETS[0]},
            {"name": "header_name", "value": "Authorization"},
        ],
    });
    let login = json!({
        "kind": "login", "name": "Login", "description": "Work account",
        "allowedHosts": ["*.bücher.example", "api.example.com:8443", "http://[::1]:8080"],
        "fields": [
            {"name": "username", "value": "lumen"},
            {"name": "password", "value": SECRETS[1]},
            {"name": "totp_secret", "value": SECRETS[2]},
        ],
    });
    let custom = json!({
        "kind": "custom", "name": "Command credential",
        "fields": [{"name": "username", "label": "Command input", "value": SECRETS[3]}],
    });
    let response = client
        .post(format!("{}{PATH}", daemon.url))
        .json(&api_token)
        .send()
        .await
        .unwrap();
    assert_eq!(
        settings_json(response, StatusCode::UNAUTHORIZED).await["code"],
        "device_pairing_required"
    );
    let token = pair(&daemon, &client, "Credential Vault Settings").await;
    let api = VaultApi {
        daemon: &daemon,
        client: &client,
        token: &token,
    };
    assert_eq!(
        api.call(Method::GET, "", None, StatusCode::OK).await,
        json!([])
    );

    for body in [&api_token, &login] {
        let mut missing = body.clone();
        missing["allowedHosts"] = json!([]);
        assert_eq!(
            api.create(missing, StatusCode::BAD_REQUEST).await["code"],
            "vault_hosts_required"
        );
    }
    for host in [
        "*",
        "*.*",
        "*.com",
        "api.*.example",
        "*.example.com:8443",
        "http://*.internal.corp",
        "user@api.example.com",
        "api.example.com:0",
        "api.example.com/",
        "api.example.com?query",
        "api.example.com#fragment",
        "api%2eexample.com",
        "api.example.com..",
        "http://8.8.8.8",
        "http://169.254.169.254",
        "https://[::ffff:169.254.169.254]",
        "0.1.2.3",
        "100.64.0.1",
        "224.0.0.1",
    ] {
        let mut invalid = api_token.clone();
        invalid["allowedHosts"] = json!([host]);
        let problem = api.create(invalid, StatusCode::BAD_REQUEST).await;
        assert_eq!(problem["code"], "vault_host_invalid", "{host}");
        assert_eq!(problem["field"], "allowedHosts", "{host}");
    }
    let mut missing = login.clone();
    missing["fields"][1]["value"] = json!(null);
    let problem = api.create(missing, StatusCode::BAD_REQUEST).await;
    assert_eq!(problem["code"], "vault_field_required");
    assert_eq!(problem["field"], "fields.password.value");

    let mut duplicate = login.clone();
    duplicate["fields"][1]["name"] = json!("username");
    let problem = api.create(duplicate, StatusCode::BAD_REQUEST).await;
    assert_eq!(problem["code"], "vault_field_name_duplicate");
    assert_eq!(problem["field"], "fields.1.name");

    let mut spoofed = login.clone();
    spoofed["fields"][1]["secret"] = json!(false);
    assert_eq!(
        api.create(spoofed, StatusCode::UNPROCESSABLE_ENTITY).await["code"],
        "request_invalid"
    );

    let saved_token = api.create(api_token, StatusCode::CREATED).await;
    assert_eq!(saved_token["kind"], "api_token");
    assert_eq!(saved_token["allowedHosts"], json!(["api.github.com"]));
    assert_eq!(
        field(&saved_token, "token"),
        &json!({"name":"token", "secret":true, "hasValue":true})
    );
    assert_eq!(field(&saved_token, "header_name")["value"], "Authorization");
    let saved_login = api.create(login, StatusCode::CREATED).await;
    assert_eq!(
        saved_login["allowedHosts"],
        json!([
            "*.xn--bcher-kva.example",
            "api.example.com:8443",
            "http://[::1]:8080"
        ])
    );
    assert_eq!(saved_login["requireApprovalOnUse"], false);
    assert_eq!(saved_login["allowInQuery"], false);
    assert_eq!(saved_login["revision"], 1);
    assert!(saved_login["createdAt"].is_string());
    assert!(saved_login["lastUsedAt"].is_null());
    assert_eq!(field(&saved_login, "username")["value"], "lumen");
    assert_eq!(field(&saved_login, "password")["hasValue"], true);
    let saved_custom = api.create(custom, StatusCode::CREATED).await;
    assert_eq!(saved_custom["allowedHosts"], json!([]));
    assert_eq!(
        field(&saved_custom, "username"),
        &json!({"name":"username", "label":"Command input", "secret":true, "hasValue":true})
    );
    let handle = saved_login["handle"].as_str().unwrap();
    assert!(handle.starts_with("vault:"));
    let current = api.call(Method::GET, "", None, StatusCode::OK).await;
    for saved in [&saved_token, &saved_login, &saved_custom] {
        assert!(current.as_array().unwrap().contains(saved));
    }
    for saved in [&saved_token, &saved_login] {
        let handle = saved["handle"].as_str().unwrap();
        assert_eq!(
            api.call(
                Method::PATCH,
                handle,
                Some(json!({"allowedHosts": []})),
                StatusCode::BAD_REQUEST
            )
            .await["code"],
            "vault_hosts_required"
        );
        assert_eq!(
            &api.call(Method::GET, handle, None, StatusCode::OK).await,
            saved
        );
    }
    daemon.stop().await;

    let daemon = Daemon::launch(settings_command(&db, &provider)).await;
    let api = VaultApi {
        daemon: &daemon,
        client: &client,
        token: &token,
    };
    assert_eq!(
        api.call(Method::GET, "", None, StatusCode::OK).await,
        current
    );
    assert_eq!(
        api.call(Method::GET, handle, None, StatusCode::OK).await,
        saved_login
    );
    let rotated = api.call(Method::PATCH, handle, Some(json!({
        "revision": 1, "name": "Work Login", "description": null,
        "allowedHosts": ["http://127.0.0.1:8080", "http://192.168.0.10", "http://[fd00::1]", "http://local.internal"],
        "requireApprovalOnUse": true, "allowInQuery": true,
        "fields": [{"name": "password", "value": SECRETS[4]}],
    })), StatusCode::OK).await;
    assert_eq!(rotated["name"], "Work Login");
    assert!(rotated["description"].is_null());
    assert_eq!(
        rotated["allowedHosts"],
        json!([
            "http://127.0.0.1:8080",
            "http://192.168.0.10",
            "http://[fd00::1]",
            "http://local.internal"
        ])
    );
    assert_eq!(rotated["requireApprovalOnUse"], true);
    assert_eq!(rotated["allowInQuery"], true);
    assert_eq!(rotated["revision"], 2);
    assert_eq!(rotated["handle"], handle);
    assert_eq!(field(&rotated, "username"), field(&saved_login, "username"));
    assert_eq!(
        field(&rotated, "totp_secret"),
        field(&saved_login, "totp_secret")
    );
    assert_eq!(field(&rotated, "password")["hasValue"], true);
    assert_eq!(
        api.call(
            Method::PATCH,
            handle,
            Some(json!({"revision": 1, "name": "Stale"})),
            StatusCode::CONFLICT
        )
        .await["code"],
        "vault_revision_conflict"
    );
    let cleared = api
        .call(
            Method::PATCH,
            handle,
            Some(json!({
                "revision": 2, "fields": [{"name": "totp_secret", "value": null}],
            })),
            StatusCode::OK,
        )
        .await;
    assert_eq!(cleared["revision"], 3);
    assert_eq!(field(&cleared, "totp_secret")["hasValue"], false);
    assert_eq!(field(&cleared, "password")["hasValue"], true);
    assert_eq!(
        api.call(Method::GET, handle, None, StatusCode::OK).await,
        cleared
    );
    api.call(Method::DELETE, handle, None, StatusCode::NO_CONTENT)
        .await;
    assert_eq!(
        api.call(Method::GET, handle, None, StatusCode::NOT_FOUND)
            .await["code"],
        "vault_credential_not_found"
    );
    assert_eq!(
        api.call(Method::GET, "", None, StatusCode::OK)
            .await
            .as_array()
            .unwrap()
            .len(),
        2
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&db).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    daemon.stop().await;
}

#[tokio::test]
async fn external_key_errors_preserve_saved_fields_and_leave_other_operations_available() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let key = directory.path().join("external.key");
    let provider = Provider::start().await;
    let mut command = settings_command(&db, &provider);
    command
        .env("CREDENTIALS_DIRECTORY", directory.path())
        .arg("--vault-key-file")
        .arg("$CREDENTIALS_DIRECTORY/external.key");
    let original_key = super::VAULT_FIXTURE_KEY;
    std::fs::write(&key, original_key).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o400)).unwrap();
    }
    let database = rusqlite::Connection::open(&db).unwrap();
    database.pragma_update(None, "journal_mode", "WAL").unwrap();
    let daemon = Daemon::launch(command).await;
    let client = unauthenticated_client();
    let token = pair(&daemon, &client, "External Vault key").await;
    let api = VaultApi {
        daemon: &daemon,
        client: &client,
        token: &token,
    };
    let input = json!({
        "kind": "login", "name": "External key login", "allowedHosts": ["api.example.com"],
        "fields": [{"name": "username", "value": "public-user"}, {"name": "password", "value": SECRETS[1]}],
    });
    let saved = api.create(input.clone(), StatusCode::CREATED).await;
    let handle = saved["handle"].as_str().unwrap();
    daemon.stop().await;

    let wal = db.with_file_name("metheus.sqlite3-wal");
    assert!(wal.metadata().unwrap().len() > 32);
    let snapshot_path = directory.path().join("offline.sqlite3");
    let mut snapshot = rusqlite::Connection::open(&snapshot_path).unwrap();
    rusqlite::backup::Backup::new(&database, &mut snapshot)
        .unwrap()
        .run_to_completion(128, std::time::Duration::from_millis(1), None)
        .unwrap();
    drop(snapshot);
    for path in [&db, &wal, &snapshot_path] {
        super::assert_secret_free(&std::fs::read(path).unwrap());
    }
    drop(database);
    assert_eq!(std::fs::read(&key).unwrap(), original_key.as_slice());

    for (contents, code) in [
        (None, "vault_key_unavailable"),
        (Some(&b"short key"[..]), "vault_key_invalid"),
        (Some(&[0; 33][..]), "vault_key_invalid"),
        (Some(&[0; 32][..]), "vault_ciphertext_unreadable"),
    ] {
        if key.exists() {
            std::fs::remove_file(&key).unwrap();
        }
        if let Some(contents) = contents {
            std::fs::write(&key, contents).unwrap();
        }
        let mut command = settings_command(&db, &provider);
        command
            .env("CREDENTIALS_DIRECTORY", directory.path())
            .env("METHEUS_VAULT_KEY_FILE", &key);
        let daemon = Daemon::launch(command).await;
        let api = VaultApi {
            daemon: &daemon,
            client: &client,
            token: &token,
        };
        let before = api.call(Method::GET, handle, None, StatusCode::OK).await;
        assert_eq!(field(&before, "password")["hasValue"], true);
        assert_eq!(
            api.create(input.clone(), StatusCode::SERVICE_UNAVAILABLE)
                .await["code"],
            code
        );
        assert_eq!(
            api.call(
                Method::PATCH,
                handle,
                Some(json!({
                    "fields": [{"name": "password", "value": SECRETS[4]}],
                })),
                StatusCode::SERVICE_UNAVAILABLE
            )
            .await["code"],
            code,
        );
        assert_eq!(
            api.call(Method::GET, handle, None, StatusCode::OK).await,
            before
        );
        let public = api
            .call(
                Method::PATCH,
                handle,
                Some(json!({
                    "name": "Renamed external key login",
                    "fields": [
                        {"name": "username", "value": "new-public-user"},
                        {"name": "password", "label": "Renamed password"},
                    ],
                })),
                StatusCode::OK,
            )
            .await;
        assert_eq!(public["name"], "Renamed external key login");
        assert_eq!(field(&public, "username")["value"], "new-public-user");
        assert_eq!(field(&public, "password")["label"], "Renamed password");
        assert_eq!(field(&public, "password")["hasValue"], true);
        daemon.create(&super::http_client()).await;
        daemon.stop().await;
        assert_eq!(std::fs::read(&key).ok().as_deref(), contents);
    }
    std::fs::write(&key, original_key).unwrap();
    std::fs::write(
        db.with_file_name("config.toml"),
        "listen_port = 0\nvault_key_file = '$CREDENTIALS_DIRECTORY/external.key'\n",
    )
    .unwrap();
    let daemon = Daemon::launch(settings_command(&db, &provider)).await;
    let api = VaultApi {
        daemon: &daemon,
        client: &client,
        token: &token,
    };
    let restored = api
        .call(
            Method::PATCH,
            handle,
            Some(json!({
                "fields": [{"name": "password", "value": SECRETS[1]}],
            })),
            StatusCode::OK,
        )
        .await;
    assert_eq!(field(&restored, "password")["hasValue"], true);
    assert_eq!(field(&restored, "username")["value"], "new-public-user");
    daemon.stop().await;
}

#[tokio::test]
async fn unavailable_key_cannot_clear_or_delete_last_saved_secret() {
    assert_failed_removal_preserves_last_secret(None, Value::Null, "vault_key_unavailable").await;
}

#[tokio::test]
async fn wrong_key_cannot_clear_or_delete_last_saved_secret() {
    assert_failed_removal_preserves_last_secret(
        Some(&[0x94; 32]),
        json!(""),
        "vault_ciphertext_unreadable",
    )
    .await;
}

async fn assert_failed_removal_preserves_last_secret(
    replacement_key: Option<&[u8; 32]>,
    clear_value: Value,
    code: &str,
) {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let key = directory.path().join("metheus-vault-test.key");
    let provider = Provider::start().await;
    let daemon = Daemon::launch(settings_command(&db, &provider)).await;
    let client = unauthenticated_client();
    let token = pair(&daemon, &client, "Vault secret removal").await;
    let api = VaultApi {
        daemon: &daemon,
        client: &client,
        token: &token,
    };
    let saved = api
        .create(
            json!({
                "kind": "custom", "name": "Last populated credential",
                "fields": [{"name": "secret", "value": SECRETS[3]}],
            }),
            StatusCode::CREATED,
        )
        .await;
    let handle = saved["handle"].as_str().unwrap();
    daemon.stop().await;

    std::fs::remove_file(&key).unwrap();
    if let Some(bytes) = replacement_key {
        std::fs::write(&key, bytes).unwrap();
    }
    let daemon = Daemon::launch(settings_command(&db, &provider)).await;
    let api = VaultApi {
        daemon: &daemon,
        client: &client,
        token: &token,
    };
    let clear = json!({
        "revision": saved["revision"], "name": "Uncommitted name",
        "fields": [{"name": "secret", "value": clear_value}],
    });
    for (method, body) in [(Method::PATCH, Some(clear.clone())), (Method::DELETE, None)] {
        let error = api
            .call(method, handle, body, StatusCode::SERVICE_UNAVAILABLE)
            .await;
        assert_eq!(error["code"], code);
        assert_eq!(
            api.call(Method::GET, handle, None, StatusCode::OK).await,
            saved
        );
    }
    daemon.stop().await;

    std::fs::write(&key, super::VAULT_FIXTURE_KEY).unwrap();
    let daemon = Daemon::launch(settings_command(&db, &provider)).await;
    let api = VaultApi {
        daemon: &daemon,
        client: &client,
        token: &token,
    };
    let cleared = api
        .call(Method::PATCH, handle, Some(clear), StatusCode::OK)
        .await;
    assert_eq!(cleared["revision"], 2);
    assert_eq!(field(&cleared, "secret")["hasValue"], false);
    daemon.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn external_key_path_cannot_reach_into_daemon_home_through_links() {
    use std::os::unix::fs::symlink;

    let directory = tempfile::tempdir().unwrap();
    let home = directory.path().join(".metheus");
    let db = home.join("metheus.sqlite3");
    super::provision_settings(&db);
    let inside = home.join("vault.key");
    std::fs::write(&inside, super::VAULT_FIXTURE_KEY).unwrap();
    symlink(&inside, directory.path().join("external.key")).unwrap();
    symlink(&home, directory.path().join("external-directory")).unwrap();

    let provider = Provider::start().await;
    let client = super::http_client();
    for path in [
        "external.key",
        "external-directory/vault.key",
        "external-directory/missing.key",
    ] {
        std::fs::write(
            home.join("config.toml"),
            format!("listen_port = 0\nvault_key_file = '$CREDENTIALS_DIRECTORY/{path}'\n",),
        )
        .unwrap();
        let daemon = Daemon::launch(settings_command(&db, &provider)).await;
        let api = VaultApi {
            daemon: &daemon,
            client: &client,
            token: super::SETTINGS_TOKEN,
        };
        let error = api
            .create(
                json!({
                    "kind": "custom", "name": "Rejected key path",
                    "fields": [{"name": "token", "value": SECRETS[0]}],
                }),
                StatusCode::SERVICE_UNAVAILABLE,
            )
            .await;
        assert_eq!(error["code"], "vault_key_path_invalid", "{path}");
        daemon.stop().await;
    }
    assert_eq!(
        std::fs::read(inside).unwrap(),
        super::VAULT_FIXTURE_KEY.as_slice()
    );
    assert!(!home.join("missing.key").exists());
}

fn field<'a>(credential: &'a Value, name: &str) -> &'a Value {
    credential["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|field| field["name"] == name)
        .unwrap()
}

struct VaultApi<'a> {
    daemon: &'a Daemon,
    client: &'a Client,
    token: &'a str,
}

impl VaultApi<'_> {
    async fn create(&self, input: Value, status: StatusCode) -> Value {
        self.call(Method::POST, "", Some(input), status).await
    }

    async fn call(
        &self,
        method: Method,
        handle: &str,
        input: Option<Value>,
        status: StatusCode,
    ) -> Value {
        let mut url = format!("{}{PATH}", self.daemon.url);
        if !handle.is_empty() {
            url.push('/');
            url.push_str(handle);
        }
        let mut request = self.client.request(method, url).bearer_auth(self.token);
        if let Some(input) = input {
            request = request.json(&input);
        }
        let response = request.send().await.unwrap();
        if status == StatusCode::NO_CONTENT {
            assert_eq!(response.status(), status);
            assert!(response.bytes().await.unwrap().is_empty());
            Value::Null
        } else {
            settings_json(response, status).await
        }
    }
}
