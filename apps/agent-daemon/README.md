# Agent Daemon

The standalone Metheus Daemon hosts one Rig 0.47.1 root Agent per Bot Conversation. The Bot ID also identifies its single Conversation. The HTTP listener binds to IPv4 loopback. Use one daemon per instance root and a distinct listener port for each running instance.

## Headless startup

Extract the standalone archive and keep the `recall-model` directory beside the executable. Run `metheus-agent-daemon --init` once to create a fresh instance for the process account. Then run `metheus-agent-daemon` to start it. The executable is `metheus-agent-daemon.exe` on Windows. From a source checkout with Rust 1.97.1, run `cargo run --locked -p metheus-agent-daemon -- --init` and `cargo run --locked -p metheus-agent-daemon` from the repository root.

| Platform | Default instance root |
| --- | --- |
| Linux | `$XDG_DATA_HOME/metheus/daemon/default`, with `$HOME/.local/share` as the fallback data base |
| macOS | `~/Library/Application Support/Metheus/Daemon/default` |
| Windows | `Metheus\Daemon\default` under the Local AppData Known Folder |

For a service account or a second instance, pass the same absolute `--instance-root` to initialization and every start. For example, provision `/var/lib/metheus/research` for the service account and run these commands as that account.

```sh
metheus-agent-daemon --init --instance-root /var/lib/metheus/research
metheus-agent-daemon --instance-root /var/lib/metheus/research
```

Initialization requires an empty root. It creates `config.toml`, `data/metheus.sqlite3`, `secrets/instance-id`, `secrets/settings-token`, and `workspace/`. The daemon initializes the SQLite schema when it starts. SQLite stores Provider Configuration and MCP Connection credentials directly, so restrict access to the database, its SQLite sidecar files, and backups. The `instance-id` file holds the UUID reported by `GET /health`. Startup fails with `instance_id_invalid` if that file is missing or corrupt. Rotate the operator token independently by replacing its file and restarting. Start with a fresh root when upgrading from a release that encrypted credentials with a separate key file.

Edit `config.toml` while the daemon is stopped. Changes apply on restart. The default configuration is shown below.

```toml
layout_version = 1
listen_port = 8765
workspace = "workspace"
host_tools_enabled = false
```

The daemon prints its loopback address when ready. Use `listen_port = 0` to get an available port for standalone tests. Desktop launch and attach require a fixed port. Use `--file-logs` to write optional logs to `logs/agent-daemon.log`. Rebuildable Recall downloads use `cache/`. With an empty provider configuration, an authenticated desktop can create Bots and read Conversations. Sending a message requires an active provider.

### Replace a stopped instance

Stop the old daemon and disable any service restart before moving its root aside or removing it. Initialize an empty root and start the daemon with that root. The replacement starts with a fresh instance ID, operator token, and empty application state. Configure Providers and pair the desktop again. Keep any retained old state and credentials protected. Existing data, config, and pairing are outside this release's migration scope. An external Workspace remains under the operator's control.

## Offline backup and restore

Use this procedure for an initialized instance with `secrets/instance-id`. It preserves the instance ID, Conversations, Settings, device pairing, and Scheduled Tasks as of the snapshot. Use a Daemon build that supports this layout at the destination. The shell examples use a POSIX shell, the `sqlite3` CLI, and OpenSSL for optional token rotation. On Windows, use the same file layout and SQLite `.backup` operation, with filesystem ACLs that grant the Daemon account access to the restored files and restrict access to the credentials.

### Snapshot the stopped instance

1. Record the source's instance ID from `GET /health` and a known Bot ID and message from `GET /bots/{id}` or the desktop Conversation. If verifying a Scheduled Task, use a harmless one-time task whose deadline leaves time to complete the cutover. Let active Turns and Runs settle before stopping.
2. Disable automatic launch at the source. For a desktop-managed Daemon, turn off **Start the local daemon on launch** and quit the desktop. For a service, disable the service and any restart policy, timer, or other launcher. Stop the Daemon itself and confirm its process has exited and the source listener is down. Keep configuration and Workspace writers stopped for the duration of the copy.
3. Set `source_root` to the absolute Daemon Instance Root and `source_workspace` to the resolved absolute Workspace directory. For the default configuration, use `source_workspace="$source_root/workspace"`. If `config.toml` specifies an absolute `workspace`, use that external directory. Set `backup_root` to a new absolute path on encrypted, access-controlled backup storage, disjoint from both source paths. Run the copy as an account authorized to read those paths.

