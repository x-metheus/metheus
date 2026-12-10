# Simplify Daemon Home and startup initialization

## Status

Accepted. Supersedes [ADR 0019](0019-use-one-root-per-daemon-instance.md). [ADR 0031](0031-shared-crate-responsibilities.md) refines the responsibilities of `metheus-daemon-instance`.

## Decision

Use a single fixed **Daemon Home** at `~/.metheus` per host, resolved from Rust's `std::env::home_dir()` (requiring an absolute path) in binary entrypoints while keeping an internal path-accepting constructor for in-process test fixtures. Remove public `--instance-root` and `METHEUS_HOME` overrides and multi-instance management. Replace the explicit `--init` phase with idempotent auto-initialization on daemon startup inside an OS file lock (`~/.metheus/daemon.lock`, opened read+write and locked via `std::fs::File::try_lock()`), which prevents accidental duplicate processes and concurrent first-run races without stale-PID cleanup.

Flatten single files directly under `~/.metheus/`—optional `config.toml` (defaults apply when absent, with `layout_version` removed), `metheus.sqlite3`, `settings-token`, `instance-id`, and `daemon.lock`—keeping subdirectories only for multi-file trees (`workspace/`, and on-demand `cache/` and `logs/` independent of `config.toml`). Rely on OS user-directory permissions with Unix `0700` on `~/.metheus` and managed subdirectories and `0600` on `settings-token`, `instance-id`, and `metheus.sqlite3` (pre-created and tightened on startup so SQLite journal/WAL siblings inherit `0600`), rather than custom Windows SDDL ACLs or per-path symlink and reparse-point checks.

Remove the co-located `master.key` static encryption layer and SQLite `instance` HMAC pre-check; store provider, MCP, and Web Search credentials directly in `metheus.sqlite3` under OS file permissions, moving Web Search configuration and API keys out of `config.toml` and separate key files to match Model Provider settings (with environment-variable fallback and runtime reload). Keep `~/.metheus/settings-token` (`0600`) for HTTP Bearer authentication and Scheduled Task webhook signing and `~/.metheus/instance-id` (`0600`) as a plain-text UUID for desktop reset detection, while removing the `/health?challenge=` HMAC handshake and desktop single-socket pinning.

## Consequences

- `crates/daemon-instance` drops its `rusqlite`, `ring`, `dirs`, `same-file`, and `windows-sys` dependencies, decoupling the desktop client from SQLite and reducing startup/initialization to a minimal flat-file contract.
- **Database backup sensitivity**: Because `master.key` is removed, `metheus.sqlite3` (and any `-wal`/`-shm` files) now contains provider, MCP, and Web Search credentials directly; any copied snapshot or backup must be protected as a secret rather than treated as encrypted-at-rest data.
- **Local loopback trust trade-off**: Without the `/health?challenge=` HMAC handshake and single-socket pinning, the desktop launcher verifies that `GET /health` on loopback returns the expected `service` and an `instanceId` matching the local `0600` `instance-id` file before sending `Authorization: Bearer <settings-token>` and refuses non-loopback origins. This targets single-user personal hosts; on a shared multi-user host, another local OS user who observes `instanceId` from `/health` while the daemon runs and later squats the loopback port after the daemon exits could still intercept `settings-token`.
- **Service-account deployments out of scope**: Headless multi-instance or system-service provisioning without a usable per-account home directory (such as `/var/lib/metheus/<name>` under ADR 0019) is no longer supported by this personal-host layout.
- Automated spawned-process tests isolate their **Daemon Home** cross-platform via absolute `HOME` / `USERPROFILE` values, while in-process unit and HTTP/launcher tests construct the home directly with a temporary directory path without mutating process-global environment variables.
- This is a clean break from [ADR 0019](0019-use-one-root-per-daemon-instance.md) with no automatic migration from the previous nested layout or encrypted SQLite credentials; [daemon-directory-layout.md](../../specs/daemon-directory-layout.md), operator/developer docs, and the implementation should be updated to match.
