# Agent Daemon

Standalone Rust daemon running Metheus Bots, durable Conversation state, Scheduled Tasks, MCP connections, and the Credential Vault.

For a self-hosted Linux deployment, follow the [official container guide](../../deploy/agent-daemon/README.md) for private HTTPS, pairing, persistent storage and image replacement.

## Headless startup

Start the daemon from the repository root:

```sh
mise run daemon
```

On startup it acquires `~/.metheus/daemon.lock`, auto-initializes missing state in `~/.metheus` (`config.toml` optional, `metheus.sqlite3`, `settings-token`, `instance-id`, `workspace/`, `logs/`, `cache/`), and prints its `LISTENING` loopback readiness line on stdout.

Tests that spawn a standalone process isolate the Daemon Home with an absolute `HOME` (Unix) or `USERPROFILE` (Windows) path.

## Pairing and API contracts

- Pair a desktop client via the local pairing flow or HTTPS over a private tunnel (such as Tailscale Serve).
- Wire types and error codes are defined in [crates/protocol/src/lib.rs](../../crates/protocol/src/lib.rs) and exported to TypeScript via `mise run gen-types`.
- HTTP routes and SSE streams are defined in [src/api.rs](src/api.rs).

## Checks

Run verification tasks from the repository root via [mise.toml](../../mise.toml):

```sh
mise run test-daemon-unit
mise run test-daemon-fast
mise run verify-pr
```