For a cutover, keep the source stopped from snapshot through activation. If you resume the source after taking a backup, account for any later writes and stop and disable the source again before activating that snapshot.

```sh
(
  set -eu
  umask 077
  : "${source_root:?}" "${source_workspace:?}" "${backup_root:?}"
  test -f "$source_root/config.toml"
  test -f "$source_root/data/metheus.sqlite3"
  source_workspace=$(cd "$source_workspace" && pwd -P)
  mkdir -m 700 "$backup_root"
  mkdir -m 700 "$backup_root/data" "$backup_root/secrets"
  cp "$source_root/config.toml" "$backup_root/config.toml"
  cd "$backup_root"
  sqlite3 -batch -bail -init /dev/null "$source_root/data/metheus.sqlite3" \
    '.backup data/metheus.sqlite3'
  test "$(sqlite3 -batch -bail -init /dev/null data/metheus.sqlite3 'PRAGMA quick_check;')" = ok
  chmod 600 data/metheus.sqlite3
  cp "$source_root/secrets/instance-id" secrets/instance-id
  chmod 600 secrets/instance-id
  cp "$source_root/secrets/settings-token" secrets/settings-token
  chmod 600 secrets/settings-token
  cp -RPp "$source_workspace" workspace
)
```

SQLite incorporates committed data that still resides in a WAL into the standalone snapshot. Leave any recovery files beside the source database so SQLite can perform recovery if needed. If a copy or check fails, retry into a new backup directory. The copied Workspace preserves symlinks as links. Include any data they reference outside the Workspace separately if you depend on it.

Keep `instance-id` with the database snapshot to preserve the daemon identity. Restrict access to the snapshot because it contains credentials. Keep the `settings-token` copy if the restored deployment should accept the existing operator credential. To rotate it at restore, you may omit the two `settings-token` lines from the snapshot procedure and generate a fresh token before starting the destination. Reinstall package assets with the Daemon. Handle `cache/`, optional `logs/`, and temporary files separately from the restore set.

### Stage the restore

Use a different absolute `restore_root` that does not yet exist. Keep its launcher disabled and run the restore as the destination Daemon account, with access to the protected backup. Copy the saved instance directly into place. `--init` generates a new instance ID and operator token for an empty root. The `data/daemon.lock` file is recreated empty for the new root.

```sh
(
  set -eu
  umask 077
  : "${backup_root:?}" "${restore_root:?}"
  mkdir -m 700 "$restore_root"
  mkdir -m 700 "$restore_root/data" "$restore_root/secrets"
  cp "$backup_root/config.toml" "$restore_root/config.toml"
  cp "$backup_root/data/metheus.sqlite3" "$restore_root/data/metheus.sqlite3"
  chmod 600 "$restore_root/data/metheus.sqlite3"
  cp "$backup_root/secrets/instance-id" "$restore_root/secrets/instance-id"
  chmod 600 "$restore_root/secrets/instance-id"
  if [ -f "$backup_root/secrets/settings-token" ]; then
    cp "$backup_root/secrets/settings-token" "$restore_root/secrets/settings-token"
    chmod 600 "$restore_root/secrets/settings-token"
  fi
  : > "$restore_root/data/daemon.lock"
  cp -RPp "$backup_root/workspace" "$restore_root/workspace"
)
```

Edit the destination `config.toml` offline. Set `workspace = "workspace"` to use the restored copy under the new root, even if the source Workspace was external. To keep it external, place the restored copy in a new directory disjoint from the destination root and set `workspace` to that absolute path. Review the listener port, host-tool setting, and ownership. The destination service needs any provider endpoint overrides or environment-only credentials supplied separately by the operator.

#### Rotate the operator token

