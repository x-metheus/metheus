# Metheus Daemon Home and Startup

The **Agent Daemon** uses a single fixed **Daemon Home** on its host at `~/.metheus`. Desktop-managed and standalone launches share the same home directory, configuration, and locking contract. A remote desktop connects to the daemon over HTTPS through the paired device flow without touching local daemon files. Each host runs one **Agent Daemon** with one shared **Agent Workspace** for all its **Bots**.

## Daemon Home

Resolve the **Daemon Home** in binary entrypoints from the running account's home directory via Rust's `std::env::home_dir()` joined with `.metheus`, rejecting missing or relative home paths with `daemon_home_unavailable`:

| Platform | Default Daemon Home |
| --- | --- |
| Linux | `$HOME/.metheus` |
| macOS | `$HOME/.metheus` |
| Windows | `%USERPROFILE%\.metheus` |

No public `--instance-root` flag or `METHEUS_HOME` environment variable is exposed. Spawned-process tests isolate their **Daemon Home** across platforms by passing an explicit absolute temporary directory in `HOME` (Unix) or `USERPROFILE` (Windows); in-process library tests pass a temporary path directly to an internal path-accepting constructor without mutating process environment variables. The process working directory, binary installation path, and desktop client profile play no role in resolving the **Daemon Home**. Use a local filesystem that supports OS file locking and durable SQLite writes (not a network filesystem).

## Directory layout

Single files live flat at the root of `~/.metheus/`. Subdirectories exist only for multi-file trees:

```text
~/.metheus/
  config.toml          # optional operator startup settings (defaults apply when absent)
  metheus.sqlite3      # durable daemon state, settings, and API keys (0600 on Unix)
  settings-token       # persistent operator bearer token & webhook signing key (0600 on Unix)
  instance-id          # stable UUID text identifying this Daemon Home (0600 on Unix)
  daemon.lock          # single-instance startup and initialization lock
  workspace/           # default shared Agent Workspace
  cache/               # rebuildable data such as downloaded Recall model assets (on demand)
  logs/                # optional daemon file logs (on demand)
```

| Path | Owner and contents |
| --- | --- |
| `config.toml` | Optional operator-owned startup settings (`listen_port`, `workspace`, `host_tools_enabled`, `mcp_read_tools`, `mcp_oauth`). Read once at startup; defaults apply when the file is absent or omits fields. |
| `metheus.sqlite3` | Daemon-owned durable state: **Bots**, **Conversations**, attachments, work, **Scheduled Tasks**, pairing records, **Provider Configurations**, **MCP Connections**, **Bot Approval Rules**, and Web Search provider settings and API keys. Pre-created and maintained at `0600` on Unix so SQLite journal/WAL siblings inherit `0600`. |
| `settings-token` | Persistent 32-byte random operator Bearer token (`0600` on Unix). Authorizes operator HTTP routes, guards loopback requests against browser CSRF/DNS rebinding, and derives **Scheduled Task** webhook signing keys. |
| `instance-id` | Plain-text UUID (`0600` on Unix) generated on first startup so the local desktop client can detect when `~/.metheus` was wiped and recreated. |
| `daemon.lock` | OS advisory lock file opened read+write and locked with `std::fs::File::try_lock()` for the lifetime of the running daemon. |
| `workspace/` | Default **Agent Workspace**, shared by all **Bots** on the host. |
| `cache/` | Rebuildable data such as downloaded model assets. Created on demand, independent of `config.toml`. |
| `logs/` | Optional daemon file logs. Created on demand, independent of `config.toml`. |

## Startup and auto-initialization

There is no separate `--init` command or completion-marker file. Starting the **Agent Daemon** performs idempotent initialization inside the startup lock:

