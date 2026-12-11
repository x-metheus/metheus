# Metheus Daemon Home and Startup

The **Agent Daemon** uses a single fixed **Daemon Home** on its host at `~/.metheus`. Desktop-managed and standalone launches share the same home directory, configuration, and locking contract. A remote desktop connects to the daemon over HTTPS through the paired device flow without touching local daemon files. Each host runs one **Agent Daemon** with one shared **Agent Workspace** for all its **Bots**.

## Daemon Home

Resolve the **Daemon Home** in binary entrypoints from the running account's home directory via Rust's `std::env::home_dir()` joined with `.metheus`, rejecting missing or relative home paths with `daemon_home_unavailable`:

| Platform | Default Daemon Home |
| --- | --- |
| Linux | `$HOME/.metheus` |
| macOS | `$HOME/.metheus` |
| Windows | `%USERPROFILE%\.metheus` |

Spawned-process tests isolate their **Daemon Home** by passing an absolute temporary directory in `HOME` on Unix or `USERPROFILE` on Windows. In-process library tests pass a temporary path to an internal constructor. The daemon and desktop resolve the **Daemon Home** from the running account’s home directory in every launch mode. Use a local filesystem that supports OS file locking and durable SQLite writes.

## Directory layout

Single files live flat at the root of `~/.metheus/`. Subdirectories exist only for multi-file trees:

```text
~/.metheus/
  config.toml          # optional operator startup settings (defaults apply when absent)
  metheus.sqlite3      # durable daemon state, settings, and API keys (0600 on Unix)
  backups/             # automatic SQLite snapshots before schema upgrades (on demand)
  settings-token       # persistent operator bearer token & webhook signing key (0600 on Unix)
  instance-id          # stable UUID text identifying this Daemon Home (0600 on Unix)
  daemon.lock          # single-instance startup and initialization lock
  workspace/           # default shared Agent Workspace
  cache/               # rebuildable data such as downloaded Recall model assets (on demand)
  logs/                # optional daemon file logs (on demand)
```

| Path | Owner and contents |
| --- | --- |
| `config.toml` | Optional operator-owned startup settings (`listen_port`, `workspace`, `host_tools_enabled`, `http_request_enabled`, `mcp_read_tools`, `mcp_oauth`, `vault_key_file`). Read once at startup; defaults apply when the file is absent or omits fields. |
| `metheus.sqlite3` | Durable state for **Bots**, **Conversations**, attachments, work, **Scheduled Tasks**, pairing records, **Provider Configurations**, **MCP Connections**, **Bot Approval Rules**, Web Search, and **Vault Credentials**. The daemon pre-creates the database and sets it and any existing SQLite sidecars to `0600` on Unix. New sidecars inherit the database permissions. |
| `backups/` | Automatic SQLite snapshots created on demand before schema upgrades. The directory uses `0700` and its regular files use `0600` on Unix. Windows uses the user-profile ACL. |
| `settings-token` | Persistent operator Bearer token stored as text (`0600` on Unix). The token consists of 32 random bytes encoded as 43 unpadded base64url characters. Readers ignore trailing line endings. The token authorizes operator HTTP routes and derives **Scheduled Task** webhook signing keys. |
| `instance-id` | Plain-text UUID (`0600` on Unix) generated on first startup so the local desktop client can detect when `~/.metheus` was wiped and recreated. |
| `daemon.lock` | OS advisory lock file opened read+write and locked with `std::fs::File::try_lock()` for the lifetime of the running daemon. |
| `workspace/` | Default **Agent Workspace**, shared by all **Bots** on the host. |
| `cache/` | Rebuildable data such as downloaded model assets. Created on demand, independent of `config.toml`. |
| `logs/` | Optional daemon file logs. Created on demand, independent of `config.toml`. |

## Startup and auto-initialization

Run the **Agent Daemon** directly. Each startup initializes missing state and validates existing state under the startup lock.

1. Resolve `~/.metheus` via `std::env::home_dir()`, verify it is absolute, create it if missing, and enforce `0700` on Unix.
2. Open or create `~/.metheus/daemon.lock` with read+write access (required for Windows `LockFileEx`) and acquire a non-blocking exclusive OS lock (`File::try_lock()`). Exit immediately with `daemon_already_running` if another process holds the lock.
3. Read `config.toml` and apply defaults for missing fields or an absent file (`listen_port = 8765`, `workspace = "workspace"`, `host_tools_enabled = false`, `http_request_enabled = true`). Resolve the configured Workspace and ensure the default `workspace/` directory exists at `0700` on Unix.
4. Create any missing `settings-token` and `instance-id` atomically using a temporary file, `sync_all`, and rename. Tighten both files to `0600` on Unix and validate them on read. Invalid files fail with `settings_token_invalid` or `instance_id_invalid`.
5. On Unix, prepare `metheus.sqlite3` and its existing sidecars with `0600` permissions.
6. Open the database and check its SQLite `application_id` and `user_version`. Refuse a Metheus schema newer than the daemon supports with `database_schema_too_new`. Reject an unknown marker, an invalid version, or a nonempty unversioned database with `database_schema_unversioned`.
7. After validation, tighten an existing `backups/` directory to `0700` and its regular files to `0600` on Unix. Initialize an empty database. Take an online snapshot of a supported database at an earlier schema version and apply each pending migration in order.
8. Bind the loopback HTTP listener. After binding succeeds, recover persisted runtime state on the same database connection and start serving.