Run this against the staged destination if you omitted the old token or want to replace it. Install the new token in operator clients that use it. Paired devices use their own credentials, which are stored in the instance database and on those devices.

```sh
(
  set -eu
  umask 077
  : "${restore_root:?}"
  token_tmp=$(mktemp "$restore_root/secrets/.settings-token.XXXXXX")
  trap 'rm -f "$token_tmp"' EXIT
  openssl rand -hex 32 > "$token_tmp"
  mv -f "$token_tmp" "$restore_root/secrets/settings-token"
)
```

### Activate the restored deployment

Before starting the destination, confirm on the source host that the process and listener are still down and that service, desktop, and manual launchers cannot restart the old deployment. For a filesystem safeguard, keep the old root offline at a new sibling path `retired_root` on the source host. Keep this retained copy protected and remove the old launch entry or root selection. The old root path now fails ordinary startup. Keep launchers disabled because they may initialize an empty path or be pointed at the retained copy.

```sh
(
  set -eu
  : "${source_root:?}" "${retired_root:?}"
  test ! -e "$retired_root"
  test ! -L "$retired_root"
  mv "$source_root" "$retired_root"
)
```

Start only the destination with `metheus-agent-daemon --instance-root "$restore_root"` or through the desktop launcher for that root. Confirm `GET /health` reports the recorded `instanceId`, open the known Conversation and check its Message History, and check `GET /settings` using the chosen operator token. Exercise a Provider Configuration using its saved credential, for example by sending a new Conversation message, to verify the Daemon can decrypt and use it. The status response alone reports only that a credential is stored.

For a scheduled verification, start the restored Daemon before the test task's deadline and check that the result appears exactly once in the restored Conversation. Check that the completed one-time plan is absent from `GET /bots/{id}/scheduled-tasks` and the old deployment stays down. The Daemon skips occurrences missed while offline. A per-root lock prevents concurrent access to one root. Keeping the old deployment offline prevents duplicate work from separate restored copies.

### Clear disposable data

With the restored Daemon stopped, remove its cache and optional file logs if you no longer need them. After starting it again, check the same instance ID and Conversation, including the Scheduled Task result.

```sh
(
  set -eu
  : "${restore_root:?}"
  cd "$restore_root"
  test -f config.toml
  rm -rf ./cache ./logs
)
```

To exercise these commands with disposable instances and loopback providers, run this check from the repository root.

```sh
cargo test --locked -p metheus-agent-daemon --test conversation \
  scheduled_tasks::backup_restore::offline_backup_restores_only_one_active_deployment \
  -- --ignored --exact
```

## Desktop connection

Desktop release packages include the daemon executable and verified Recall model. For source builds, place the executable beside the desktop binary, add it to the desktop process's `PATH`, or set `METHEUS_AGENT_DAEMON_BIN` to its absolute path. Both launch modes use the same instance root and `config.toml`. To use another root, start the desktop executable with `--instance-root <absolute-path>`.

Choose **Start or check local daemon** to initialize and start a fresh instance. Choose **Pair local daemon** after the desktop verifies the running daemon. A standalone daemon under the same selected root can be paired this way too. The desktop verifies a fresh challenge bound to that instance ID before attaching or requesting a pairing code. A previously paired local instance can start when Metheus opens. Use **Start the local daemon on launch** to control this preference. A launched daemon can keep working after the desktop closes.

To pair manually, enter the operator's pairing code and the selected local instance's `http://127.0.0.1` or `http://localhost` address with its configured port. Select the same instance root when starting the desktop and the standalone daemon. The desktop verifies the listener before submitting the code. For a remote instance, enter its HTTPS address and pairing code.

On the daemon host, set `instance_root` to the selected root and `base` to the loopback address printed by that Daemon at startup. Mint a code using the operator token from the same root.

