# Agent Daemon

Standalone Rust daemon running Metheus Bots, durable Conversation state, Scheduled Tasks, MCP connections, and the Credential Vault.

For a self-hosted Linux deployment, follow the [deployment guide](../../deploy/agent-daemon/README.md) for private HTTPS, pairing, persistent storage and image replacement.

## Headless startup

Start the daemon from the repository root:

```sh
mise run daemon
```

On startup it acquires `~/.metheus/daemon.lock`, auto-initializes missing state in `~/.metheus` (`config.toml` optional, `metheus.sqlite3`, `settings-token`, `instance-id`, `workspace/`, `logs/`, `cache/`), and prints its `LISTENING` loopback readiness line on stdout.

Command-line options override environment variables for one launch. Unspecified settings retain their Daemon Home values. Startup leaves `config.toml` unchanged.

| Option | Environment variable | Effect |
| --- | --- | --- |
| `--listen-port PORT` | `METHEUS_LISTEN_PORT` | Listen on `127.0.0.1` only. Port `0` selects an available port. Set the actual port in this variable when running `pair-device` separately. |
| `--no-self-update` | `METHEUS_NO_SELF_UPDATE` | Disable update checks and omit the local install route. Paired devices can still read update status. |
| `--vault-key-file PATH` | `METHEUS_VAULT_KEY_FILE` | Select an external Vault key by absolute path or a literal `$CREDENTIALS_DIRECTORY/filename`. |
| `--host-tools` | `METHEUS_HOST_TOOLS` | Enable host shell and file tools. |
| `--bot-screen-executor PATH` | `METHEUS_BOT_SCREEN_EXECUTOR` | Launch the optional Bot Screen executable directly. A missing or exited executor reports `temporarily_unavailable` until daemon restart. |
| `--workspace PATH` | `METHEUS_WORKSPACE` | Select `workspace` or an existing absolute directory disjoint from Daemon Home. This setting alone leaves host tools unchanged. |

The [Bot Screen v1 protocol](../../crates/bot-screen-protocol/src/lib.rs) uses one bounded JSON record per line. On Unix, stdin and stdout are duplicates of the same inherited socketpair endpoint. The executable reads requests from stdin, writes correlated replies to stdout, and cleans up on EOF. Redirect the standard streams of its subprocesses so they cannot retain this channel. The daemon passes the resolved `METHEUS_DAEMON_HOME` and `METHEUS_WORKSPACE` paths. A probe must never start a desktop.

Boolean environment variables accept `true` or `false`. Duplicate flags and malformed values fail startup. The HTTPS options `--https-listen IP:PORT`, `--tls-cert PATH` and optional `--tls-key PATH` correspond to `METHEUS_HTTPS_LISTEN`, `METHEUS_TLS_CERT` and `METHEUS_TLS_KEY`. This build validates these options and refuses startup if HTTPS is requested pending native TLS support.

On Unix, `SIGTERM` and `SIGINT` start the same five-second drain as managed shutdown. The daemon closes event streams, finishes admitted writes, checkpoints SQLite and releases the Daemon Home lock on exit.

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