1. Resolve `~/.metheus` via `std::env::home_dir()`, verify it is absolute, create it if missing, and enforce `0700` on Unix.
2. Open or create `~/.metheus/daemon.lock` with read+write access (required for Windows `LockFileEx`) and acquire a non-blocking exclusive OS lock (`File::try_lock()`). Exit immediately with `daemon_already_running` if another process holds the lock.
3. Inside the lock, atomically create any missing `settings-token` (`0600` on Unix) and `instance-id` (`0600` on Unix) using a temporary file, `sync_all`, and rename so interrupted first runs never leave truncated credential files. Validate existing files on read (failing with `settings_token_invalid` or `instance_id_invalid` instead of silently rotating) and tighten permissions to `0600` on Unix. Ensure `workspace/` exists (`0700` on Unix). Read `config.toml` if present; otherwise apply defaults (`listen_port = 8765`, `workspace = "workspace"`, `host_tools_enabled = false`).
4. Pre-create `metheus.sqlite3` at `0600` on Unix if missing (or tighten to `0600` if present), open and migrate it via the store, bind the loopback HTTP listener, and start serving.

Because the kernel releases `File::try_lock()` automatically when a process exits or is killed, crashes leave no stale lock state.

## Security and credentials

- **Filesystem permissions**: Enforce directory mode `0700` and sensitive file mode `0600` on Unix (`settings-token`, `instance-id`, `metheus.sqlite3`) on every startup. On Windows, rely on the default user-profile ACL without custom SDDL descriptors. Do not perform per-path symlink or reparse-point checks on managed files.
- **No co-located master key**: Provider, MCP, and Web Search credentials are stored directly in `metheus.sqlite3` under OS file permissions rather than encrypted with a sibling `master.key` file or checked against a SQLite `instance` HMAC table.
- **Local desktop attachment**: The desktop launcher resolves `~/.metheus`, starts the daemon directly when needed (without a separate `--init` step), checks `GET /health` on loopback for a matching `service` and `instanceId` before sending `Authorization: Bearer <settings-token>`, refuses non-loopback origins, and communicates over ordinary loopback HTTP requests without a `/health?challenge=` HMAC handshake or single-socket pinning.
- **Unified API key management**: Web Search providers (Brave, Tavily) store their configuration, default provider, and API keys in SQLite through the Settings API—matching **Provider Configurations**—with environment-variable fallback (`BRAVE_API_KEY`, `TAVILY_API_KEY`) and live updates without restarting. `config.toml` holds no Web Search settings or API key files.

## Configuration and Workspace

When `config.toml` exists, startup parses it strictly (`deny_unknown_fields`, rejecting retired keys such as `layout_version`, `[web_search]`, and `linear_staging_broker_origin` with `daemon_config_invalid_toml`) and applies defaults for omitted keys.

A relative `workspace` value must resolve to the default `workspace` directory inside `~/.metheus` (no `..` components or outside-home relative escapes). An external **Agent Workspace** must be an absolute path to an existing directory; after canonicalizing both `~/.metheus` and the external workspace, neither path may be a prefix of the other (`!workspace.starts_with(&home) && !home.starts_with(&workspace)`), ensuring host file tools cannot traverse into daemon state or `settings-token`.

`host_tools_enabled` defaults to `false` in both desktop-managed and standalone launches. When enabled, daemon-host tools require authenticated requests and use **Bot** approval. [Tool and approval behavior](mcp-and-cross-device-execution.md)

## Clean break and recovery

This layout is a clean break from the previous multi-root, explicit `--init`, and `master.key`-encrypted layout, with no automatic migration. Because `metheus.sqlite3` now holds provider, MCP, and Web Search credentials directly, treat database snapshots as sensitive material. To back up a **Daemon Home**, copy `config.toml` (if present), a consistent SQLite snapshot (via SQLite backup/`VACUUM INTO` or while stopped including `-wal`/`-shm` sidecars), `settings-token`, `instance-id`, and the **Agent Workspace**. `cache/`, `logs/`, and `daemon.lock` are disposable.

[Architecture decision](../agents/adr/0021-simplify-daemon-home-and-startup.md) · [Superseded ADR 0019](../agents/adr/0019-use-one-root-per-daemon-instance.md)
