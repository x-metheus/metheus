# Agent Daemon

The standalone Agent Daemon hosts one Rig 0.47.1 root Agent per Bot Conversation. The Bot ID also identifies its single Conversation. The daemon uses one **Daemon Home** at `~/.metheus` and listens on IPv4 loopback.

## Headless startup

Extract the standalone archive, keep the `recall-model` directory beside the executable, and run `metheus-agent-daemon`. On Windows, run `metheus-agent-daemon.exe`. From a source checkout with Rust 1.97.1, run `cargo run --locked -p metheus-agent-daemon` from the repository root.

The Daemon Home is under the running account's home directory. On Linux and macOS it is `$HOME/.metheus`. On Windows it is `%USERPROFILE%\.metheus`. Use a local filesystem that supports file locking and durable SQLite writes.

| Path in the Daemon Home | Contents |
| --- | --- |
| `config.toml` | Optional startup settings. Omitted fields use defaults. |
| `metheus.sqlite3` | Bots, Conversations, Settings, device pairing, Scheduled Tasks, and the Credential Vault. Saved Vault secret fields are encrypted. Vault metadata, public fields, and Provider, MCP, and Web Search credentials are stored without application-level encryption. |
| `settings-token` | Persistent operator Bearer token used for HTTP authorization and to derive Scheduled Task webhook credentials. |
| `instance-id` | Stable UUID reported by `GET /health` and used by the desktop to detect a reset. |
| `daemon.lock` | OS lock held for the lifetime of the process. A second launch using the same home fails with `daemon_already_running`. |
| `workspace/` | Default Agent Workspace, shared by all Bots on the daemon. |
| `cache/` and `logs/` | Created on demand for rebuildable Recall downloads, verified Agent Daemon update archives, and optional file logs. |

Startup creates missing state under the lock and reuses valid existing files. Invalid identity or token files fail startup with `instance_id_invalid` or `settings_token_invalid`. On Unix, the daemon sets `0700` on the Daemon Home and managed subdirectories and `0600` on the database, its SQLite sidecars, the ID, and the token. On Windows it relies on the account's home directory permissions. Treat copies of the database and its sidecars as credentials. The earlier directory layout requires fresh setup, including Settings and device pairing. [Daemon Home specification](../../docs/specs/daemon-directory-layout.md)

Create or edit `config.toml` while the daemon is stopped. Changes apply on restart. These are the default values for basic startup.

```toml
listen_port = 8765
workspace = "workspace"
host_tools_enabled = false
self_update = true
http_request_enabled = true
```

The daemon prints `LISTENING http://127.0.0.1:<port>` when ready. Use `listen_port = 0` to get an available port for standalone tests. Desktop launch and attach require a fixed port. Use `--file-logs` to write `~/.metheus/logs/agent-daemon.log`. With an empty provider configuration, an authenticated desktop can create Bots and read Conversations. Sending a message requires an active provider.

### macOS Keychain

With `vault_key_file` omitted, the Managed Agent Daemon and the standalone daemon use the same item in the daemon account's default Keychain. The service is `com.metheus.agent-daemon` and the account is `credential-vault-key`. Keep the item for restarts, signed upgrades, and compatible rollbacks.

Keychain access runs without authorization prompts. If Vault use reports `vault_key_unavailable`, restore the daemon account's access to the original item. For headless use where Keychain is unavailable, set `vault_key_file` in `config.toml` to a protected [external key file](#external-credential-vault-key) and restart the Agent Daemon. For an existing Vault, use the original 32 bytes from a backup or [export the key](#export-the-macos-vault-key) when Keychain is accessible. For a new Vault that must run before login, provision the external key file before saving secrets.

#### Export the macOS Vault key

Stop the daemon and disable its launchers. While the daemon account's Keychain is accessible, run the same daemon executable that can already read the item. Use an absolute path for a new file in an existing protected directory outside Daemon Home and separate from the database backup.

```sh
/path/to/metheus-agent-daemon export-vault-key /path/to/protected-storage/vault.key
```