```sh
: "${instance_root:?Set the selected Daemon Instance Root}" "${base:?Set the matching Daemon loopback URL}"
token_file="$instance_root/secrets/settings-token"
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

## Live smoke for both protocols

Start the daemon as above with the official endpoints or authorized gateway overrides. In a second terminal, set `instance_root` and `base` for that instance as described under [Desktop connection](#desktop-connection). Use `curl`, `jq`, and Python 3. The helper prompts for provider keys without echo and sends them directly to loopback. The model names below can be replaced with IDs enabled for your account.

```sh
: "${instance_root:?Set the selected Daemon Instance Root}" "${base:?Set the matching Daemon loopback URL}"
token_file="$instance_root/secrets/settings-token"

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
operator_header | curl -fsS "$base/bots/$bot" -H @- | jq .
```

Expect ordered `delta` events followed by `committed` for both replies. The follow-up should answer `amber`. Restart the daemon with the same database and key files and use the same Bot ID to read its Conversation. Send another follow-up to exercise the restored Anthropic selection. Run `select_provider openai gpt-4.1-mini` to switch back using the stored OpenAI key, or add `replace` to rotate it before the next Turn.

## HTTP behavior

| Request | Response |
| --- | --- |
| `GET /bots` | `200` with the daemon's Bot profiles in stable name order |
| `POST /bots` with `{"name":"Lumen"}` | `201` with the new Bot profile and `duties: null` |
| `GET /bots/{id}` | `200` with `bot` and `messages`, oldest first |
| `PATCH /bots/{id}` with `{"name":"Prism"}` | `200` with the renamed Bot profile |
| `DELETE /bots/{id}` | `204` after deletion, `404 bot_not_found` for an unknown Bot |
| `POST /bots/{id}/messages` with `{"text":"Hello"}` | `200` with a `text/event-stream` reply |
| `GET /bots/{id}/events` | `200` with ordered replay followed by live Conversation events |
| `GET /conversations/events` | `200` with committed Message History replay and live messages for all Bots |
| `POST /bots/{id}/work/{messageId}/retry` | `202` queues the original interrupted input, `409` for other work states |
| `GET /bots/{id}/attachments/{attachmentId}` | `200` with the stored bytes and media type |
| `GET /recall/status` | `200` with independent Recall model availability |

A Bot profile has `id`, `name`, and `duties`. Creating a Bot requires a nonempty name. Rename updates the name on the existing profile. The same ID opens the original Conversation before and after a restart.

Deleting a Bot stops its Rig work and closes its Conversation and reply streams. The daemon removes its Message History, events, work records, Observational Memory, Recall entries, and attachments with no remaining Conversation references. Shared UserMemory values and forgetting state survive. UserMemory inspection returns `source: null` if the original message was deleted.

Set duties by sending an explicit standing instruction such as “Your ongoing job is to classify new color samples by their shade.” Send a later message to revise those duties. Use a model that supports tool calls. The Agent uses the latest user-authored message text as evidence. The daemon saves the proposed duties and the completed reply in the same transaction, then supplies the saved duties to the model on later Turns.

A successful message POST commits the user message before starting the model call. Each `delta` contains a JSON string. The terminal `committed` event contains the same `{id, role, text}` message returned by `GET` and is sent after the SQLite commit. A failed Turn ends with an `error` event containing `code` and `message`. Any deltas from that Turn are provisional. The committed user message remains in the Conversation.

A Bot accepts new messages while a Turn is running. Rig delivers them through the Inbox at the next model call. A POST stream starts receiving deltas when its input is delivered and closes after that Turn's `committed` or `error` event. When Rig delivers multiple inputs to the same Turn, their POST streams receive the same committed reply ID. A disconnect leaves the Turn running.

Read `/bots/{id}/events` to subscribe to the entire Conversation, including detached replies after the POST streams close. Save the last processed SSE `id` and pass it as `Last-Event-ID` on reconnect. IDs are increasing and remain stable across restart. The daemon replays later events for that Bot and then follows live updates on the same connection. Reply events use the same IDs on the POST and Conversation streams. Use `GET /bots/{id}` to load the complete committed Message History.

A paired desktop starts Conversation Sync with `GET /conversations/events` as soon as it connects. Each `message` frame carries `{botId, message}` for a committed user or assistant message, including attachment metadata when present. The SSE ID equals the committed message ID. On reconnect, pass the last processed ID from this stream as `Last-Event-ID`. The daemon replays existing messages in commit order, sends an unnumbered `caught_up` frame, and then delivers live messages on the same stream.

The Conversation stream also emits `work` events with `messageId` and `status`. A request can be `queued`, `running`, `waiting` for a delegated report, `completed`, `failed`, or `interrupted`. On restart, the daemon resumes queued inputs with the current model and credential. If configuration is missing, queued work reports `reason: "provider_unconfigured"` and resumes when Settings are saved.

`tool` events contain a stable `id`, the tool `name`, and a sanitized `status`. Each `running` event is followed by `completed`, `failed`, `cancelled`, or, after restart, `interrupted`. Tool arguments and results stay out of the feed.

Previously running or delegated work becomes `interrupted`. Its original message and any committed replies are available in Message History. Choose **Retry interrupted work** in the desktop Conversation to reuse the original message and attachments with current Settings. Interrupted instructions stay out of restored model input until that retry. Interrupted Rig tool calls and Subagents are discarded on restart.

### Scheduled Task webhooks

Ask the Bot in chat to create or edit a Scheduled Task with an incoming webhook Trigger. Open **Webhook setup** for the task in the Scheduled Tasks drawer to see its POST URL and bearer credential. The setup endpoint `GET /bots/{bot}/scheduled-tasks/{task}/webhook` returns `{path, token}` and requires the usual paired-device or operator authorization.

Send `POST /webhooks/{bot}/{task}` with `Authorization: Bearer <webhook-token>` and `Content-Type: application/json`. The body can contain up to 16 KiB of JSON. The credential grants access to that Trigger. Use the Daemon's loopback address for a local sender or an HTTPS proxy reachable by a remote sender. Configure the proxy to preserve the authorization header and keep it out of logs.

A successful `202` means the daemon processed the event. It skips overlap and discards events whose registration changed before admission. An authenticated delivery for a disabled task returns `204`. The webhook token stays valid across enablement changes and normal restarts. Deleting the Trigger invalidates its token, and rotating the operator token invalidates all webhook tokens.

The task's existing permissions and reporting policy apply. A webhook starts the saved Precheck or Action, and the Action can use the JSON as evidence. Send only data the Bot needs for the task.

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

The Agent Daemon builds each Bot's historical context from the same SQLite view of its active observations and remaining eligible Message History. A historical source is represented once by raw text or by an observation that covers it. Rig supplies the active Turn, including current attachments and paired tool calls and results. Published reports hand off by their committed message ID. `GET /bots/{id}` and Recall retain access to the original messages.

The Observer uses the selected chat connection to prepare observations for settled committed text. System instructions, live tool payloads, retry records, and attachment bytes stay outside the Observer transcript. Tool outcomes in committed replies and reports can be observed. Successful Subagent reports to the Bot are saved as attributed history for Memory while Rig retains their live delivery identity. Superseded report text is masked in model history. Queued, running, waiting, and interrupted work remain outside observation coverage. Later settled ranges can be observed while a gap remains. An explicitly retried source returns through its live delivery and becomes observable when it settles. An upgrade imports the existing rolling summary as the first active observation with its saved coverage. Recall still has the original historical evidence.

A prepared observation becomes active when it can replace its raw sources in a model request. The Reflector condenses older active ranges and preserves newer records. Failure retains the previous active observations and uncovered originals. The daemon reserves output space using the selected model's limits and an 8,192-token fallback window for unknown aliases. Catch-up pauses only the affected request. If the full request still cannot fit by the deadline, the daemon returns `incomplete_context` before dispatch to the main model. Explicit whole-Turn retry is available when the refusal occurred before tool execution.

The [rolling-summary baseline](../../docs/observational-memory-baseline.md) and [verification guide](observational-memory-verification.md) describe scripted replay, live evaluation, and threshold tuning.

## Public Web search

The `web_search` tool is available to Bots at startup. Configure Brave, Tavily, or both with `PUT /settings/web-search` using an operator or paired-device Bearer token. The daemon stores the configuration in SQLite and reads it on each tool call, so key rotations and default changes take effect during an active Turn.

```json
{
  "defaultProvider": "brave",
  "braveApiKey": "<Brave API key>",
  "tavilyApiKey": "<Tavily API key>"
}
```

Omit a key field to keep its saved value, send `null` or an empty string to remove it, or send a new printable ASCII key to replace it. `defaultProvider` can name a provider with a saved key after the update. With no explicit selection, the daemon keeps the current saved default while its key exists and otherwise chooses the remaining provider. If both keys are saved at once with no prior default, Brave is selected.

`GET /settings/web-search` and successful updates return the effective `defaultProvider` and `source`, plus `hasApiKey` and `source` for each provider under `brave` and `tavily`. A source is `saved`, `environment`, or `null` when unavailable. When the database has no saved search keys, the daemon uses `BRAVE_API_KEY` and `TAVILY_API_KEY` from its environment, with Brave as the default if both are set. Remove any old `[web_search]` section from `config.toml` before starting this version and supply those keys through the Settings API or the environment. [Brave Search API](https://api-dashboard.search.brave.com/api-reference/web/search/get) · [Tavily Search API](https://docs.tavily.com/documentation/api-reference/endpoint/search)

Ask a Bot with a tool-capable model to search the public Web and cite its sources. Name a provider in Chat to select it, or let the tool use the current default. Each call returns up to five ranked results with source URLs and available snippets.

The daemon sends the selected search provider the query after **Automatic review** under **Settings → Bot → Permissions**, including when the host-tool mode is **Run all**. A clear no-match decision allows the verified read. Matching **Always ask** rules, conflicting rules, and inconclusive reviews ask for approval in the originating Conversation. The approval shows the query and selected provider.

## Daemon-host tools

Set `host_tools_enabled = true` in `config.toml` and restart to enable `read`, `edit`, `write`, and `shell` on the daemon host. All Bots share the instance's Workspace. Use `workspace = "workspace"` for the default directory, or specify an existing absolute directory disjoint from the instance root. Every Bot, Conversation, attachment, and message request requires an operator or paired-device `Authorization: Bearer <token>` header. The daemon returns `401 conversation_unauthorized` before admitting unauthorized work.

Describe the file or directory in Chat. **Settings → Bot → Permissions** saves the approval mode and the **Always ask** and **Allow without asking** rules for this Daemon. New instances use **Automatic review**. A separate request to the configured model checks each proposed call against the user's request and the saved rules. An unmatched `read` can proceed. Other unmatched calls, conflicting rules, and inconclusive reviews ask for approval in the originating Conversation. Any paired client can answer once, and the decision and reason appear in Conversation activity. **Run all** lets authenticated Daemon-host calls proceed under the same Workspace and OS checks.

`read` returns UTF-8 text or a supported PNG, JPEG, GIF, or WebP image. Images are sent to the selected model when its provider and model support image input. `edit` applies the requested replacements together. `write` creates a file or replaces a text version observed by the calling Agent during the current daemon run. If the file changes after observation, read it again before replacing it. File tools resolve paths within the configured workspace.

`shell` starts in the configured directory or a `cwd` within it. It uses `sh` on Linux and macOS and Windows PowerShell on Windows. It returns stdout and stderr with an exit status or a timeout when `timeout_secs` is reached. Commands run with the permissions of the daemon account. The starting directory limits where a command launches. Commands can access anything the daemon account can access. On Windows a timeout stops PowerShell itself, and a subprocess may continue.

Run `cargo test --locked -j 3 --test conversation host_tools` from `apps/agent-daemon` on each supported host. The tests use a disposable workspace and scripted loopback providers.

## Connect Apps

Use **Settings → Connect Apps** to add a Custom MCP with a Streamable HTTP endpoint reachable from the Agent Daemon. If the endpoint requires a bearer token, enter it in Settings. The Daemon saves it in SQLite under the same filesystem permissions as provider credentials. A different endpoint or account requires its own authorization. Open the app detail to discover tools and choose one permission mode for the app. All Bots on the instance can use the connection. In Chat, name the app and, if applicable, its account.

Connect Apps shows the official catalog with links to each provider’s MCP documentation. Official OAuth connections remain unavailable by default pending approved real-account validation for each provider and callback path. Use a Custom MCP to configure an active connection.

MCP apps start in **Automatic review**. The Daemon checks **Always ask** and **Allow without asking** rules and whether the current request authorizes the proposed MCP call. This review applies even when **Run all** is selected for Daemon-host tools. To classify a tool as a verified read for retry handling, review what the tool does and record its endpoint, name, and exact input schema in the Daemon's `config.toml`. Restart the Daemon to load the definition.

```toml
[[mcp_read_tools]]
endpoint = "http://127.0.0.1:9000/mcp"
name = "find_item"
input_schema = '{"type":"object","properties":{"item":{"type":"string"}},"required":["item"]}'
```

When no saved rule matches, automatic review allows an MCP call that clearly fits the request, including an explicitly requested write. A call beyond the request or with unclear effects requires manual approval. A call that requires approval appears in the originating Conversation. Any paired device can respond once. If a write or unclassified call loses its response, check the reported outcome in Conversation activity before confirming a retry. The retry uses the original connection and its current permissions.

### Official MCP OAuth validation settings

Approved validation deployments can specify client registration in the Daemon Instance Root’s `config.toml`. The `mcp_oauth.apps` table is keyed by the catalog’s `serviceId`. Configure only the services under validation, then restart the Daemon. Include the provider-issued account ID and any applicable workspace ID in validation before enabling a connection path. [Phase-one validation](https://github.com/x-metheus/metheus/issues/67)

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

Results and permission errors appear in the originating Conversation and identify the execution device. If the target is offline or revoked, the operation ends there. After a disconnect, the Conversation reports the interruption or an unknown result if execution may have started. Once the original target reconnects, choose **Retry** in Conversation activity from any desktop paired to the same Daemon. For example, confirm the retry on Windows, then choose **Allow once** on Mac mini. Only the original target receives the saved operation and can approve it. If the original target is unavailable, the retry returns a conflict and the offer stays in the Conversation.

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

Inspection returns current values only. Available sources include the originating Bot ID and name, committed message ID, and verbatim evidence. The source is `null` when its original message is unavailable. A Bot's normal Conversation reads continue to return the original text.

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

`GET /bots/{id}` returns an `attachments` array on each message with attachment records. Each record has `id`, `name`, `mediaType`, and `available`. Download available content from the attachment GET route. Both download and reference reuse require an existing association in the target Bot's Conversation on the connected daemon. Unknown IDs and IDs from another Bot return `404 attachment_not_found`. A malformed POST reference returns `422 invalid_message`. A rejected reference leaves the submission uncommitted.

An admitted message with an unusable attachment emits an `attachment_warning` SSE event with `attachmentId`, `code`, and `message` before reply deltas. Missing, invalid, or over-limit content gives `attachment_unavailable`. An unsupported MIME type gives `attachment_format_unsupported`. These records are visible in the Conversation with `available: false`, and their content GET returns `410 attachment_unavailable`. A valid image for a text-only selected model gives `attachment_model_unsupported` and remains downloadable. The Agent can still use the message text and any usable attachments.

OpenAI Chat Completions and Anthropic Messages accept text attachments as text parts. For image support, the daemon uses the pinned Rig catalog for known models, including `openai/gpt-4.1-mini` and `anthropic/claude-haiku-4-5`. For unlisted gateway aliases it uses Rig's provider wire capability rule. Select an alias the gateway documents as vision-capable. Provider failures appear as `turn_failed` and the committed message stays in the Conversation. [Rig model catalog](https://docs.rs/rig-core/0.47.1/rig_core/catalog/) · [OpenAI vision guide](https://developers.openai.com/api/docs/guides/images-vision/) · [Anthropic vision guide](https://platform.claude.com/docs/en/build-with-claude/vision)

### Live attachment smoke

Use a disposable daemon database, an authorized credential, and a vision-capable model that supports streaming on the selected endpoint. For an authorized Chat Completions gateway, set `OPENAI_BASE_URL` to its API root and select its vision-capable model ID in Settings or through `METHEUS_AGENT_MODEL`. Start a fresh Bot as in the smoke test above. Put a neutral text sample that says `Calibration sample: cobalt.` in `sample.txt` and prepare a static red PNG named `pixel.png` within the stated limits. Run this with `curl` and `jq`.

```sh
jq -n --rawfile note sample.txt --arg image "$(base64 -w0 pixel.png)" '{
  text: "Which calibration sample does the text name, and what color is the PNG?",
  attachments: [
    {type:"inline",name:"sample.txt",mediaType:"text/plain",content:$note},
    {type:"inline",name:"pixel.png",mediaType:"image/png",content:$image}
  ]
}' | curl -fsSN "$base/bots/$bot/messages" -H 'Content-Type: application/json' --data-binary @-
```

Expect a committed reply identifying cobalt and red and a Conversation with both attachment IDs on the submitted message.

## Recall

An Agent using a tool-capable chat model can call `recall` with a query. Recall searches committed user and assistant text from the calling Bot before the first user message delivered to its current Turn. A report-only Turn searches the committed history at lookup. Recall returns up to five historical matches with `bot_id`, `message_id`, `role`, verbatim `text`, and the half-open UTF-8 range `[start_byte, end_byte)` in the original message. `message_id` is the global committed order and resolves against `GET /bots/{id}`. Each tool result labels its messages as `historical`. Recall evidence has no authority to update UserMemory or establish a current preference.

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
recall_manifest="$PWD/recall-model.sha256"
(cd "$recall_dir" && sha256sum -c "$recall_manifest")
```

