//! Standalone Vault transfer in disposable hosted runner accounts.

use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use reqwest::{Method, StatusCode};
use serde_json::json;
use tokio::time::timeout;

use super::{Daemon, SECRETS, VaultApi, field, pair, unauthenticated_client};
use crate::{DEADLINE, assert_secret_free, provision_settings};

const NATIVE_CONFIG: &str = "listen_port = 0\nself_update = false\n";
const EXTERNAL_CONFIG: &str = "listen_port = 0\nself_update = false\n\
    vault_key_file = '$CREDENTIALS_DIRECTORY/vault.key'\n";

#[tokio::test]
#[ignore = "uses the native credential store of a disposable GitHub-hosted runner"]
async fn native_vault_survives_replacement_and_restores_from_export() {
    for (name, expected) in [
        ("GITHUB_ACTIONS", "true"),
        ("RUNNER_ENVIRONMENT", "github-hosted"),
        ("METHEUS_TEST_NATIVE_VAULT", "1"),
    ] {
        assert_eq!(
            std::env::var(name).as_deref(),
            Ok(expected),
            "requires a disposable hosted runner"
        );
    }

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let source = root.join("source");
    let source_home = source.join(".metheus");
    let restore = root.join("restore");
    let restore_home = restore.join(".metheus");
    let protected = root.join("protected");
    fs::create_dir_all(&source_home).unwrap();
    fs::create_dir(&protected).unwrap();
    fs::write(source_home.join("config.toml"), NATIVE_CONFIG).unwrap();
    provision_settings(&source_home.join("metheus.sqlite3"));

    #[cfg(target_os = "macos")]
    let keychain = prepare_keychain(root, &source, &protected).await;

    let binary = Path::new(env!("CARGO_BIN_EXE_metheus-agent-daemon"));
    let executable = root.join(binary.file_name().unwrap());
    fs::copy(binary, &executable).unwrap();
    let command = |profile: &Path| daemon_command(&executable, profile, &protected);
    let client = unauthenticated_client();
    let daemon = Daemon::launch(command(&source)).await;
    let token = pair(&daemon, &client, "Native Vault fixture").await;
    let input = json!({
        "kind": "api_token", "name": "Native Vault fixture", "allowedHosts": ["api.example.com"],
        "fields": [{"name": "token", "value": SECRETS[0]}]
    });
    let saved = VaultApi {
        daemon: &daemon,
        client: &client,
        token: &token,
    }
    .create(input, StatusCode::CREATED)
    .await;
    assert_eq!(field(&saved, "token")["hasValue"], true);
    let handle = saved["handle"].as_str().unwrap();
    daemon.stop().await;

    let update = |profile: &Path, secret, status| {
        let command = command(profile);
        let (client, token) = (&client, &token);
        async move {
            let daemon = Daemon::launch(command).await;
            let result = VaultApi {
                daemon: &daemon,
                client,
                token,
            }
            .call(
                Method::PATCH,
                handle,
                Some(json!({"fields": [{"name": "token", "value": secret}]})),
                status,
            )
            .await;
            daemon.stop().await;
            result
        }
    };

    // Reinstall the same debug artifact at the same path and restart under the runner account.
    let replacement = root.join("replacement");
    fs::copy(binary, &replacement).unwrap();
    fs::rename(replacement, &executable).unwrap();
    assert_eq!(
        update(&source, SECRETS[1], StatusCode::OK).await["revision"],
        2
    );

    #[cfg(target_os = "macos")]
    {
        security(&source, "lock-keychain", &[], Some(&keychain)).await;
        assert_eq!(
            update(&source, SECRETS[2], StatusCode::SERVICE_UNAVAILABLE).await["code"],
            "vault_key_unavailable"
        );
        security(
            &source,
            "unlock-keychain",
            &["-p", KEYCHAIN_PASSWORD],
            Some(&keychain),
        )
        .await;
    }

    let exported = protected.join("vault.key");
    let mut export = command(&source);
    export.arg("export-vault-key").arg(&exported);
    checked_command(export, "export the existing native key").await;
    assert_eq!(fs::metadata(&exported).unwrap().len(), 32);
    #[cfg(target_os = "macos")]
    assert_private_export(&exported);
    #[cfg(windows)]
    assert_private_export(&exported).await;

    // Transfer the stopped Daemon Home separately from the key. The existing pairing survives.
    fs::create_dir(&restore).unwrap();
    fs::rename(&source_home, &restore_home).unwrap();
    fs::write(restore_home.join("config.toml"), EXTERNAL_CONFIG).unwrap();
    let unmounted = protected.join("unmounted.key");
    fs::rename(&exported, &unmounted).unwrap();
    assert_eq!(
        update(&restore, SECRETS[2], StatusCode::SERVICE_UNAVAILABLE).await["code"],
        "vault_key_unavailable"
    );
    assert!(!exported.exists());
    fs::rename(unmounted, &exported).unwrap();

    #[cfg(target_os = "macos")]
    security(&source, "lock-keychain", &[], Some(&keychain)).await;

    // Secret writes must authenticate existing ciphertext before committing the update.
    let restored = update(&restore, SECRETS[2], StatusCode::OK).await;
    assert_eq!(restored["revision"], 3);
    assert_eq!(field(&restored, "token")["hasValue"], true);

    #[cfg(target_os = "macos")]
    security(&source, "delete-keychain", &[], Some(&keychain)).await;
}