The command reads the existing item, writes the raw bytes to a new owner-only file, and exits. If `vault_key_file` is already configured, copy that source file separately. For a restore, provision the exported key as `vault_key_file` on the destination and verify an authorized Vault use before retiring the source. See [Offline backup and restore](#offline-backup-and-restore).

### Windows Credential Manager

With `vault_key_file` omitted, managed and standalone launches use the Generic Credential `com.metheus.agent-daemon.credential-vault-key` in the Windows daemon account's Credential Manager. Keep that credential and run under the same account across restarts, App updates, and manual standalone executable replacements. A launcher running unattended must use a Windows logon that can access the account's Credential Manager.

If Vault use reports `vault_key_unavailable`, restore the daemon account's access to the original credential and restart, or point `vault_key_file` to a private copy of the original 32 bytes. The daemon preserves encrypted values while access is unavailable.

#### Export and restore the Windows Vault key

1. Stop the source daemon and disable its launchers. As the source daemon account, run the following command in PowerShell. Choose a new absolute destination in an existing protected directory on a volume that supports Windows ACLs. Keep this directory outside Daemon Home and separate from the database backup. The daemon resolves directory junctions before checking that separation.

   ```powershell
   & 'C:\Program Files\Metheus\metheus-agent-daemon.exe' export-vault-key 'D:\PrivateRecovery\vault.key'
   Get-Acl -LiteralPath 'D:\PrivateRecovery\vault.key' | Format-List Owner, AreAccessRulesProtected, Access
   ```

   The file contains the original 32 bytes and has a protected ACL granting access only to the account that ran the export. If `vault_key_file` is already configured, transfer a protected copy of that file.

2. Transfer the file as binary data using encrypted, access-controlled storage. While the receiving daemon is stopped, provision the copy under the receiving daemon account in an existing protected directory outside its Daemon Home. Set that account as the file owner and apply a protected ACL that grants access only to that account. Use the file's **Properties → Security → Advanced** settings to inspect ownership, inheritance, and access after copying.
3. Set the receiving daemon's `config.toml` to the restored key path. The TOML literal string keeps the Windows path separators as written.

   ```toml
   vault_key_file = 'D:\PrivateRecovery\vault.key'
   ```

   Follow [Offline backup and restore](#offline-backup-and-restore) for the database and verify an authorized Vault use as the receiving account before retiring the source.

If an export reports `vault_export_cleanup_failed`, check the directory originally opened for the destination. Treat the exact `staging_file` named in the command output as key material. As the source daemon account, remove that file without opening it before retrying. If the directory moved, check its new location.

### Linux Credential Vault key

With `vault_key_file` unset, the daemon uses `$XDG_CONFIG_HOME/metheus/vault.key`. If `XDG_CONFIG_HOME` is empty, unset, or relative, it uses `~/.config/metheus/vault.key` under the daemon account. The first secret write creates a `0700` Metheus directory and a `0600` key file when absent. Restart under the same account and with the same `XDG_CONFIG_HOME` setting, including when launching with `nohup`. If you restore a key at the default path, make sure the daemon account owns both the directory and file and their modes are `0700` and `0600`.

Keep a protected copy of the key separately from Daemon Home backups. If a Vault already contains encrypted values and the key is missing, restore the original key before using those values.

If a write reports `vault_key_cleanup_failed`, find the exact `staging_file` in the Agent Daemon logs or output. As the daemon account, remove only that file from the default Vault key directory without opening it, then retry. If the directory moved, check its new location.

### External Credential Vault key

Set `vault_key_file` to the absolute path of an operator-provisioned file outside Daemon Home. The file must contain exactly 32 bytes. For an existing Vault, provision a protected copy of the original key. For a new Vault on Unix, generate the key directly into a protected file in a directory restricted to the daemon account.

```sh
(umask 077 && set -C && openssl rand 32 > /path/outside/daemon-home/vault.key)
```

```toml
vault_key_file = "/path/outside/daemon-home/vault.key"
```

A systemd service can use `vault_key_file = '$CREDENTIALS_DIRECTORY/vault.key'` with a credential named `vault.key` supplied by `LoadCredential=` or `LoadCredentialEncrypted=`. For Docker or Podman, set `vault_key_file` to the absolute path of the read-only secret mount. Supply the same 32 bytes across service restarts and container replacements. An explicit source takes precedence over the platform default, and the daemon opens it read-only. Keep all copies and aliases of the key outside Daemon Home. Keep a separately protected copy of the original bytes for recovery.

If Vault use reports `vault_key_unavailable`, restore the original key file at the configured path or mount and make sure the daemon account can read it. For `vault_key_invalid`, restore the original 32-byte file. Restart the Agent Daemon after restoring the source. If decryption fails, verify that the file contains the original key and that the database copy is intact. Vault metadata and unrelated daemon operations remain available with the current schema. If the original key is lost, follow [Clear stored secret values after key loss](#clear-stored-secret-values-after-key-loss) to refill the existing entries.

### Standalone updates

Use `metheus-agent-daemon --version` to print the executable's build version without opening a Daemon Home. A standalone release build checks the App release feed 15 seconds after startup and every six hours thereafter. It uses the host's proxy settings, verifies the signature of a newer release, and caches the archive and its signature in the Daemon Home. Paired desktops can read the running version and update status through `GET /update`.

A paired desktop can install a ready release by confirming its version. The Agent Daemon verifies the cached archive again, runs the candidate's `--version`, and keeps the previous executable and its bundled `recall-model` directory, when used, with `.old` suffixes. It then drains work for up to five seconds and restarts in place with the same process ID. A model stored in the Daemon Home cache or at an override path stays in place.

Set `self_update = false` in `config.toml` and restart the Agent Daemon to turn these checks off. Self-update is also unavailable on Windows and other platforms without a supported release archive, when the daemon account cannot write to the executable's directory, and in development builds without the release public key. Upgrade standalone installations in these cases from the [release archives](https://github.com/x-metheus/metheus/releases). A Managed Agent Daemon receives its updates with the App on its host.

#### Roll back a standalone update

1. Stop the Agent Daemon and disable automatic restarts. Confirm that the process has exited and its listener is down. Move the current executable to a spare path and rename the executable ending in `.old` back to its original name. If `recall-model.old` exists, move any current `recall-model` directory aside and rename `recall-model.old` to `recall-model`.
2. If the new build migrated the database, restore the pre-migration `metheus.sqlite3.v<schema>-*.bak` snapshot from `backups/` in the Daemon Home. Choose the snapshot for the previous build's schema from immediately before that migration. Keep the stopped instance's existing `metheus.sqlite3` and any `-wal`, `-shm`, and `-journal` files together at a protected recovery path. Restore the snapshot as `metheus.sqlite3` with access limited to the daemon account, following [Offline backup and restore](#offline-backup-and-restore). This discards writes made after the migration. Keep the other Daemon Home files in place to preserve the instance identity and configuration.
3. For a rollback to a build that reads encrypted Vault values, retain the original Vault key and verify the restored configuration can access it. Check the restored executable with `--version`, start the Agent Daemon, and check that `/health` reports the previous instance ID. Re-enable your launcher after confirming the restored instance works.

An older executable opening a database with a newer schema exits before listening with `database_schema_too_new`. Restore the matching snapshot before starting the older executable.

If the process stopped during the file swap, keep automatic restarts disabled while inspecting the install directory. The executable or model may be missing at its original path. Restore each `.old` file or directory that exists, moving any newly installed copy aside first. If you cannot identify a complete set of files from the previous release, reinstall that release's verified archive before restarting. Check whether the database was migrated and restore the snapshot if needed.

<a id="replace-a-stopped-instance"></a>

To start fresh, stop the daemon and disable any automatic launcher. Move `~/.metheus` to an unused, protected sibling path. Run `metheus-agent-daemon` to create a new Daemon Home, then pair desktop clients to its new identity.

## Offline backup and restore

Use a Daemon build that supports the flat Daemon Home at both ends. The destination daemon must recognize the snapshot as a Metheus database and support its schema version, either directly or through a forward migration. This procedure preserves the instance ID, Conversations, Settings, device pairing, and Scheduled Tasks as of the snapshot. The shell examples use a POSIX shell, the `sqlite3` CLI, and OpenSSL for optional token rotation. On Windows, use the same file layout and SQLite `.backup` operation with access restricted to the destination account and authorized backup operators.

### Snapshot the stopped instance

1. Record the source's `instanceId` from `GET /health` and a known Bot ID and message from `GET /bots/{id}` or the desktop Conversation. To verify scheduling, use a harmless one-time task with enough time to finish the restore. Let active Turns and Runs settle before stopping.
2. Turn off **Start the local daemon on launch** and quit the desktop. Disable any other automatic launcher or restart policy. Stop the daemon and confirm its process has exited and its listener is down. Keep configuration and Workspace writers stopped during the copy.
3. Set `source_home` to the absolute source Daemon Home and `source_workspace` to the resolved absolute Agent Workspace. Use `source_workspace="$source_home/workspace"` for the default, or use the external directory specified in `config.toml`. Set `backup_dir` to a new absolute path on encrypted, access-controlled backup storage, disjoint from the source paths.

```sh
(
  set -eu
  umask 077
  : "${source_home:?}" "${source_workspace:?}" "${backup_dir:?}"
  test -f "$source_home/metheus.sqlite3"
  source_workspace=$(cd "$source_workspace" && pwd -P)
  mkdir -m 700 "$backup_dir"
  cd "$backup_dir"
  if [ -f "$source_home/config.toml" ]; then
    cp "$source_home/config.toml" config.toml
  fi
  sqlite3 -batch -bail -init /dev/null "$source_home/metheus.sqlite3" \
    '.backup metheus.sqlite3'
  test "$(sqlite3 -batch -bail -init /dev/null metheus.sqlite3 'PRAGMA quick_check;')" = ok
  cp "$source_home/instance-id" instance-id
  cp "$source_home/settings-token" settings-token
  chmod 600 metheus.sqlite3 instance-id settings-token
  cp -RPp "$source_workspace" workspace
)
```

SQLite's `.backup` incorporates committed data still in the WAL. Leave SQLite recovery files beside the source database until the snapshot completes. `VACUUM INTO` can also produce a standalone SQLite snapshot. For a raw copy, keep the daemon stopped and copy `metheus.sqlite3` together with any matching `metheus.sqlite3-wal`, `metheus.sqlite3-shm`, and `metheus.sqlite3-journal` files that are present. Keep those files together and restrict access to all of them. If a copy or check fails, retry into a new backup directory.

The Workspace copy preserves symlinks. Back up any data they reference outside the Workspace if you depend on it. Keep `instance-id` with the snapshot to preserve daemon identity. Preserve `settings-token` to keep the operator credential and webhook tokens valid. You can omit it from a recovery copy to have startup generate a replacement. Reinstall package assets with the daemon. The lock file, cache, logs, and temporary files are outside the recovery set.

To restore saved Vault secret values, retain a separate protected file containing the original 32 key bytes. For a file source, copy the exact file to separately controlled storage. For a native credential store, run `metheus-agent-daemon export-vault-key <destination>` on the stopped source as the daemon account, with a new absolute destination outside Daemon Home and the snapshot directory. Keep access to the key and snapshot separate. The snapshot still contains other sensitive data, including provider credentials and the operator token.

### Stage the restore

Stop the destination daemon and disable its launchers. As the destination account, set `restore_home="$HOME/.metheus"` on Unix or use the destination account's corresponding Daemon Home on Windows. If that path already exists, move it to a protected sibling path while stopped. If restoring onto the source host under the same account, this also moves the old source out of its launch path. Keep automatic launch disabled throughout staging.

```sh
(
  set -eu
  umask 077
  : "${backup_dir:?}" "${restore_home:?}"
  test -f "$backup_dir/metheus.sqlite3"
  test -f "$backup_dir/instance-id"
  mkdir -m 700 "$restore_home"
  for name in config.toml metheus.sqlite3 metheus.sqlite3-wal metheus.sqlite3-shm \
    metheus.sqlite3-journal instance-id settings-token; do
    if [ -f "$backup_dir/$name" ]; then
      cp "$backup_dir/$name" "$restore_home/$name"
      chmod 600 "$restore_home/$name"
    fi
  done
  cp -RPp "$backup_dir/workspace" "$restore_home/workspace"
)
```

If the source used an external Workspace, set `workspace = "workspace"` in the restored `config.toml` to use the restored copy under the Daemon Home. To keep it external, copy the Workspace to a directory disjoint from the destination Daemon Home and configure its absolute path. Review the listener port, host-tool setting, and file ownership. Supply any provider endpoint overrides or environment-only credentials on the destination separately.

While the destination is stopped, provision the separately retained Vault key file at a protected absolute path outside the destination Daemon Home. Give the destination daemon account read access. Set `vault_key_file` in the restored `config.toml` to that path, replacing any source-host path or service mount reference. This procedure works with a key from any source platform. If the key is temporarily unavailable, the restored daemon can still serve Conversations and Vault metadata. Encrypted fields remain present and Vault use reports an actionable key or decryption error. Supply the original key and restart to resume use.

#### Rotate the operator token

The operator token consists of 32 random bytes encoded as 43 unpadded base64url characters. To rotate it, stop the daemon, set `restore_home` to the target Daemon Home, and run the following.

```sh
(
  set -eu
  umask 077
  : "${restore_home:?}"
  token_tmp=$(mktemp "$restore_home/.settings-token.XXXXXX")
  trap 'rm -f "$token_tmp"' EXIT
  encoded=$(openssl rand -base64 32)
  token=$(printf '%s' "${encoded%=}" | tr '/+' '_-')
  test "${#token}" -eq 43
  printf '%s' "$token" > "$token_tmp"
  mv -f "$token_tmp" "$restore_home/settings-token"
)
```

### Activate the restored deployment

For a cutover, keep the source stopped from snapshot through activation. If you resumed it after the snapshot, account for later writes and stop it and disable its launchers again before activating the restore. Keep automatic startup disabled on any host retaining a copy of the old deployment. Moving a retired source Daemon Home to a protected sibling path keeps a later manual start from using that copy.

On the destination, run `metheus-agent-daemon` directly as the destination account. Startup recreates the lock file. Confirm `GET /health` reports the recorded `instanceId`. Open the known Conversation and check its Conversation Snapshot. Check `GET /settings` using `settings-token` from the destination Daemon Home after startup. Send a new Conversation message to verify that the saved Provider Configuration works. Before retiring the source, verify that an authorized Bot call to a bound host can use an existing Vault Credential from the restored snapshot without re-entering its value.

If startup generated a new operator token or you rotated it before startup, update operator clients and replace affected Scheduled Task webhook credentials. Paired devices use their own credentials.

For a scheduled verification, start the restored daemon before the test task's deadline and check that its result appears exactly once in the restored Conversation. Check that the completed one-time plan is absent from `GET /bots/{id}/scheduled-tasks` and the old deployment stays down. The daemon skips occurrences missed while offline. The local lock protects one Daemon Home. Keeping the old deployment offline prevents duplicate work across separate copies.

### Clear disposable data

With the restored daemon stopped, remove its cache and optional file logs if you no longer need them. After startup, check the same instance ID and Conversation, including the Scheduled Task result.

```sh
(
  set -eu
  : "${restore_home:?}"
  cd "$restore_home"
  test -f instance-id
  rm -rf ./cache ./logs
)
```

The Linux and macOS Conversation suite exercises a stopped database copy including its WAL with disposable Daemon Homes and loopback providers. Run this check from the repository root.

```sh
cargo test --locked -p metheus-agent-daemon --test conversation \
  scheduled_tasks::backup_restore::offline_backup_restores_only_one_active_deployment \
  -- --ignored --exact
```

## Desktop connection

Desktop release packages include the daemon executable and verified Recall model. For source builds, place the executable beside the desktop binary, add it to the desktop process's `PATH`, or set `METHEUS_AGENT_DAEMON_BIN` to its absolute path. Desktop-managed and standalone launches use the same Daemon Home for the account.

Choose **Start or check local daemon** to start the daemon when needed. Then choose **Pair local daemon** to connect to the verified listener, including a daemon already started from the terminal. The desktop checks `GET /health` on the configured loopback address for the `metheus-agent-daemon` service and an `instanceId` matching `~/.metheus/instance-id` before requesting a pairing code with the local operator token. A previously paired local daemon can start when Metheus opens. Use **Start the local daemon on launch** to control this preference. A launched daemon can keep working after the desktop closes.

To pair manually, enter the operator's pairing code and the local daemon's `http://127.0.0.1` or `http://localhost` address with the configured port. The desktop verifies the listener before submitting the code. For a remote daemon, enter its HTTPS address and pairing code in the Desktop App. The native App creates a separate credential for approving attachments and stores it in the OS keyring. The daemon stores only its verifier.

Credential attachments for `desktop_shell` require a paired Desktop App using a certificate-validated HTTPS URL. The daemon has a loopback HTTP listener, so set up the trusted HTTPS reverse proxy on the daemon host before pairing the Desktop App to the HTTPS URL.

- Generate a dedicated 32-byte random token, represented as 64 hexadecimal digits (for example, `openssl rand -hex 32`). Set `METHEUS_DESKTOP_HTTPS_INGRESS_TOKEN` in the daemon's service environment and share the value privately with the proxy. Restart the daemon after changing it.
- On the HTTPS virtual host, replace every incoming `X-Metheus-Desktop-Https-Ingress` header with the proxy token before forwarding `GET /api/desktop-tools` and `POST /api/desktop-tools/{session}/{call}/authorize` to the loopback listener. Preserve the paired device's `Authorization` header and `X-Metheus-Native-Credential` on those two routes. Strip the ingress and native credential headers from every other forwarded request. An HTTP virtual host may redirect to HTTPS without forwarding requests to the daemon. Keep the backend listener private and trust the local accounts that can access it.
- Exclude authorization headers, ingress tokens, native credentials, and secret payloads from logs, tracing, and caches. Bypass response caching and disable SSE buffering for these routes. The App validates the HTTPS certificate and the daemon checks the native credential and proxy token at registration and again after **Allow once**, before releasing the payload to the same session and call.

Ordinary desktop tools still work with existing pairings, including verified loopback HTTP. To enable attachments on an existing HTTPS pairing, pair again in the updated Desktop App using a fresh code. If you reuse a device name, revoke the superseded pairing and request a fresh call for the newly paired device. Product-managed desktop file tools deny access to the private credential directory. The Desktop App waits for its other shell calls to finish before creating an attachment file and waits for cleanup before starting another shell. Commands run with the Desktop App user's OS privileges. Separate processes running as that user, including surviving shell descendants, are outside this protection.

On the daemon host, set `base` to the loopback URL printed at startup. Mint a code using the operator token in the Daemon Home. The POSIX example uses `curl` and `jq`.

```sh
: "${base:?Set the Daemon loopback URL}"
token_file="$HOME/.metheus/settings-token"
printf 'Authorization: Bearer %s\n' "$(cat "$token_file")" |
  curl -fsS "$base/api/pairing/codes" -H @- -H 'Content-Type: application/json' \
    -d '{"name":"Work desktop"}' | jq -r .code
```

Pairing codes expire after ten minutes and can be used once. The desktop keeps its device credential in the OS keychain. The operator bearer can list devices at `GET /api/devices/paired` and revoke a device with `POST /api/devices/paired/{id}/revoke`. Revocation closes that device's live streams and denies subsequent requests while accepted work keeps running. A paired device can read and write Settings and use the daemon's Bot and Conversation routes.

## Settings API

All Settings routes require an operator or paired-device `Authorization: Bearer <token>` header. The daemon checks authorization before reading a Settings request body or contacting a provider.

Send `PUT /settings` as JSON with `provider` (`openai` or `anthropic`), `model`, and optional `apiKey`. Supply `apiKey` on first setup and to rotate that provider's credential. Omit it to reuse that provider's stored key. Model IDs must be nonempty and free of surrounding whitespace and control characters. API keys must be nonempty printable ASCII without whitespace. Unknown fields and explicit `null` keys are rejected. The provider validates account credentials and model availability on the next Turn. A syntactically valid key can save successfully and later fail upstream, yielding a sanitized `turn_failed` event.

Settings writes that switch the active provider or model while any Bot is working return `409 provider_switch_confirmation_required` and leave Settings unchanged. This also applies to custom provider saves and activations that change the active selection. Prompt the user and repeat the write with `?confirmSwitch=true` if they confirm. Admitted work keeps its connection, and new executions use the committed selection.

Both methods return the same status shape. `active` is `null` until configured. Its `source` is `saved` or `environment`. When a custom configuration is current, `active.provider` is `custom`, `active.model` is its selected model, and `active.source` is `saved`. `storedCredentials` reports whether credentials are saved for the built-in providers.

```json
{
  "active": {"provider": "openai", "model": "gpt-4.1-mini", "source": "saved"},
  "storedCredentials": {"openai": true, "anthropic": false},
  "writable": true
}
```

A successful `PUT` commits the selection and any key replacement together. Invalid input or a failed write preserves the prior configuration. Writes and message admission share a lock. An HTTP message starting a Turn uses the model and key captured at admission. Input delivered into a running Turn uses that Turn's connection. A Subagent inherits its parent's connection when spawned, and a report can wake the root using its existing connection. The latest committed write determines the active selection.

| Provider | Default request URL | Operator base URL override |
| --- | --- | --- |
| `openai` | `https://api.openai.com/v1/chat/completions` | `OPENAI_BASE_URL`, including the gateway's `/v1` or equivalent API prefix |
| `anthropic` | `https://api.anthropic.com/v1/messages` | `ANTHROPIC_BASE_URL`, the API root before `/v1/messages` |

Set overrides in the daemon environment before startup. Use a trusted endpoint that implements the selected protocol and use HTTPS for network deployments. Rig supplies Anthropic output limits for known models. The daemon supplies a 1,024-token limit for Messages aliases without a Rig default.

For headless deployments, `OPENAI_API_KEY` and `METHEUS_AGENT_MODEL` optionally bootstrap OpenAI Chat Completions. The default bootstrap model is `gpt-4.1-mini`. A saved selection takes precedence. The environment key stays in the host bootstrap and does not count as a stored Settings credential.

### Custom Responses providers

Set `baseUrl` to an HTTP(S) API root such as `https://example.com/v1` that the daemon can reach. The service must implement `GET /models` and streamed `POST /responses` there. Configure `authentication` as `apiKey` to send a Bearer token or `none` to omit the authorization header. The daemon does not follow provider redirects.

| Request | Body or response |
| --- | --- |
| `GET /settings/providers` | Returns `{configurations, currentId}`. `currentId` is `null` when a built-in or no model is active. |
| `POST /settings/providers/models` | Accepts `baseUrl`, `authentication`, optional `apiKey`, and optional `id` to reuse a saved key. Returns `{models}` with the discovered Model IDs. |
| `POST /settings/providers` | Creates a configuration from `name`, `baseUrl`, `authentication`, `model`, and optional `apiKey`. Returns the collection status. |
| `PUT /settings/providers/{id}` | Edits the configuration using the same fields plus the `revision` from the loaded configuration. Returns the collection status. |
| `POST /settings/providers/{id}/activate` | Sets the configuration as current and returns the collection status. |

Each configuration in the collection has `id`, `name`, `baseUrl`, `authentication`, `model`, `hasApiKey`, and `revision`. `GET /settings` includes `active.name` when a custom configuration is current. An edit or discovery may omit `apiKey` to reuse the key for the same configuration and Base URL. A new Base URL requires a replacement key or `none` authentication. With `none`, omit `apiKey`.

Each save verifies the selected Model ID with a fresh model list from the proposed connection. An edit returns `409 provider_configuration_changed` if its revision is stale or another write changes the configuration during discovery. Reload the configuration before retrying. Model discovery uses a 10 second timeout and returns `502 provider_model_list_too_large` if a successful upstream response body exceeds 8 MiB. Upstream authentication failures return `502 provider_authentication_failed`. Failed saves preserve the previous configuration and selection.

The first save activates its configuration when no model is current. Other creates leave the selection as it was. Activation and edits to the current configuration apply to new Turns. An admitted Turn retains its connection. `PUT /settings` selects a built-in model and clears `currentId`. The daemon restores its configurations and current selection from SQLite on restart.

### Credential Vault

Open **Settings → Credential Vault** on a paired desktop to add, edit, rotate, or delete credentials shared by the Bots on that Agent Daemon. The daemon uses the selected template to classify fields. Login usernames and an API Token's header name and client ID are visible to Bots. Unknown and Custom Key-Value fields are secret. Names, descriptions, bound hosts, and visible values may go to the model provider and appear in Message History.

API Token and Login credentials require at least one host binding. Use an exact host such as `api.example.com` or a wildcard for one immediate subdomain such as `*.internal.example`. Wildcards use HTTPS on the default port. Exact bindings can include a port. An explicit `http://` binding is for a loopback or private destination. Custom Key-Value credentials may be saved without hosts. Per-use approval and query substitution are both off by default.

Paired clients and operators can list and create credentials with `GET` and `POST /settings/credential-vault`. Use `GET`, `PATCH`, or `DELETE /settings/credential-vault/{handle}` for an individual credential. Creates take `kind` (`api_token`, `login`, or `custom`), `name`, `allowedHosts`, and `fields` with `name`, an optional `label`, and `value`. Responses contain the opaque handle, revision, metadata, values for public fields, and `hasValue` for secret fields. To rotate one field, send only that field with its new value. Send `null` as a field value to clear it. Pass the current `revision` with a patch to reject stale edits. [Credential Vault specification](../../docs/specs/credential-vault.md)

#### Clear stored secret values after key loss

Use `POST /api/credential-vault/clear-secret-values` only after confirming loss of the original key and its backups. The endpoint requires the daemon operator's `settings-token` as a Bearer credential and the JSON body `{"confirm":"key_lost"}`. It returns an empty `204 No Content` on success. The operation permanently clears all saved Vault secret values in the active database and preserves entries, field labels, public values, host bindings, approval settings, and unrelated data. It advances the revisions of affected entries and expires pending approvals that reference their prior revisions. Existing backups still require the original key to recover their stored values.

Run this from the daemon host. Set `base` to the loopback URL printed at startup and `token_file` to the absolute path of that Daemon Home's `settings-token`.

```sh
: "${base:?Set the Daemon loopback URL}" "${token_file:?Set the operator token file path}"
printf 'Authorization: Bearer %s\n' "$(cat "$token_file")" |
  curl -fsS "$base/api/credential-vault/clear-secret-values" -H @- \
    -H 'Content-Type: application/json' --data '{"confirm":"key_lost"}'
```

After clearing, a writable default source can create a key on the next secret write if its key is missing. With an explicit file, provision a new external key and restart the daemon if the original file is lost. If the selected source is inaccessible, restore its access or configure a valid external key file and restart. The clear operation leaves any surviving key in place.

On a paired desktop, reopen **Settings → Credential Vault** to load the current revisions. Edit the existing entries to supply replacement values and request fresh approval for any new use that requires it.

### Bound HTTP tools

Bots can call `vault_list` with an optional substring `filter` on the name or description. The response is limited to 50 credentials and 24 KiB. It exposes handles, approved metadata, field descriptors, and public template values. New entries must fit in the response on their own. The list skips oversized entries saved by older versions and signals truncation. Settings still allows changes that do not increase their size, including rotating secret values and requiring approval.

`http_request` supports `GET`, `HEAD`, `POST`, `PUT`, `PATCH`, and `DELETE`. Pass the bound `url`, the `method`, and exactly the `credentials` handles used in `{{secret:<handle>.<field>}}` placeholders. Placeholders work in `headers` values, the text `body`, and `query` values when the credential allows query use. The daemon pins checked addresses, bypasses environment proxies, and follows at most five redirects within the same origin. It returns bounded, untrusted content and scrubs known echoes of injected secrets. An upstream can transform a secret in ways that bypass this scrubbing.

Set `http_request_enabled = false` in `config.toml` and restart to disable `http_request`. The default is `true`, independent of `host_tools_enabled`. `vault_list` remains available. Read-only Runs can use `vault_list`, `GET`, and `HEAD`. Interactive calls that reference a Vault Credential requiring approval pause for manual approval and recheck all saved revisions and one-time scopes before dispatch. If an unattended Run cannot use a saved credential, its terminal failure appears in **Scheduled Tasks** with a shortcut to the Credential Vault. After updating the credential, an eligible future Run uses the current settings.

### Conversation Credential Requests

An interactive Bot can call `request_credential` to pause while a paired user supplies a one-time credential, saves a new entry, selects a compatible saved entry, or declines. The card shows the actual host bindings and lets the user change the proposed persistence before Submit. New saved API Tokens and Logins require a host binding. One-time credentials with no host binding cannot be used over HTTP. Both modes return the opaque handle, resolved persistence, actual hosts, and approved visible fields to the Bot.

One-time credentials stay in daemon memory for the originating Turn or Run and expire ten minutes after submission or when the work ends, whichever comes first. `task` with `inline: true` shares that scope with the Subagent's initial Turn. Default background tasks and confirmed tool retries cannot reuse the scope. An expired HTTP handle returns `ephemeral_credential_unavailable` and directs the Bot to make a fresh Credential Request.

A decline suppresses further prompts in the same Turn. Stopping the owning work or restarting the daemon expires the request. Ask the Bot in Chat for a fresh Credential Request if it is still needed. The Bot continues the new Turn after you submit a saved or one-time credential.

The paired capture endpoint `POST /bots/{bot}/credential-requests/{id}` accepts `decision: "save"` with `persistence: "vault"` or `"ephemeral"`, `name`, `allowedHosts`, and an object of `fields` by name. `decision: "select"` takes the reviewed `handle` and `revision`. `decision: "decline"` takes no other fields. Success returns an empty `202 Accepted`. `POST /credential-requests/host-bindings` accepts an array of binding strings and returns their canonical forms for the card preview.

Paired clients can catch up with `GET /bots/{bot}/credential-requests?status=pending`. The response is an array of active request metadata. The global Conversation Sync stream sends live `credential_request_required` Device Notifications with `bot` and `requestId`, plus `credential_request` status changes. In the desktop Bot sidebar, the alert icon takes you to the pending card. A fulfilled card shows the saved credential name or **Used once**, based on the actual resolution. Request snapshots, status changes, and notifications exclude submitted field values.

#### Credential Request integration

The per-Bot `credential_request` event carries metadata and `pending`, `fulfilled`, `declined`, or `stale` status. For cross-device catch-up, read `pending_credential_requests` alongside the live waiter check in the request store. Merge snapshots and SSE by request ID through `upsertCredentialRequest` in the per-Bot `ConversationFeed`. A terminal event takes precedence over pending snapshots. [Daemon lifecycle](src/store/credential_requests.rs) · [Desktop cache](../metheus/src/lib/credentialRequests.ts) · [Native card](../metheus/src/components/CredentialRequestCard.tsx)

`resolve_credential_request` commits saved creation and its terminal event in one SQLite transaction. One-time capture uses the same waiter and terminal event with a work-scoped memory handle. Pending and terminal events carry request metadata only. [Resolution types](src/credential_requests.rs) · [Vault capture](src/store/vault/capture.rs)

Execution adapters obtain the live capability from the original tool call with `CredentialScopes::for_call` and use `resolve_credentials` with the exact handle and field references. Resolve again after any approval wait. The resolver supplies a display name and selected fields for each handle. Only saved handles carry a revision for the Vault's separate revision and usage checks. [Work scope](src/agent/credential_scopes.rs) · [Shared resolver](src/ephemeral_credentials.rs)

## Live smoke for both protocols

Start the daemon as above with the official endpoints or authorized gateway overrides. In a second terminal on the daemon host, set `base` as described under [Desktop connection](#desktop-connection). Use `curl`, `jq`, and Python 3. The helper prompts for provider keys without echo and sends them directly to loopback. The model names below can be replaced with IDs enabled for your account.

```sh
: "${base:?Set the Daemon loopback URL}"
token_file="$HOME/.metheus/settings-token"

select_provider() {
  python3 - "$base" "$token_file" "$1" "$2" "${3:-}" <<'PY'
import getpass
import json
import sys
import urllib.request
from pathlib import Path

base, token_file, provider, model, rotate = sys.argv[1:]
settings = {"provider": provider, "model": model}
if rotate == "replace":
    settings["apiKey"] = getpass.getpass(f"{provider} API key: ")
request = urllib.request.Request(
    f"{base}/settings", data=json.dumps(settings).encode(), method="PUT",
    headers={"Authorization": "Bearer " + Path(token_file).read_text().rstrip("\r\n"),
             "Content-Type": "application/json"},
)
with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(request, timeout=15) as response:
    print(json.dumps(json.load(response), indent=2))
PY
}

operator_header() { printf 'Authorization: Bearer %s\n' "$(cat "$token_file")"; }

select_provider openai gpt-4.1-mini replace
bot=$(operator_header | curl -fsS "$base/bots" -H @- -H 'Content-Type: application/json' \
  -d '{"name":"Smoke Bot"}' | jq -er .id)
operator_header | curl -fsSN "$base/bots/$bot/messages" -H @- -H 'Content-Type: application/json' \
  -d '{"text":"Remember the word amber. Reply with a short acknowledgment."}'

select_provider anthropic claude-haiku-4-5 replace
operator_header | curl -fsSN "$base/bots/$bot/messages" -H @- -H 'Content-Type: application/json' \
  -d '{"text":"What word did I ask you to remember? Reply with just that word."}'
snapshot=$(operator_header | curl -fsS "$base/bots/$bot" -H @-)
printf '%s\n' "$snapshot" | jq '{bot, items, hasEarlier, unsettled, work, provisional, cursor}'
cursor=$(printf '%s\n' "$snapshot" | jq -er .cursor)
```

Expect `fragment` events with `{turnId, text}` and no SSE `id`, followed by `committed` with the same `turnId` for each reply. The follow-up should answer `amber`. The Conversation Snapshot should show both exchanges in position order and an empty `provisional` array. Restart the daemon with the same Daemon Home, repeat the snapshot request, and check that the items retain their positions. Use the new snapshot's cursor to open the Bot stream in a separate terminal.

```sh
operator_header | curl -fsSN "$base/bots/$bot/events" -H @- -H "Last-Event-ID: $cursor"
```

The stream should wait for new events. Send a follow-up that asks for a longer reply. Watch for `item` frames for the user message and its work transitions, and for unnumbered `fragment` frames as the reply streams. Fetch another snapshot while the reply is streaming. Its `provisional` array should contain the partial reply and the same `turnId`. After `committed`, the snapshot should contain the complete reply and an empty `provisional` array. A message keeps the same `position` as its work changes. Stop the stream with Ctrl+C and reconnect using the cursor from before the follow-up. The durable frames replay without fragments. Change the Bot's name and check for a `bot` frame with the updated profile. Run `select_provider openai gpt-4.1-mini` to switch back using the stored OpenAI key, or add `replace` to rotate it before the next Turn.

## HTTP behavior

| Request | Response |
| --- | --- |
| `GET /bots` | `200` with the daemon's Bot profiles in stable name order |
| `POST /bots` with `{"name":"Lumen"}` | `201` with the new Bot profile and `duties: null` |
| `GET /bots/{id}` | `200` with a Conversation Snapshot |
| `GET /bots/{id}/timeline?before=<position>&limit=<n>` | `200` with older Conversation Timeline items and `hasEarlier`, `404 bot_not_found` for an unknown Bot |
| `PATCH /bots/{id}` with `{"name":"Prism"}` | `200` with the renamed Bot profile |
| `DELETE /bots/{id}` | `204` after deletion, `404 bot_not_found` for an unknown Bot |
| `POST /bots/{id}/messages` with `{"text":"Hello"}` | `200` with a `text/event-stream` reply |
| `GET /bots/{id}/events` | `200` with ordered durable Conversation events and live reply fragments |
| `GET /conversations/events` | `200` with `caught_up`, followed by live Device Notifications and Credential Request status for paired clients |
| `POST /bots/{id}/work/{messageId}/retry` | `202` queues eligible interrupted or retryable work, `409` for other work states |
| `GET /bots/{id}/scheduled-tasks` | `200` with `{ plans, failures }` |
| `DELETE /bots/{id}/scheduled-tasks/failures/{runId}` | `204` after dismissing the retained Run failure |
| `GET /bots/{id}/attachments/{attachmentId}` | `200` with the stored bytes and media type |
| `GET /recall/status` | `200` with independent Recall model availability |

A Bot profile has `id`, `name`, `duties`, and `allowAutonomousTaskCreation`. Creating a Bot requires a nonempty name. Rename updates the name on the existing profile. The same ID opens the original Conversation before and after a restart.

`GET /health` advertises `protocolVersion: 9`. Paired clients send their own version in `X-Metheus-Protocol-Version`. This Agent Daemon accepts clients at protocol 9 or newer. The current Desktop App accepts daemons at protocol 9 or newer. Startup migrates older databases to remove legacy tool rows and their replay events while preserving Conversation items and unresolved effect guards. The desktop uses a new protocol-versioned history cache namespace.

Deleting a Bot stops its Rig work and closes its Conversation and reply streams. The daemon removes its Conversation Timeline, Message History, events, work records, Observational Memory, Recall entries, and attachments with no remaining Conversation references. Shared UserMemory values and forgetting state survive. UserMemory inspection returns `source: null` if the original message was deleted.

Set duties by sending an explicit standing instruction such as “Your ongoing job is to classify new color samples by their shade.” Send a later message to revise those duties. Use a model that supports tool calls. The Agent uses the latest user-authored message text as evidence. The daemon saves the proposed duties and the completed reply in the same transaction, then supplies the saved duties to the model on later Turns.

A successful message POST commits the user message before starting the model call. An unnumbered `fragment` frame carries `{turnId, segment, text}`. A `committed` frame carries a reply after the SQLite commit and can publish an interim reply while the Turn continues. An unnumbered `fragment_discarded` frame removes the named provisional segment. A failed Turn sends a coded `error`, with `messageId` when the notice can target the original input for Retry. A Turn that ends quietly can send a `settled` frame. The committed user message remains in the Conversation.

Include an optional UUID `requestId` in `POST /bots/{id}/messages` to retry a submission safely. The daemon saves the ID with the user message and its work record in one transaction and enforces uniqueness per Bot. Repeating the ID for that Bot returns `200` with one `message` SSE frame containing the original committed user message, then closes the stream. The retry creates no additional message or work.

A Bot accepts new messages while a Turn is running. Rig delivers them through the Inbox at the next model call. A POST stream starts receiving fragments when its input is delivered and stays open through interim replies until the Turn ends. When Rig delivers multiple inputs to the same Turn, their POST streams receive the same committed reply ID. A disconnect leaves the Turn running.

Open a Conversation with `GET /bots/{id}`. The snapshot includes `bot`, the newest 30 `items` in ascending position order, `hasEarlier`, `unsettled` items outside the page, non-terminal `work`, live `provisional` segments, `activityStatus`, `nativeDesktopConsentPending`, and an SSE `cursor`. Each item has a decimal-string `position`, a `settled` flag, and one of three `kind` values. A `message` item includes message text and any applicable work state or card outcomes. The other kinds are `approval` and `credential_request`. The timeline preserves authorization decisions and Credential Request metadata and outcomes across a restart.

To load older history, pass the oldest loaded item's `position` as `before` to `GET /bots/{id}/timeline`. The response contains `items` in the same shape as the snapshot, in ascending position order and strictly before that position. Send a positive integer `limit`. The daemon caps each response at 30 items. Keep using the oldest returned position until `hasEarlier` is false.

Follow `/bots/{id}/events` with the snapshot's `cursor` as `Last-Event-ID`. The stream supplies an unnumbered `fragment_snapshot` with `{turnId, segment, text}` for each live segment. Replace that segment with the snapshot text, then append subsequent `fragment` frames for the same `(turnId, segment)`. The unnumbered `activity_status` frame updates the live status below provisional replies. If the stream falls behind and loses fragments, the daemon closes it. Fetch a fresh Conversation Snapshot and reconnect with its cursor.

Each `item` frame carries the full Timeline item in the same shape as the snapshot and older pages. All user messages, including Card Responses and messages sent by another device, arrive on this stream. A work transition, Bot Question outcome, approval decision, or Credential Request resolution updates the item at its original `position`. Use the SSE ID as the stream cursor and `position` to order the Timeline.

A `bot` frame carries the full profile when it is edited or the Bot saves new duties. The desktop applies item and profile updates as they arrive. On reconnect it loads a fresh snapshot and follows from its cursor. Older unsettled items appear in the pending area. The stream also carries detached replies after the POST streams close. `committed` reply events share IDs across the POST and Bot streams. The daemon holds provisional text in memory and delivers fragments only to live subscribers. Fragments between a snapshot read and stream subscription can be missed. The committed reply supplies the complete text. The desktop drops any fragments that arrive after their Turn has settled.

A paired desktop starts Conversation Sync with `GET /conversations/events` on launch and reconnect. The stream starts with an unnumbered `caught_up` frame whose data is `null`. Subsequent frames carry live Device Notifications and Credential Request status. Device Notifications generated while a client was offline stay silent on reconnect. The desktop uses `caught_up` to fetch pending Credential Requests. Each Device Notification includes a `destination` of `conversation` or `scheduled_tasks`. Credential Request notifications also carry `requestId`. Bot content loads from the Conversation Snapshot when its Conversation opens, then updates through the Bot stream.

A message item can carry `work` with `messageId` and `status`. A request can be `queued`, `running`, `waiting` for a delegated report, `completed`, `failed`, or `interrupted`. On restart, the daemon resumes queued inputs with the current model and credential. If configuration is missing, queued work reports `reason: "provider_unconfigured"` and resumes when Settings are saved.

### Autonomous recovery

The Bot receives tool results and interactive Subagent failure reports through Rig. It can continue, ask a question, or explain the failure in Chat. Eligible reads automatically retry transient failures within a bounded attempt budget. A lost response from an operation that might change external state leaves an effect guard tied to the operation and its destination. Verify the external state before asking the Bot to repeat the operation. The matching call requires fresh manual approval, including on the original Target Device for native desktop calls.

After a restart, work already running or waiting for a delegated report becomes `interrupted`. Use **Retry** on the originating message for eligible infrastructure failures or interrupted work. When a Turn already saved partial progress, the retry continues from saved replies with current Settings and retains the effect guards. Interactive Subagent failures reach the root Bot in the report-handling Turn, where it can decide how to respond.

### Structured activity logs

Use `--file-logs` with `RUST_LOG=metheus_agent_daemon=debug,metheus_agent=debug,metheus_daemon_core=debug` to inspect execution activity in `~/.metheus/logs/agent-daemon.log`. The file sink rotates at 5 MiB and keeps three archives. Tool, Subagent, Precheck, and Scheduled Task activity records include the Bot and correlation IDs, an allowlisted activity name and destination, and completion duration, status, and coded failure when available. Logs omit tool arguments, outputs, and secret payloads. SQLite retains the Conversation, work and result state needed for recovery, and the authorization records shown in the timeline.

### Pending Scheduled Task Triggers

A Scheduled Task has one active Run at a time. When it ends, the daemon starts one following Run for its pending Triggers. A time, file, or MCP resource task keeps only the latest pending Trigger. A time occurrence already due when the Run ends also counts, even if the alarm has yet to fire. Pending Triggers survive restart. Occurrences and changes missed while the daemon is stopped are skipped.

Stopping a Run preserves its pending Triggers. Disabling or deleting the task or changing its Trigger, including its time rule, clears them.

On restart, the daemon reruns an interrupted Scheduled Task Run once with its original Trigger input and the task's current instructions and permissions. If Precheck already found a change, the Action uses that finding. The brief tells the Bot to check whether the earlier attempt partly completed any external actions. A one-time task stays until its rerun ends. Terminal failures, including an interrupted rerun, appear in **Failed Runs** in the Scheduled Tasks drawer. A paired device notification opens that drawer. Dismissing a failure removes the Run’s record and leaves its plan alone.

### Scheduled Task webhooks

Ask the Bot in chat to create or edit a Scheduled Task with an incoming webhook Trigger. Open **Webhook setup** for the task in the Scheduled Tasks drawer to see its POST URL and bearer credential. The setup endpoint `GET /bots/{bot}/scheduled-tasks/{task}/webhook` returns `{path, token}` and requires the usual paired-device or operator authorization.

Send `POST /webhooks/{bot}/{task}` with `Authorization: Bearer <webhook-token>` and `Content-Type: application/json`. The body can contain up to 16 KiB of JSON. The credential grants access to that Trigger. Use the Daemon's loopback address for a local sender or an HTTPS proxy reachable by a remote sender. Configure the proxy to preserve the authorization header and keep it out of logs.

A delivery returns `202` when the daemon starts a Run or saves the payload as pending during an active Run. The next Run receives all pending payloads in arrival order and runs its Precheck once if configured. The task's current saved instructions, permissions, and reporting policy apply. The Action can use the JSON as evidence. Send only data the Bot needs for the task.

A delivery with malformed JSON returns `webhook_body_invalid`. An oversized body returns `request_body_too_large`, and a missing or unsupported JSON content type returns `request_json_content_type_required`. Each response includes an English diagnostic message.

Each task can hold up to 64 KiB of pending payloads, measured in stored JSON bytes. A delivery that would exceed the limit returns `429 webhook_pending_full` with a `Retry-After` header of 60 seconds. The rejected delivery is discarded. At startup, an interrupted Run reruns with its original payloads before the task handles pending payloads. An enabled task with pending payloads and no rerun starts one Run for those payloads.

An authenticated delivery returns `204` if the task is disabled or its Trigger registration changes before admission. The daemon records no delivery in either case. The webhook token stays valid across enablement changes and normal restarts. Deleting the Trigger invalidates its token, and rotating the operator token invalidates all webhook tokens.

### Rig lifecycle

The daemon restores committed model context when it creates a Bot's root Agent. Admission saves a user message and its queued work in one SQLite transaction. The Inbox effect carries the Bot and durable user message ID. Rig provides `DeliveredAs` and `DeliveredIn` when the message reaches a Turn. Before its model request can start, the daemon durably marks the delivered input as running. Model calls and tools retain the eligible source for each invocation.

`SubagentsPlugin` owns delegation, messaging, and reports. The daemon records the originating authored input for a delegated request and resolves it when the root commits its report reply. A live report can wake the root using its existing connection. Settlement commits the reply, work state, and corresponding events before notifying the POST or Conversation streams.

### Control ongoing work in chat

Send the correction, cancellation, or progress question as another message to the same Bot. Name the operation when more than one is active. The Bot uses `redirect_work` to deliver a correction through Rig's Inbox to the chosen Subagent. An earlier lookup can finish, but the Agent receives a superseded notice in place of its result when the lookup predates the correction. Independent work continues.

When asked for progress, the Bot can inspect running Subagents and those waiting for delegated work. An ambiguous change or cancellation prompts a question. For a clear cancellation, the Agent calls Rig's `StopTurn` on the selected Subagent and its descendants. A tool or external operation can only stop where its execution supports cancellation. A stop does not undo a completed external action.

#### Live correction acceptance

With authorization to use a tool-capable Chat Completions model, set `OPENAI_BASE_URL` to its API root, `METHEUS_AGENT_MODEL` to its model ID, and `OPENAI_API_KEY` through the approved credential environment. From `apps/agent-daemon`, run the opt-in check in that environment.

```sh
cargo test --locked -j 3 --test conversation \
  work_control::live::a_live_model_reports_only_the_corrected_label -- --ignored --exact --nocapture
```

The test starts the daemon with a disposable database and a loopback provider relay. The relay handles only the three neutral parcel lookup briefs locally. It forwards planning, correction, and report generation to the configured model. The fixture holds both the original Alder lookup and the independent Birch tally, sends the correction, then releases the old result after the correction reply commits. It waits for the south-depot query before releasing the corrected label and the Birch tally. Success requires a committed reply containing `BLU-159` and `12`, with no assistant message publishing `GRN-807`. The gateway credential stays in the relay process and is never written to the daemon database.

The fixture prints the lookup and report route, the short Rig Agent IDs, and the committed message ID for label-bearing replies. An obsolete mention gets a diagnostic classification when its wording makes the use clear. The acceptance still fails if any committed reply includes the obsolete label.

## Observational Memory

The Agent Daemon builds each Bot's historical context from the same SQLite view of its active observations and remaining eligible Message History. A historical source is represented once by raw text or by an observation that covers it. Rig supplies the active Turn, including current attachments and paired tool calls and results. Published reports hand off by their committed message ID. Conversation Timeline message items and Recall use the original messages.

The Observer uses the selected chat connection to prepare observations for settled committed text. System instructions, live tool payloads, retry records, and attachment bytes stay outside the Observer transcript. Tool outcomes in committed replies and reports can be observed. Successful Subagent reports to the Bot are saved as attributed history for Memory while Rig retains their live delivery identity. Superseded report text is masked in model history. Queued, running, waiting, and interrupted work remain outside observation coverage. Later settled ranges can be observed while a gap remains. An explicitly retried source returns through its live delivery and becomes observable when it settles. An upgrade imports the existing rolling summary as the first active observation with its saved coverage. Recall still has the original historical evidence.

A prepared observation becomes active when it can replace its raw sources in a model request. The Reflector condenses older active ranges and preserves newer records. Failure retains the previous active observations and uncovered originals. The daemon reserves output space using the selected model's limits and a 65,536-token fallback window for unknown aliases. Catch-up pauses only the affected request. If the full request still cannot fit by the deadline, the daemon returns `incomplete_context` before dispatch to the main model. Explicit whole-Turn retry is available when the refusal occurred before tool execution.

The [verification guide](observational-memory-verification.md) covers scripted replay, live evaluation, and threshold tuning. The [rolling-summary baseline](../../docs/observational-memory-baseline.md) records historical behavior.

## Public Web search

The `web_search` tool is available to Bots at startup. Configure Brave, Tavily, or both with `PUT /settings/web-search` using an operator or paired-device Bearer token. The daemon stores the configuration in SQLite and reads it on each tool call, so key rotations and default changes take effect during an active Turn.

```json
{
  "defaultProvider": "brave",
  "braveApiKey": "<Brave API key>",
  "tavilyApiKey": "<Tavily API key>"
}
```

Omit `braveApiKey` or `tavilyApiKey` to keep its saved value, send `null` or an empty string to remove it, or supply a printable ASCII key without whitespace to replace it. An explicit `defaultProvider` must be `brave` or `tavily` and have a saved key after the update. Omit the field or send `null` to retain the current saved default while its key exists. Otherwise the daemon chooses the first provider with a saved key, in Brave then Tavily order.

An invalid key returns HTTP `400 invalid_api_key`. Selecting a default provider without a saved key returns HTTP `400 invalid_default_provider`. Invalid fields or values leave Settings unchanged.

`GET /settings/web-search` and successful `PUT` requests return the same status. The response reports key presence and never includes key values. A saved Brave key alone yields the following response.

```json
{
  "defaultProvider": "brave",
  "source": "saved",
  "brave": {"hasApiKey": true, "source": "saved"},
  "tavily": {"hasApiKey": false, "source": null}
}
```

When there are no saved search keys, the daemon falls back to `BRAVE_API_KEY` and `TAVILY_API_KEY` from its environment. Status then reports `source: "environment"` for the default and each available provider. Brave is the default when both environment keys are set. With no effective keys, `defaultProvider` and all `source` fields are `null`, and both `hasApiKey` fields are `false`. [Brave Search API](https://api-dashboard.search.brave.com/api-reference/web/search/get) · [Tavily Search API](https://docs.tavily.com/documentation/api-reference/endpoint/search)

Ask a Bot with a tool-capable model to search the public Web and cite its sources. Name a provider in Chat to select it, or let the tool use the current default. Each call returns up to five ranked results with source URLs and available snippets.

The daemon sends the selected search provider the query after **Automatic review** under **Settings → Bot → Permissions**, including when the host-tool mode is **Run all**. A clear no-match decision allows the verified read. Matching **Always ask** rules, conflicting rules, and inconclusive reviews ask for approval in the originating Conversation. The approval shows the query and selected provider.

## Daemon-host tools

Set `host_tools_enabled = true` in `config.toml` and restart to enable `read`, `edit`, `write`, and `shell` on the daemon host. All Bots share the Agent Workspace. Use `workspace = "workspace"` for the default directory, or specify an existing absolute directory disjoint from the Daemon Home. Every Bot, Conversation, attachment, and message request requires an operator or paired-device `Authorization: Bearer <token>` header. The daemon returns `401 device_pairing_required` before admitting unauthorized work.

Describe the file or directory in Chat. **Settings → Bot → Permissions** saves the approval mode and the **Always ask** and **Allow without asking** rules for this Daemon. New Daemon Homes use **Automatic review**. A separate request to the configured model checks each proposed call against the user's request and the saved rules. An unmatched `read` can proceed. Other unmatched calls, conflicting rules, and inconclusive reviews ask for approval in the originating Conversation. Any paired client can answer once, and the decision and reason appear in the Conversation Timeline. **Run all** lets authenticated Daemon-host calls proceed under the same Workspace and OS checks.

`read` returns UTF-8 text or a supported PNG, JPEG, GIF, or WebP image. Images are sent to the selected model when its provider and model support image input. `edit` applies the requested replacements together. `write` creates a file or replaces a text version observed by the calling Agent during the current daemon run. If the file changes after observation, read it again before replacing it. File tools resolve paths within the configured workspace.

`shell` starts in the configured directory or a `cwd` within it. It uses `sh` on Linux and macOS and Windows PowerShell on Windows. It returns stdout and stderr with an exit status or a timeout when `timeout_secs` is reached. Commands run with the permissions of the daemon account. The starting directory limits where a command launches. Commands can access anything the daemon account can access. On Windows a timeout stops PowerShell itself, and a subprocess may continue.

Run `cargo test --locked -j 3 --test conversation host_tools` from `apps/agent-daemon` on each supported host. The tests use a disposable workspace and scripted loopback providers.

## Connect Apps

Use **Settings → Connect Apps** to add a Custom MCP with a Streamable HTTP endpoint reachable from the Agent Daemon. If the endpoint requires a bearer token, enter it in Settings. The Daemon saves it in SQLite under the same filesystem permissions as provider credentials. A different endpoint or account requires its own authorization. Open the app detail to discover tools and choose one permission mode for the app. All Bots on the daemon can use the connection. In Chat, name the app and, if applicable, its account.

Connect Apps shows the official catalog with links to each provider’s MCP documentation. Official OAuth connections remain unavailable by default pending approved real-account validation for each provider and callback path. Use a Custom MCP to configure an active connection.

MCP apps start in **Automatic review**. The Daemon checks **Always ask** and **Allow without asking** rules and whether the current request authorizes the proposed MCP call. This review applies even when **Run all** is selected for Daemon-host tools. To classify a tool as a verified read for retry handling, review what the tool does and record its endpoint, name, and exact input schema in the Daemon's `config.toml`. Restart the Daemon to load the definition.

```toml
[[mcp_read_tools]]
endpoint = "http://127.0.0.1:9000/mcp"
name = "find_item"
input_schema = '{"type":"object","properties":{"item":{"type":"string"}},"required":["item"]}'
```

When no saved rule matches, automatic review allows an MCP call that clearly fits the request, including an explicitly requested write. A call beyond the request or with unclear effects requires manual approval. A call that requires approval appears in the originating Conversation. Any paired device can respond once. If a write or unclassified call loses its response, verify the outcome before asking the Bot to repeat it. A matching attempt on the original connection requires fresh manual approval and uses its current permissions.

### Official MCP OAuth validation settings

Approved validation deployments can specify client registration in the Daemon Home’s `config.toml`. The `mcp_oauth.apps` table is keyed by the catalog’s `serviceId`. Configure only the services under validation, then restart the Daemon. Include the provider-issued account ID and any applicable workspace ID in validation before enabling a connection path. [Phase-one validation](https://github.com/x-metheus/metheus/issues/67)

| Service ID | Registration for validation | Provider setup |
| --- | --- | --- |
| `notion` | `cimd` or `dcr` | Use a publicly reachable HTTPS Client ID Metadata Document for `cimd`, or use Notion’s advertised registration endpoint for `dcr`. [Notion client guide](https://developers.notion.com/guides/mcp/build-mcp-client) |
| `linear` | `dcr` | Use Linear’s advertised registration endpoint. Request the `read` scope for a read-only grant. [Linear MCP guide](https://linear.app/docs/mcp) |
| `github` | `preregistered` | Supply a pre-registered GitHub App or OAuth App client ID and a reference to its client secret. Register the selected callback with GitHub. [GitHub host integration guide](https://github.com/github/github-mcp-server/blob/main/docs/host-integration.md) |

For a browser on the Daemon host, the loopback callback uses `http://127.0.0.1:<daemon-port>/mcp/oauth/callback`. For a remote browser, set `mcp_oauth.https_callback_url` to the full browser-reachable HTTPS redirect URI and forward that path to the Daemon’s `/mcp/oauth/callback` handler while preserving the public `Host` header. Configure the proxy to omit the callback query string from access logs. Register the exact URI with the issuer or list it in the client metadata when applicable. With no HTTPS callback configured, a Desktop client paired to a remote Daemon can receive the browser response on an ephemeral local port and relay it over its paired connection. Use that option only when the issuer and OAuth registration accept that loopback URI.

```toml
[mcp_oauth]
https_callback_url = "https://daemon.example.com/mcp/oauth/callback"

[mcp_oauth.apps.notion]
registration = "cimd"
cimd_url = "https://daemon.example.com/oauth/client-metadata.json"

[mcp_oauth.apps.linear]
registration = "dcr"
scopes = ["read"]

[mcp_oauth.apps.github]
registration = "preregistered"
client_id = "your-registered-client-id"
client_secret_env = "METHEUS_GITHUB_MCP_CLIENT_SECRET"
```

`cimd_url` is the public HTTPS URL the issuer uses as the client ID. Its document must list the redirect URIs for that client. Supply `client_id` for an existing registration. If the client is confidential, set the secret in the Daemon process environment and put the variable’s name in `client_secret_env`. `scopes` is an optional list of OAuth scope strings.

For developer validation with a controlled issuer and MCP server, use the separate `controlled-fixture` service ID. Set `fixture_endpoint` to the loopback MCP endpoint. Supply the fixture’s public `client_id`. The official catalog URLs are fixed.

```toml
[mcp_oauth.apps.controlled-fixture]
registration = "controlled_fixture"
fixture_endpoint = "http://127.0.0.1:9000/mcp"
client_id = "fixture-client"
```

## Desktop tools

Keep Metheus open on the paired desktops. In Chat, say “Find the contract in Documents on Mac mini” or “Read `Downloads/report.txt` on this computer.” Use the paired device’s name or an unambiguous short form. “This computer” refers to the desktop that sent the message. The Bot asks for clarification when it needs a more specific device or path.

The target desktop resolves an absolute path, a `~/` path, or a named folder such as `Documents`, `Desktop`, or `Downloads`. Each native prompt shows the operation and its resolved local scope. Choose **Allow once** or **Deny** for each call. File tools refuse symbolic links within the scope. Shell tools start in the specified folder and run with the desktop account’s permissions.

The Bot receives results and permission errors from the execution device. An offline or revoked target cannot accept the operation. If a disconnect leaves the outcome uncertain, verify the result on the original device before asking the Bot to repeat it in Chat. The original target must be connected and will ask for fresh native approval.

One message can name different devices for different operations, and each operation gets its own approval. Unrelated requests use the daemon-host workspace when host tools are enabled. The attachment button adds a copy of the selected files to the Conversation.

The native app uses Rig `0.47.1` for these operations and requires Rust `1.97.1` or newer.

## Shared UserMemory

A Bot can save a fact or standing preference from its current user message. For example, say “Always reply in French,” “My time zone is Europe/Paris,” or “Please call me Áine.” The daemon verifies the proposal against the original committed text and shares the saved value with all Bots on that daemon. Use a direct first-person statement for facts, such as “Remember that my favorite tea is hojicha.” Ambiguous wording requires clarification. Use a model that supports tool calls when saving UserMemory.

Ask any Bot “What do you remember about my units preference?” to inspect the current value. If the source is available, the Bot can cite its Conversation and quote your original statement. Say “Change my units preference to metric” to correct it, or “Forget my units preference” as its own message to clear it for every Bot. The original Conversation messages remain readable. A later explicit statement can establish the preference again.

Each model request receives the current reply language, time zone, and preferred name when available. Other entries are selected by matching words from the current request against the entry's topic, with a limit of six. A current instruction such as “Reply in English this time” takes precedence for that request. Request context and tool traces do not become Conversation messages.

### Storage and provenance contract

`user_memory` holds one current value per key. Recurring keys are `preferences.reply_language`, `profile.time_zone`, and `profile.preferred_name`. Additional keys are `preferences.units`, `preferences.format`, and `facts.<snake_case_topic>`. Each row stores `source_bot_id`, `source_message_id`, `source_order`, and the half-open UTF-8 byte range `[evidence_start, evidence_end)` in the original user text. Source identifiers survive deletion independently of the source row. A missing source row makes the original evidence unavailable.

`messages.id` is the global committed order. `message_order` keeps its SQLite high-water mark across restarts and source deletion. Message insertions allocate through the daemon Store, and the insertion trigger advances the high-water mark in the same transaction. The memory write updates SQLite only for a strictly newer `source_order`, then publishes the committed value to Rig's shared read snapshot.

When Rig builds a request, the daemon binds it to the most recent authored input delivered into that Turn and present in its model context. Tool calls carry the source of the model effect that produced them. The daemon verifies the source Bot, message ID, user role, and verbatim evidence against SQLite. Report-only Turns have no source for memory writes.

`user_memory_forgotten` stores the last committed user message order for each forgotten key. A forget transaction removes the value and records its order, even if no value has been saved yet. A newer verified statement replaces the tombstone with a current value. Across both tables, the latest applicable user message wins. An equal order is a repeat and cannot change the state. The daemon holds the snapshot write lock across the commit and publication so model preparation sees the complete change.

Inspection returns current values only. Available sources include the originating Bot ID and name, committed message ID, and verbatim evidence. The source is `null` when its original message is unavailable. Conversation Snapshot message items carry the original text.

Model requests treat UserMemory as authoritative for standing preferences. When applicable, a forgotten key is accompanied by its committed order instead of its old value. Historical Recall results should carry their original committed message IDs. Observational Memory summaries should retain the committed order they cover. Earlier statements, summaries, Recall results, and prior tool receipts are historical context. Only a new, explicit authored user statement can restore a forgotten key.

## Conversation attachments

In the Desktop Conversation, choose **Attach files** or drop files into the composer, then send a message. Desktop reads the selected files and submits bounded UTF-8 text or supported static image content. Source paths stay on the Desktop, and submitted content stays available to the daemon after the client disconnects. Open an attachment in history to view or save the submitted content. The Conversation cannot open the original file, including after reconnecting. Use **Reuse** to attach available content from the same Bot's Conversation to a new message. The daemon checks access when it accepts the message.

Include an optional `attachments` array in a message POST. The daemon associates entries with the committed message in array order. The `text` field remains required and stores the exact user-authored text used for UserMemory evidence. Attachment content enters the selected model's current Turn. A later Turn can include the content again by referencing its ID.

```json
{
  "text": "Use the new note and the diagram I attached earlier.",
  "attachments": [
    {"type":"inline","name":"sample.txt","mediaType":"text/plain","content":"Sample material is cobalt."},
    {"type":"reference","id":"e30e61e5-aaea-4840-a622-ebe5167d4df5"}
  ]
}
```

Send extracted plain UTF-8 text in `content` for `text/plain`, up to 64 KiB. For `image/png`, `image/jpeg`, `image/gif`, and `image/webp`, send standard padded base64 of a static image up to 1 MiB decoded and 2,048 pixels on either axis. The daemon verifies the format and decodes the image before storing its original bytes. The JSON request limit is 2 MiB with up to eight attachment entries. Use a file name as the label. Extract document text on the client before sending it. Both text and image content are shared with the configured model provider when used in a Turn.

The Conversation Snapshot includes an `attachments` array on each message with attachment records. Each record has `id`, `name`, `mediaType`, and `available`. Download available content from the attachment GET route. Both download and reference reuse require an existing association in the target Bot's Conversation on the connected daemon. Unknown IDs and IDs from another Bot return `404 attachment_not_found`. A malformed POST reference returns `422 invalid_message`. A rejected reference leaves the submission uncommitted.

An admitted message with an unusable attachment emits an `attachment_warning` SSE event with `attachmentId`, `code`, and `message` before reply fragments. Missing, invalid, or over-limit content gives `attachment_unavailable`. An unsupported MIME type gives `attachment_format_unsupported`. These records are visible in the Conversation with `available: false`, and their content GET returns `410 attachment_unavailable`. A valid image for a text-only selected model gives `attachment_model_unsupported` and remains downloadable. The Agent can still use the message text and any usable attachments.

OpenAI Chat Completions and Anthropic Messages accept text attachments as text parts. For image support, the daemon uses the pinned Rig catalog for known models, including `openai/gpt-4.1-mini` and `anthropic/claude-haiku-4-5`. For unlisted gateway aliases it uses Rig's provider wire capability rule. Select an alias the gateway documents as vision-capable. Provider failures appear as `turn_failed` and the committed message stays in the Conversation. [Rig model catalog](https://docs.rs/rig-core/0.47.1/rig_core/catalog/) · [OpenAI vision guide](https://developers.openai.com/api/docs/guides/images-vision/) · [Anthropic vision guide](https://platform.claude.com/docs/en/build-with-claude/vision)

### Live attachment smoke

Use a disposable daemon database, an authorized credential, and a vision-capable model that supports streaming on the selected endpoint. For an authorized Chat Completions gateway, set `OPENAI_BASE_URL` to its API root and select its vision-capable model ID in Settings or through `METHEUS_AGENT_MODEL`. Start a fresh Bot as in the smoke test above. Put a neutral text sample that says `Calibration sample: cobalt.` in `sample.txt` and prepare a static red PNG named `pixel.png` within the stated limits. Run this with `curl` and `jq`.

```sh
(
  set -eu
  attachment_request=$(mktemp)
  trap 'rm -f "$attachment_request"' EXIT
  base64 < pixel.png | tr -d '\r\n' |
    jq -Rs --rawfile note sample.txt '{
      text: "Which calibration sample does the text name, and what color is the PNG?",
      attachments: [
        {type:"inline",name:"sample.txt",mediaType:"text/plain",content:$note},
        {type:"inline",name:"pixel.png",mediaType:"image/png",content:.}
      ]
    }' > "$attachment_request"
  operator_header | curl -fsSN "$base/bots/$bot/messages" -H @- \
    -H 'Content-Type: application/json' --data-binary @"$attachment_request"
)
```

Expect a committed reply identifying cobalt and red and a Conversation with both attachment IDs on the submitted message.

## Recall

An Agent using a tool-capable chat model can call `recall` with a query. Recall searches committed user and assistant text from the calling Bot before the first user message delivered to its current Turn. A report-only Turn searches the committed history at lookup. Recall returns up to five historical matches with `bot_id`, `message_id`, `role`, verbatim `text`, and the half-open UTF-8 range `[start_byte, end_byte)` in the original message. `message_id` is the global committed message order and matches the ID on the original message. Each tool result labels its messages as `historical`. Recall evidence has no authority to update UserMemory or establish a current preference.

When the user asks which other Bot discussed a specific earlier topic, the Agent can opt in with `recall` and `scope: "source_bot"`. This searches the owner's other Bots on the same daemon for messages committed before the current Turn. It returns up to three matching passages with the source Bot's current name and stable ID. Reference-code queries require an exact identifier match, and topic queries use a minimum semantic similarity. The Agent receives the passages in the same Turn and replies in the current Conversation.

The daemon embeds and indexes messages locally. Ordinary chat can run while Recall verifies the model or builds its index. A Recall call can catch up on pending messages within its scope. If the Agent chooses to use Recall, retrieved text is included in the configured chat provider's next request.

### Offline provision

Release packages include the pinned Xenova multilingual E5 small INT8 ONNX export at revision `761b726dd34fb83930e26aab4e9ac3899aa1fa78`. To prepare these same assets for a separate offline host, run `metheus-agent-daemon --prepare-recall-model /path/to/recall-model` on a connected machine and copy the verified directory. The destination must have an existing parent directory. The following downloads the same files independently from `apps/agent-daemon`.

```sh
recall_dir=/path/to/recall-model
hf download Xenova/multilingual-e5-small \
  --revision 761b726dd34fb83930e26aab4e9ac3899aa1fa78 \
  --local-dir "$recall_dir" \
  onnx/model_int8.onnx config.json tokenizer.json special_tokens_map.json tokenizer_config.json
recall_manifest="$PWD/../../crates/daemon-core/recall-model.sha256"
(cd "$recall_dir" && sha256sum -c "$recall_manifest")
```

The daemon first uses `METHEUS_AGENT_RECALL_MODEL_DIR`, when set, then the model included with the desktop or standalone executable. Operators can override the bundled directory with `METHEUS_AGENT_RECALL_BUNDLE_DIR`. For a deployment without bundled assets, set `METHEUS_AGENT_RECALL_DOWNLOAD=1` to download in the background to `cache/recall-model` under the Daemon Home. Desktop-managed startup enables this fallback by default. The daemon verifies the five files against [recall-model.sha256](../../crates/daemon-core/recall-model.sha256), loads them through FastEmbed, and runs a CPU inference check. It publishes a new cache after the checks pass. Use `--verify-recall-model /path/to/recall-model` for an offline check without starting the daemon. To override the download source, set `METHEUS_AGENT_RECALL_MODEL_SOURCE`.

`GET /recall/status` reports `loading`, `ready`, or `unavailable` with a reason. Chat remains available during preparation and failure. Reasons include `not_configured`, `model_missing`, `model_unreadable`, `download_failed`, `verification_failed`, and `initialization_failed`. To retry a failed download, restore access and restart the daemon. For a rejected existing directory, replace the files with verified copies before restarting. A failed download never publishes an incomplete model directory.

The index uses FastEmbed 4.9.1 with the ONNX Runtime 1.20.0 CPU build, 384-dimensional normalized mean pooling, FastEmbed's 512-token limit, and one input per dynamic quantization batch. Queries use `query: ` and trimmed text. Passages use `passage: ` and verbatim text in windows of up to 480 UTF-8 bytes with 80 bytes of overlap, aligned to character boundaries. Exact case-insensitive identifier tokens containing digits take priority over cosine similarity. SQLite stores versioned vectors as derived data keyed to their original messages. Change the index version when changing artifacts or preprocessing so the daemon rebuilds affected rows from original Message History. [Model card](https://huggingface.co/intfloat/multilingual-e5-small) · [Pinned export](https://huggingface.co/Xenova/multilingual-e5-small/tree/761b726dd34fb83930e26aab4e9ac3899aa1fa78) · [FastEmbed 4.9.1](https://docs.rs/fastembed/4.9.1/fastembed/)

### CPU evaluation

The [fixture](tests/fixtures/recall.json) uses 16 neutral passages and 14 labeled queries across English, Spanish, French, German, Portuguese, Chinese, Japanese, and mixed Chinese/English. Candidate runs used the pinned Rust Rig adapter and ONNX Runtime, one embedding at a time, on three logical CPUs on a Linux x86_64 Ryzen 9 7900X. Timings include local model loading and tokenization. Peak RSS is for the standalone probe. The table gives semantic ranks before exact identifier matching.

| Candidate | Artifact bytes | Load | Index 16 | Query p50 / max | Peak RSS | Top 1 / 3 / 5 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Xenova multilingual E5 small INT8 | 135,138,591 | 1.52 s | 37.1 ms | 1.9 / 2.4 ms | 806 MiB | 10 / 13 / 14 |
| Xenova multilingual E5 small FP32 | 487,352,531 | 2.23 s | 85.5 ms | 4.2 / 5.4 ms | 1,545 MiB | 10 / 13 / 14 |
| Qdrant multilingual MiniLM L12 v2 quantized | 252,138,706 | 1.67 s | Runtime error | — | — | — |

INT8 matched FP32 on aggregate recall with 28% of the artifact bytes. It ranked the German-to-French match third and the Japanese-to-English match fifth, one position below FP32 for each. Both E5 models ranked bare `GDN-417-R` first and placed the near neighbor above `GDN-417-Q` when the identifier appeared in a sentence. The daemon prioritizes exact tokens. MiniLM loaded but failed first inference with a missing `encoder.layer.0.attention.output.LayerNorm.weight` input to `SkipLayerNormalization`. The CPU results are specific to the measured Linux host. [MiniLM candidate revision](https://huggingface.co/Qdrant/paraphrase-multilingual-MiniLM-L12-v2-onnx-Q/tree/faf4aa4225822f3bc6376869cb1164e8e3feedd0)

To exercise the real daemon and verified local model with a scripted provider on loopback, run from `apps/agent-daemon`.

```sh
METHEUS_AGENT_RECALL_TEST_MODEL_DIR="$recall_dir" cargo test --locked -j 3 \
  --test conversation recall_returns_original_messages_from_the_calling_bot_after_restart \
  -- --ignored --exact
METHEUS_AGENT_RECALL_TEST_MODEL_DIR="$recall_dir" cargo test --locked -j 3 \
  --test conversation source_recall::source_bot_recall_returns_matching_originals_in_the_current_conversation \
  -- --ignored --exact
```

## Checks

Run from `apps/agent-daemon`.

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked
```

The `recall` Cargo feature is enabled by default and compiles the local ONNX/FastEmbed inference engine. For faster local iteration on non-Recall changes, pass `--no-default-features` (for example, `cargo test --locked --no-default-features`), which still runs asset-verification and all non-ignored unit and integration tests.

Integration tests launch the actual daemon binary with temporary Daemon Homes and scripted loopback OpenAI Chat Completions, Anthropic Messages, and custom OpenAI Responses endpoints. The tests use fixture credentials. Run `cargo test --locked --test conversation provider_settings` for the custom Provider Settings scenarios.