Because the kernel releases `File::try_lock()` automatically when a process exits or is killed, crashes leave no stale lock state.

## Schema upgrades and backups

Stop all external SQLite writers before starting a daemon upgrade. `daemon.lock` coordinates **Agent Daemon** processes only.

The daemon creates `backups/` on the first schema upgrade of a versioned database. A fresh database and an already-current database skip automatic snapshots. Each `.bak` file is a standalone database snapshot that includes all committed WAL data at backup time. The filename records the source schema version, a UTC timestamp, and a UUIDv4 suffix. These snapshots contain credentials and cover the database only. Use the full offline procedure to back up or restore `config.toml`, `settings-token`, `instance-id`, and the **Agent Workspace** along with the database. [Offline backup and restore](../../apps/agent-daemon/README.md#offline-backup-and-restore)

A backup failure stops the upgrade with `database_backup_failed` before any migration runs. If a migration fails, startup logs `database_migration_failed` and the path to the preserved snapshot. Earlier successful migration steps stay committed. A retry takes a snapshot of the version it resumes from. The daemon prunes its own snapshots to the three newest after all pending migrations commit successfully. A pruning error is logged as a warning.

## Security and credentials

- The daemon enforces directory mode `0700` and sensitive file mode `0600` on Unix on each startup. On Windows it relies on the user-profile ACL.
- Provider, MCP, and Web Search credentials are stored in `metheus.sqlite3` under OS file permissions. **Vault Credential** secret fields use authenticated encryption. To recover them, keep a separate protected backup of the original Vault key outside Daemon Home. Vault metadata and public fields remain readable. [Credential Vault encryption at rest](credential-vault-at-rest-encryption.md)
- The desktop launcher uses `~/.metheus` and starts the daemon when needed. For local attachment it uses the configured loopback address and checks `GET /health` for `service` equal to `metheus-agent-daemon` and `instanceId` equal to the local `instance-id` before sending `Authorization: Bearer <settings-token>`.
- `GET /settings/web-search` returns effective provider status and `PUT /settings/web-search` saves the default and keys in SQLite. Tool calls use live settings. When there are no saved search keys, the daemon uses `BRAVE_API_KEY` and `TAVILY_API_KEY` from its environment. [Web Search Settings API](../../apps/agent-daemon/README.md#public-web-search)
- **Vault Credentials** use dedicated tables in `metheus.sqlite3`. Paired clients manage them in **Settings → Credential Vault** through the write-only Settings API, which returns metadata, public field values, and secret presence indicators. [Credential Vault Settings API](../../apps/agent-daemon/README.md#credential-vault)
- Pending **Credential Requests** persist form descriptors and proposed bindings in `metheus.sqlite3`. The daemon marks outstanding requests stale on startup. A saved capture writes the Vault Credential and its terminal Conversation event in one transaction. [Conversation Credential Requests](../../apps/agent-daemon/README.md#conversation-credential-requests)
- `cache/secrets/` holds temporary files for approved daemon-host `shell` calls. The daemon prepares this directory when host tools are enabled and sweeps crash leftovers on startup even if host tools have since been disabled.

## Configuration and Workspace

The **Agent Daemon** parses `config.toml` strictly at startup and applies defaults for omitted keys. Unknown keys fail with `daemon_config_invalid_toml`. For local attachment, the desktop reads only `listen_port` and ignores other keys so it can attach to a newer daemon that supports additional settings.

Use `workspace = "workspace"` for the default **Agent Workspace**. If the default `~/.metheus/workspace` already exists, it must canonicalize to the `workspace` directory under the canonical Daemon Home. An external **Agent Workspace** must be an existing absolute directory. Its canonical path and the canonical Daemon Home must be disjoint, including ancestry.

`host_tools_enabled` defaults to `false` in both desktop-managed and standalone launches. When enabled, daemon-host tools require authenticated requests and use **Bot** approval. [Tool and approval behavior](mcp-and-cross-device-execution.md)

`http_request_enabled` defaults to `true`. Set it to `false` and restart to disable bound HTTP dispatch independently of daemon-host tools. [Bound HTTP tools](../../apps/agent-daemon/README.md#bound-http-tools)

## Clean break and recovery

Installations from before this change require a fresh Daemon Home and a new desktop pairing. The Metheus desktop bundle and OS keychain service use `com.metheus.desktop`. Treat database snapshots as credentials. Back up `config.toml` if present, a consistent SQLite snapshot, `settings-token`, `instance-id`, and the **Agent Workspace**. Use SQLite backup or `VACUUM INTO` for a consistent database snapshot. A raw copy requires a stopped daemon and includes any matching SQLite sidecars present. `cache/`, `logs/`, and `daemon.lock` are disposable. [Offline backup and restore](../../apps/agent-daemon/README.md#offline-backup-and-restore)

[Architecture decision](../agents/adr/0021-simplify-daemon-home-and-startup.md) · [Superseded ADR 0019](../agents/adr/0019-use-one-root-per-daemon-instance.md)
