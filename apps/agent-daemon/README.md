# Agent Daemon

Standalone Rust daemon running Metheus Bots, durable Conversation state, Scheduled Tasks, MCP connections, and the Credential Vault.

For a self-hosted Linux deployment, follow the [deployment guide](../../deploy/agent-daemon/README.md) for private HTTP, optional TLS, pairing, persistent storage and image replacement.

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
| `--host-tools=true` or `--host-tools=false` | `METHEUS_HOST_TOOLS` | Host file and shell tools are on by default. Bare `--host-tools` means `true`. |
| `--bot-screen-executor PATH` | `METHEUS_BOT_SCREEN_EXECUTOR` | Launch the optional Bot Screen executable directly. A missing or exited executor reports `temporarily_unavailable` until daemon restart. |
| `--workspace PATH` | `METHEUS_WORKSPACE` | Select `workspace` or an existing absolute directory disjoint from Daemon Home. This setting alone leaves host tools unchanged. |

To disable the host target, pass `--host-tools=false`, set `METHEUS_HOST_TOOLS=false`, or set `host_tools_enabled = false` in `~/.metheus/config.toml`. The flag takes precedence over the environment variable, which takes precedence over the config file. Shell commands run with the daemon account’s permissions and can access files outside the Agent Workspace.

The [Bot Screen v1 protocol](../../crates/bot-screen-protocol/src/lib.rs) uses one bounded JSON record per line. On Unix, stdin and stdout are duplicates of the same inherited socketpair endpoint. The executable reads requests from stdin, writes correlated replies to stdout, and cleans up on EOF. Redirect the standard streams of its subprocesses so they cannot retain this channel. The daemon passes the resolved `METHEUS_DAEMON_HOME` and `METHEUS_WORKSPACE` paths. A probe must never start a desktop.

Each Bot can open its own Bot Screen concurrently. Opening one screen never evicts another. The executor reclaims unpinned screens after 900 idle seconds by default. Set `METHEUS_BOT_SCREEN_IDLE_SECONDS` to change that interval. A close request for a pinned screen returns `pinned`, overlapping stop or resume requests return `transition_in_progress`, and a full request queue on one screen returns `queue_full` without blocking other Bots.

Boolean environment variables accept `true` or `false`. Duplicate flags and malformed values fail startup.

`--remote-listen IP:PORT` (`METHEUS_REMOTE_LISTEN`) adds a paired-device listener without administrative routes. For example, `metheus-agent-daemon --remote-listen 10.0.0.5:8766` serves plain HTTP. Both ends of each TCP connection must use loopback, RFC 1918, `100.64.0.0/10`, link-local or IPv6 unique local addresses. Use HTTP only on a trusted network. Observers can read and reuse device tokens. Vault credential delivery to a Target Device shell requires HTTPS.

To enable HTTPS, add `--tls-cert PATH` (`METHEUS_TLS_CERT`) and optionally `--tls-key PATH` (`METHEUS_TLS_KEY`). Supply the PEM certificate chain (leaf first) and matching unencrypted private key in that file, or supply the key separately with `--tls-key`. Restrict key access to the daemon user. Clients must trust the certificate and connect using a name or IP it covers. The listener supports HTTP/1.1 over TLS 1.2 and 1.3. Invalid key material or a bind failure stops startup before either listener serves requests.

On Unix, `SIGTERM` and `SIGINT` start the same five-second drain as managed shutdown. The daemon closes event streams, finishes admitted writes, checkpoints SQLite and releases the Daemon Home lock on exit.

Tests that spawn a standalone process isolate the Daemon Home with an absolute `HOME` (Unix) or `USERPROFILE` (Windows) path.

## Pairing and API contracts

- Pair a desktop client via the local pairing flow or the remote HTTP or HTTPS listener. Keep the loopback HTTP listener private for administration.
- Wire types and error codes are defined in [crates/protocol/src/lib.rs](../../crates/protocol/src/lib.rs) and exported to TypeScript via `mise run gen-types`.
- HTTP routes and SSE streams are defined in [src/api.rs](src/api.rs).

### Library visual transcription

Paired clients use `/bots/{bot}/library/{document}/transcription` for private image and PDF items with the `transcribe` action. The [wire types](../../crates/protocol/src/library.rs) use one-based physical pages.

- `GET` returns `TranscriptionStatus` with the document revision, total page count, published pages across models and active request IDs. Use it after reconnecting.
- `POST` to `/plan` under this path takes `TranscriptionRequest` and returns a `TranscriptionPlan` without contacting the provider. Use `first` for the first three pages, `current` with a page number for preview, `pages` with an array for a range, or `whole` for an explicitly selected whole file. A selection must fit one approval of at most 20 pages.
- `POST` to the base path with that request asks for fresh manual approval through the same Conversation flow as `library_transcribe`. Keep the request open while the user responds. The approval event carries the authoritative plan. The existing approval endpoint accepts the decision. Only approval of that exact request allows dispatch. Success returns `TranscriptionStatus`.
- `DELETE` at `/{request}` under this path cancels the approval or running operation. A disconnect can also interrupt work. After an interruption or HTTP 409, refresh status and plan before requesting approval again. Previously attempted pages without a result may already have incurred charges.

The Daemon dispatches one page at a time in batches of up to five. `METHEUS_VLM_DOCUMENT_PAGES` bounds distinct pages per document (default 100). `METHEUS_VLM_DOCUMENT_TOKENS` sets a cumulative token ceiling (default 1,100,000 times the page limit). A request can lower its own ceiling with `max_tokens`. Each dispatch reserves the model's full input capacity plus the enforced output cap of up to 4,096 tokens. These conservative reservations include failed attempts and survive restart and model changes. They are not estimates of actual billing. Unknown models or models without verified image support and token limits are unavailable.

## Checks

Run verification tasks from the repository root via [mise.toml](../../mise.toml):

```sh
mise run test-daemon-unit
mise run test-daemon-fast
mise run verify-pr
```