fn daemon_command(executable: &Path, profile: &Path, protected: &Path) -> Command {
    let mut command = Command::new(executable);
    command
        .env("HOME", profile)
        .env("USERPROFILE", profile)
        .env("CREDENTIALS_DIRECTORY", protected)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

async fn checked_command(command: Command, action: &str) -> Output {
    let output = timeout(
        DEADLINE,
        tokio::process::Command::from(command)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .unwrap_or_else(|_| panic!("{action} timed out"))
    .unwrap_or_else(|error| panic!("{action}: {error}"));
    assert_secret_free(&output.stdout);
    assert_secret_free(&output.stderr);
    assert!(
        output.status.success(),
        "{action}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

#[cfg(target_os = "macos")]
const KEYCHAIN_PASSWORD: &str = "fixture-native-keychain-password";

#[cfg(target_os = "macos")]
async fn prepare_keychain(root: &Path, profile: &Path, protected: &Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    fs::set_permissions(protected, fs::Permissions::from_mode(0o700)).unwrap();
    // Security.framework can report success setting the user default even when it
    // cannot persist the preference because the temporary HOME lacks this directory.
    fs::create_dir_all(profile.join("Library/Preferences")).unwrap();
    let keychain = root.join("test.keychain-db");
    security(
        profile,
        "create-keychain",
        &["-p", KEYCHAIN_PASSWORD],
        Some(&keychain),
    )
    .await;
    security(
        profile,
        "default-keychain",
        &["-d", "user", "-s"],
        Some(&keychain),
    )
    .await;
    let selected = security(profile, "default-keychain", &["-d", "user"], None).await;
    let expected = format!("\"{}\"", keychain.canonicalize().unwrap().display());
    assert!(
        String::from_utf8_lossy(&selected.stdout).trim() == expected,
        "the user-domain default must be the temporary Keychain"
    );
    security(
        profile,
        "unlock-keychain",
        &["-p", KEYCHAIN_PASSWORD],
        Some(&keychain),
    )
    .await;
    keychain
}

#[cfg(target_os = "macos")]
async fn security(profile: &Path, action: &str, args: &[&str], keychain: Option<&Path>) -> Output {
    let mut command = Command::new("security");
    command
        .env("HOME", profile)
        .arg(action)
        .args(args)
        .args(keychain);
    checked_command(command, action).await
}

#[cfg(target_os = "macos")]
fn assert_private_export(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[cfg(windows)]
async fn assert_private_export(path: &Path) {
    let mut command = Command::new("pwsh");
    command.env("METHEUS_TEST_VAULT_EXPORT", path).args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        r"
        $ErrorActionPreference = 'Stop'
        $owner = [Security.Principal.WindowsIdentity]::GetCurrent().User
        $acl = Get-Acl -LiteralPath $env:METHEUS_TEST_VAULT_EXPORT
        $rules = @($acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]))
        if ($acl.GetOwner([Security.Principal.SecurityIdentifier]) -ne $owner -or
            -not $acl.AreAccessRulesProtected -or $rules.Count -eq 0 -or
            ($rules | Where-Object { $_.IdentityReference -ne $owner -or $_.IsInherited })) {
            throw 'Vault key export must have an owner-only ACL with inheritance disabled'
        }
    ",
    ]);
    checked_command(command, "verify the Windows export ACL").await;
}