The daemon first uses `METHEUS_AGENT_RECALL_MODEL_DIR`, when set, then the model included with the desktop or standalone executable. Operators can override the bundled directory with `METHEUS_AGENT_RECALL_BUNDLE_DIR`. For a deployment without bundled assets, set `METHEUS_AGENT_RECALL_DOWNLOAD=1` to download in the background to `cache/recall-model` under the instance root. Desktop-managed startup enables this fallback by default. The daemon verifies the five files against [recall-model.sha256](recall-model.sha256), loads them through Rig FastEmbed, and runs a CPU inference check. It publishes a new cache after the checks pass. Use `--verify-recall-model /path/to/recall-model` for an offline check without starting the daemon. To override the download source, set `METHEUS_AGENT_RECALL_MODEL_SOURCE`.

`GET /recall/status` reports `loading`, `ready`, or `unavailable` with a reason. Chat remains available during preparation and failure. Reasons include `not_configured`, `model_missing`, `model_unreadable`, `download_failed`, `verification_failed`, and `initialization_failed`. To retry a failed download, restore access and restart the daemon. For a rejected existing directory, replace the files with verified copies before restarting. A failed download never publishes an incomplete model directory.

The index uses FastEmbed 4.9.1 with the ONNX Runtime 1.20.0 CPU build, 384-dimensional normalized mean pooling, FastEmbed's 512-token limit, and one input per dynamic quantization batch. Queries use `query: ` and trimmed text. Passages use `passage: ` and verbatim text in windows of up to 480 UTF-8 bytes with 80 bytes of overlap, aligned to character boundaries. Exact case-insensitive identifier tokens containing digits take priority over cosine similarity. SQLite stores versioned vectors as derived data keyed to their original messages. Change the index version when changing artifacts or preprocessing so the daemon rebuilds affected rows from original Message History. [Model card](https://huggingface.co/intfloat/multilingual-e5-small) · [Pinned export](https://huggingface.co/Xenova/multilingual-e5-small/tree/761b726dd34fb83930e26aab4e9ac3899aa1fa78) · [Rig FastEmbed 0.47.1](https://docs.rs/rig-fastembed/0.47.1/rig_fastembed/)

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

Integration tests launch the actual daemon binary with temporary SQLite databases and scripted loopback OpenAI Chat Completions, Anthropic Messages, and custom OpenAI Responses endpoints. The tests use fixture credentials. Run `cargo test --locked --test conversation provider_settings` for the custom Provider Settings scenarios.
