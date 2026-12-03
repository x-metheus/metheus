# Credential Vault

Status: Proposed for review before implementation.

This specification uses the [Metheus glossary](../../GLOSSARY.md#language) and records the implementation requirements for [ADR 0022](../agents/adr/0022-credential-vault-boundaries.md), extending [ADR 0018](../agents/adr/0018-route-tools-through-agent-daemon.md) and [ADR 0021](../agents/adr/0021-simplify-daemon-home-and-startup.md).

## Problem Statement

Users want **Bots** to act on external APIs, authenticated services, and local or remote command-line workflows on their behalf—using personal API tokens, website logins, or one-time values such as verification codes and `sudo` passwords—without pasting secrets into chat. Pasting secrets into a **Conversation** exposes plaintext to model prompts, third-party LLM providers, **Message History**, **Observational Memory**, tool transcripts, and logs, and makes prompt-injection exfiltration trivial.

These user-provided task credentials are distinct from Metheus infrastructure keys (**Provider Configurations**, **MCP Connections**, and Web Search). Users need a single place to store reusable credentials, a safe inline form when a **Bot** needs a missing or one-time secret, and hard execution boundaries so a **Bot** can use credentials without ever reading their plaintext values or sending them to unauthorized hosts.

## Solution

Add an **Agent Daemon**-owned **Credential Vault** shared across **Bots**, paired with a dedicated inline **Credential Request** form in **Conversations** and a write-only **Credential Vault** section in **Desktop Settings**.

**Bots** can inspect non-sensitive credential metadata and non-secret fields, reference credentials by opaque handle through controlled executors, and raise a **Credential Request** that pauses execution until the user supplies or selects a credential. Submitted secrets travel directly from the client form to the **Agent Daemon** without entering the model context or any generic generative UI loop. Durable **Vault Credentials** are usable by default within strict `allowed_hosts` bindings through a daemon-side authenticated HTTP tool (and future browser autofill), while **Ephemeral Secrets** stay in daemon memory for a single work unit (10-minute hard TTL) and support explicit, approval-gated temporary-file delivery for `shell` and paired `desktop_shell` commands.

## User Stories

1. As a Bot user, I want my Bot to call an authenticated external API using a saved **Vault Credential** without ever seeing the secret token, so that my credentials stay out of prompts, **Message History**, **Observational Memory**, logs, and upstream LLM providers.
2. As a Bot user, I want the **Credential Vault** to be strictly separate from **Provider Configurations**, **MCP Connections**, and Web Search keys, so that task credentials do not interfere with Metheus infrastructure settings.
3. As a Bot user, I want all **Bots** on the same **Agent Daemon** to share one **Credential Vault**, so that I do not have to re-enter the same API token or login for each Bot.
4. As a Bot user, I want to add, edit metadata for, rotate, and delete **Vault Credentials** manually in **Desktop Settings**, so that I can prepare or maintain credentials outside a chat turn.
5. As a Bot user, I want the **Credential Vault** to support API Token / Secret, Login, and Custom Key-Value templates with extensible fields, so that I can store both single tokens and multi-field credentials such as username plus password.
6. As a Bot user, I want **Desktop Settings** and every daemon API to be strictly write-only for secret fields, so that no client view or compromised WebView can read plaintext secrets back out of the daemon.
7. As a Bot user, I want a Bot to pause and show a native inline **Credential Request** card in the **Conversation** when it needs a missing or one-time secret, so that I can supply it securely without typing it into chat.
8. As a Bot user, I want the Bot to decide from context whether a **Credential Request** should save to the **Credential Vault** or stay as an **Ephemeral Secret**, so that I do not have to answer a storage question on every prompt.
9. As a Bot user, I want the **Credential Request** card to state clearly whether my input will be saved to the **Credential Vault** or discarded after the current task, with an unobtrusive override if the Bot guessed wrong, so that I always know what will be persisted.
10. As a Bot user, I want to pick an existing matching **Vault Credential** directly from a **Credential Request** card instead of retyping it, so that I can satisfy a request with credentials I already stored.
11. As a Bot user, I want to decline or cancel a **Credential Request**, so that the Bot receives a clean denial and cannot proceed without my consent.
12. As a multi-device user, I want a pending **Credential Request** to appear and synchronize across all clients paired with the same **Agent Daemon** with a **Device Notification**, so that I can answer it from whichever device I am using and see it resolved everywhere.
13. As a Bot user, I want pending **Credential Requests** to become `stale` when I stop the work or when the **Agent Daemon** restarts, so that orphaned prompts can never be submitted into unrelated work later.
14. As a Bot user, I want a Bot to list **Vault Credential** metadata (handle, name, kind, bound hosts, description, field names) and read non-secret fields (such as a login username), so that it can choose the right credential and refer to the right account without seeing any password or token.
15. As a Bot user, I want every HTTP and Login **Vault Credential** to bind concrete `allowed_hosts` (never a global `*` wildcard), so that prompt injection cannot trick a Bot into sending my credential to an attacker-controlled domain.
16. As a Bot user, I want **Bots** to be prohibited from silently modifying, overwriting, deleting, or widening `allowed_hosts` on any **Vault Credential**, so that a prompt-injected Bot cannot weaken its own guardrails.
17. As a Bot user, I want already-saved **Vault Credentials** to be usable by default within their bound `allowed_hosts`, so that everyday tasks and unattended **Scheduled Tasks** work smoothly without repetitive popups.
18. As a Bot user, I want an optional per-credential switch to require manual approval on every use (off by default), so that I can add an extra confirmation gate on unusually sensitive credentials.
19. As a Bot user, I want the daemon's authenticated HTTP tool to enforce HTTPS by default, allow plaintext HTTP only when I explicitly bind `http://` for a local or private host, block credential forwarding across 3xx cross-host redirects, and scrub secret values (including URL-encoded and Base64 variants) from tool responses and error messages.
20. As a Bot user, I want **Ephemeral Secrets** (such as a 2FA code, temporary token, or `sudo` password) to live only in daemon memory for the current work unit with a 10-minute hard TTL, be usable by **Subagents** spawned for that same work, and be zeroized immediately on work completion, cancellation, timeout, or daemon restart.
21. As a Bot user, I want `shell` and paired `desktop_shell` commands to receive **Ephemeral Secrets** (or explicitly single-use approved credentials) through a short-lived `0600` temporary file deleted immediately after command exit with output scrubbing, while never allowing a Bot to silently export stored **Vault Credentials** to `shell`.
22. As a user with unattended **Scheduled Tasks**, I want a **Run** to use eligible stored **Vault Credentials** automatically within their bound hosts, and to fail fast with an `actionable_failure` **Device Notification** if a required credential is missing or requires interactive approval, rather than hanging indefinitely.
23. As a self-hosting user, I want **Vault Credentials** to follow the same simple `metheus.sqlite3` + OS `0600` storage model established by [ADR 0021](../agents/adr/0021-simplify-daemon-home-and-startup.md) behind a clean storage abstraction, so that headless remote daemons and **Scheduled Tasks** operate without unlock prompts while keeping an upgrade path to OS Keychain encryption or external password managers.

## Implementation Decisions

### Domain model and credential types

- Model **Vault Credentials** with a `kind` template (`api_token`, `login`, `custom`) plus an extensible list of typed fields (`name`, `label`, `secret: bool`, value).
  - `api_token`: default masked secret field (e.g., `token`), optional extra fields (e.g., `header_name` or `client_id` as `secret: false`).
  - `login`: `username` (`secret: false`), `password` (`secret: true`), optional extra fields (e.g., `totp_secret` or notes). This preserves the exact shape required by future browser autofill without schema changes.
  - `custom`: arbitrary user- or request-defined key-value fields, each explicitly marked `secret: true` or `secret: false`.
- Store non-sensitive metadata on every **Vault Credential**: stable opaque handle/ID, human-readable `name`, `kind`, optional `description`, `allowed_hosts` list, `require_approval_on_use` boolean (default `false`), field descriptors (`name`, `label`, `secret`), `created_at`, `updated_at`, and `last_used_at`.
- Enforce strict `allowed_hosts` validation:
  - Entries may specify an exact hostname (e.g., `api.github.com`), a single-label or subdomain wildcard anchored to a real domain (e.g., `*.internal.corp`), an optional port, or an explicit `http://` scheme prefix for loopback or private-network hosts (e.g., `http://localhost:8080`, `http://127.0.0.1:3000`, `http://192.168.1.10`).
  - Reject global wildcards (`*`, `*.*`) and malformed patterns.
  - `api_token` and `login` credentials used over HTTP require at least one valid `allowed_hosts` entry; `custom` credentials may omit `allowed_hosts` when used only outside HTTP, in which case the authenticated HTTP tool refuses to inject them until the user adds an allowed host.

### Storage, write-only API, and memory hygiene

- Follow [ADR 0021](../agents/adr/0021-simplify-daemon-home-and-startup.md) for at-rest storage: persist **Vault Credentials** in `metheus.sqlite3` under OS `0600` permissions (and Windows user-profile ACLs), separated cleanly from `provider_credentials`, `provider_configurations`, `mcp_connections`, and `web_search_settings`.
- Put persistence behind a `VaultStore` trait abstraction in the **Agent Daemon** so future OS Keychain-backed encryption or external backends (such as 1Password or Bitwarden) can be added without modifying tool execution or API contracts.
- Wrap every `secret: true` value in memory with zeroizing secret types (`zeroize` / `Secret`) and exclude all secret values from `tracing` logs at every log level, **Conversation** events, **Message History**, **Observational Memory**, and **Recall** records.
- Keep the daemon HTTP API strictly **write-only** for secret values:
  - Settings routes expose list (metadata + `secret: false` values + masked presence indicators for `secret: true` fields), create, update metadata / rotate secret values, and delete.
  - No HTTP endpoint may ever return plaintext `secret: true` values.
- Store **Ephemeral Secrets** exclusively in an in-memory daemon registry keyed by opaque handle and bound to the originating work/Run ID:
  - Enforce a hard TTL of **10 minutes** from creation.
  - Allow **Subagents** spawned within the same work/Run to resolve the handle; reject access from unrelated works, Conversations, or other Bots.
  - Zeroize and evict immediately when the owning work/Run completes, fails, is stopped, exceeds the 10-minute TTL, or when the daemon restarts.

### Bot tools and authorization boundaries

- Expose metadata discovery via a read-only Bot tool (`vault_list`): returns all **Vault Credentials** with their opaque handle, `name`, `kind`, `description`, `allowed_hosts`, `require_approval_on_use`, `last_used_at`, field descriptors, and the values of `secret: false` fields only. Never includes `secret: true` values.
- Expose interactive capture via a Bot tool (`request_credential`):
  - Parameters include `label`, `reason`, `kind`, `persistence` (`"vault"` or `"ephemeral"`, chosen by the Bot from context), optional `url` (sign-in/token setup page shown as a link button), optional `suggested_name`, optional `allowed_hosts`, and `fields` (`[{ name, label, placeholder?, secret: bool }]`).
  - Reuses the existing approval pause/resume mechanism: persists a pending **Credential Request** row in SQLite (metadata only—no secrets), opens a oneshot channel in daemon memory, appends a `credential_request` SSE event (`status: "pending"`) to the **Conversation**, emits a global `device_notification`, and suspends the tool future until resolved or cancelled.
  - Returns only an opaque handle (`vault:<id>` or `ephemeral:<id>`), resolved `persistence`, `allowed_hosts`, and non-secret field values (or a structured declined/cancelled result) back to the Bot.
- Enforce a hard **no-silent-mutation** rule on Bots:
  - Provide no Bot tool that silently creates, overwrites, deletes, or widens `allowed_hosts` on a **Vault Credential**.
  - If an existing credential needs rotation or a new host added, the Bot must raise an explicit user-confirmed update **Credential Request** (showing the exact diff, such as the newly requested host) or direct the user to **Desktop Settings**.
- Enforce default usability within bounds:
  - When `require_approval_on_use` is `false` (default), any **Bot** on the daemon may invoke a stored **Vault Credential** through controlled injectors for targets matching `allowed_hosts` without prompting.
  - When `require_approval_on_use` is `true`, each invocation routes through the existing manual approval flow before injection.
  - Out-of-scope host requests are always hard-rejected by the daemon; approval cannot bypass `allowed_hosts`.

### Controlled HTTP tool (`http_request`)

- Add a daemon-side authenticated HTTP tool (`http_request`) separate from anonymous public `web_fetch`.
- Support HTTP methods (`GET`, `POST`, `PUT`, `PATCH`, `DELETE`, `HEAD`), URL, headers, query parameters, and request body, with explicit credential references (e.g., `{{secret:<handle>.<field>}}` placeholders declared alongside the referenced handles).
- Before dispatching the outbound request:
  - Verify every referenced handle exists and is eligible for the calling work/Run.
  - Verify the target URL's host (and port, when bound) matches `allowed_hosts` for every referenced **Vault Credential** (and for any **Ephemeral Secret** that carries `allowed_hosts`). Reject missing or mismatched bindings immediately.
  - Require **HTTPS** by default whenever any secret is injected. Allow plaintext `http://` only when the matching `allowed_hosts` rule explicitly specifies `http://` for a loopback or private-network host.
  - If `require_approval_on_use` is enabled on any referenced credential, wait for manual approval before resolving secrets and sending the request.
- During and after dispatch:
  - Do not automatically forward injected credentials across 3xx redirects to a different host (or scheme downgrade); reject cross-host redirects on credentialed requests and report the redirect target to the Bot without leaking secret headers.
  - Scrub every injected `secret: true` value—and its URL-encoded and standard/URL-safe Base64 encodings—from returned response headers, response body, and transport error messages before returning tool output to the model.
  - Update `last_used_at` on the **Vault Credential** on dispatch.

### Command-line temporary-file delivery (`shell` and `desktop_shell`)

- Support optional temporary-file secret delivery for `shell` (daemon-host, when `host_tools_enabled` is true) and `desktop_shell` (paired **Target Device**), modeled after explicit file delivery (`0600` temp file read by a single command and deleted immediately on exit).
- Restrict eligibility strictly:
  - **Ephemeral Secrets** requested for command execution may be delivered via temp file (requiring normal `shell` / `desktop_shell` approval, showing which secret labels are attached).
  - Stored **Vault Credentials** are **never** silently exported to `shell` or `desktop_shell`. Using a stored **Vault Credential** in a shell command requires an explicit single-use manual approval prompt clearly warning that the command process will read the secret from a temporary file.
- Execution and cleanup:
  - Write each secret field into a private `0600` temporary file inside a private temp directory, pass only the file path reference to the command (never exposing the secret value in process `argv` or LLM-visible arguments), and unlink/zeroize the file immediately in a guaranteed cleanup path when the command exits, times out, or is aborted.
  - Apply best-effort scrubbing of raw, URL-encoded, and Base64-encoded secret values on stdout and stderr before returning output to the Bot.
  - For paired `desktop_shell`, transmit the single-use delivery payload over the existing authenticated HTTPS desktop tool channel; the paired desktop presents its native local approval dialog identifying the attached secret label(s) and command, writes and cleans up the local `0600` temp file on that **Target Device**, and scrubs command output before returning it to the daemon.

### Conversation sync, multi-client state, and Scheduled Tasks

- Extend the per-Bot SSE event stream with `credential_request` events (`pending`, `resolved`, `declined`, `stale`) containing only non-sensitive metadata and outcome status—never field values.
- Broadcast pending requests on the cross-Bot global event stream as a `device_notification` (`credential_request_required`).
- Accept the first valid client resolution (`POST` to the daemon's credential-request resolution endpoint), immediately update SQLite and memory, broadcast the terminal status to all paired clients, and reject duplicate submissions cleanly.
- Mark pending requests `stale` on work cancellation, Bot stop, or **Agent Daemon** restart (matching existing approval behavior).
- During an unattended **Scheduled Task** **Run**:
  - Stored **Vault Credentials** with `require_approval_on_use = false` work automatically within their `allowed_hosts`.
  - If a **Run** invokes `request_credential` or tries to use a credential with `require_approval_on_use = true`, fail the tool call immediately rather than waiting indefinitely, and emit an `actionable_failure` **Device Notification** explaining which credential is missing or requires interactive approval.

### Desktop UI and A2UI boundary

- Render **Credential Request** cards inline in the **Conversation** using Metheus's native shadcn/Base-UI form components (mirroring the existing approval prompt placement and visual hierarchy).
  - Show the requesting Bot, reason, optional external setup link (`url`), target `allowed_hosts`, clear persistence badge ("Will save to Credential Vault" vs "One-time use only — discarded after this task"), masked inputs for `secret: true` fields, plain inputs for `secret: false` fields, an option to select an existing compatible **Vault Credential**, an unobtrusive secondary toggle to override persistence if needed, and **Submit** / **Decline** actions.
  - Submit directly over HTTPS to the daemon's write-only resolution endpoint; clear client-side React state immediately after submission.
- Add a **Credential Vault** section to **Desktop Settings** (searchable via the existing Settings search bar):
  - List saved **Vault Credentials** with name, kind, `allowed_hosts`, last-used timestamp, and approval badge.
  - Support creating a new entry (API Token, Login, Custom Key-Value), editing metadata (`name`, `description`, `allowed_hosts`, `require_approval_on_use`), rotating/overwriting secret fields without revealing old values, and deleting an entry.
- Keep **Credential Requests** strictly decoupled from **A2UI** (`a2ui-project/a2ui`): any future adoption of A2UI for diversified **Bot** outputs (cards, charts, workflows) runs on an independent rendering track and never wraps, generates, or intercepts **Credential Request** form submissions.

## Testing Decisions

### Primary test seam

Use the existing **client-to-Daemon HTTP/SSE protocol boundary** as the primary test seam—running an in-process test **Agent Daemon** with a temporary **Daemon Home**, SQLite database, controlled clock, scripted model provider, local loopback HTTP/HTTPS mock upstream servers, and a simulated paired desktop tool channel. Follow the existing prior art in the daemon's `conversation` integration suite (host tools, desktop tools, MCP, provider settings, web search, and scheduled tasks).

Good tests assert only externally observable behavior:
- Outbound HTTP requests actually observed by mock upstream servers (headers, query, body, host, absence of leaked secrets on redirects).
- Daemon HTTP API responses, SSE event streams, **Message History**, **Observational Memory**, tool outputs, and `tracing` logs (asserting secret strings and their URL/Base64 variants never appear).
- SQLite persistence across daemon restarts, ephemeral handle eviction after work end or 10-minute TTL, and temp-file creation/deletion on disk.

### Secondary test seams

- **Desktop frontend Bun tests**: verify conversation session SSE state handling for `credential_request` (`pending` → `resolved` / `declined` / `stale`), multi-client sync behavior, and write-only Settings / form submission payloads (clearing sensitive state after submit).
- **Native desktop verification**: exercise the inline **Credential Request** card, **Desktop Settings → Credential Vault** CRUD/rotation flow, and `desktop_shell` native local approval dialog in the Tauri development window (`mise run dev`).

### Acceptance cases

1. **Settings write-only CRUD and persistence**: Create one API Token, one Login, and one Custom Key-Value **Vault Credential** in **Desktop Settings**. Restart the **Agent Daemon** and reconnect a paired client. Verify all metadata, `allowed_hosts`, and `secret: false` values (such as Login username) persist, `secret: true` fields are never returned by any GET endpoint, rotating a secret replaces the injected value on subsequent calls, and deleting an entry prevents further use.
2. **Zero-plaintext HTTP injection and response scrubbing**: Have a Bot list vault metadata (`vault_list`), pick a saved API Token bound to a local HTTPS test server, and invoke `http_request`. Verify the upstream server receives the real secret in the requested header/body, `last_used_at` updates, and the echoed secret (raw, URL-encoded, and Base64-encoded) is scrubbed from the tool output, **Conversation** events, **Message History**, **Observational Memory**, and `RUST_LOG=trace` daemon logs.
3. **Hard `allowed_hosts` enforcement and redirect protection**: Attempt to invoke `http_request` with the same credential targeting an unbound host, a global `*` binding at creation time, a plaintext `http://` public URL, and an allowed host that returns a `302` redirect to an unbound host. Verify every attempt is hard-rejected without sending the credential to the unauthorized host. Also verify an explicit `http://127.0.0.1:<port>` binding succeeds over loopback HTTP.
4. **No silent Bot mutation**: Verify there is no tool path allowing a Bot to silently modify `allowed_hosts`, overwrite values, or delete an existing **Vault Credential**. Verify a Bot-proposed host expansion or rotation pauses for explicit user confirmation showing the change, and that declining leaves the stored credential untouched.
5. **In-chat Credential Request (Bot-decided durable vs ephemeral)**: Trigger a Bot `request_credential` with `persistence: "vault"` and another with `persistence: "ephemeral"`. Verify the first saves to the **Credential Vault**, returns only an opaque handle + non-secret fields, and remains usable in a later work unit and after daemon restart; verify the second stays in memory only, never touches SQLite, and returns an opaque ephemeral handle. Also verify the user can override persistence on the card or select an existing matching **Vault Credential** instead of retyping.
6. **Multi-client sync, decline, and `stale` handling**: Connect two paired clients to one daemon. Raise a **Credential Request** and verify both receive the pending SSE event and `device_notification`. Submit from client B and verify client A immediately updates to `resolved` and a duplicate submission from client A is rejected. Repeat with a decline, a user-initiated work stop, and a daemon restart while pending; verify decline notifies the Bot cleanly and stop/restart transitions the pending request to `stale`.
7. **Ephemeral Secret lifecycle (work scope, Subagent inheritance, 10-minute TTL)**: Supply an **Ephemeral Secret** during a work unit. Verify multiple tool calls and a **Subagent** spawned by that same work can use the handle, while a concurrent unrelated **Conversation** or **Bot** is rejected. Verify the handle becomes invalid immediately when the work finishes, when the work is stopped, when the controlled clock advances past 10 minutes, or after a daemon restart.
8. **Optional per-credential approval toggle**: Enable `require_approval_on_use` on a **Vault Credential**. Verify `http_request` pauses for manual approval before sending, proceeds once approved, and aborts without dispatching if denied. Disable the switch and verify subsequent in-scope calls proceed automatically.
9. **Command-line temp-file delivery (`shell` and `desktop_shell`)**: Deliver an **Ephemeral Secret** to a daemon-host `shell` command (when `host_tools_enabled = true`) and to a paired `desktop_shell` command. Verify the command reads the secret from a `0600` temp file, the temp file is deleted immediately after normal exit and after forced timeout/cancellation, stdout/stderr echoing the secret is scrubbed, and the paired desktop requires native local approval. Verify a Bot cannot silently export a stored **Vault Credential** to `shell` or `desktop_shell` without explicit single-use approval.
10. **Scheduled Task unattended behavior**: Run a **Scheduled Task** that uses a saved **Vault Credential** (`require_approval_on_use = false`) against an allowed host and verify it succeeds unattended. Run another **Scheduled Task** when the needed credential is missing or has `require_approval_on_use = true`, and verify the **Run** fails fast without hanging and emits an `actionable_failure` **Device Notification**.

## Out of Scope

- **Payment Cards** (credit/debit card storage, CVV handling, and automated checkout flows).
- **A2UI (`a2ui-project/a2ui`)** integration or general generative Bot UI surfaces (tracked as a separate initiative).
- Application-level at-rest encryption or OS Keychain master-key management for the **Credential Vault** (deferred behind `VaultStore`).
- External password manager backends such as 1Password, Bitwarden, or Infisical (deferred behind `VaultStore`).
- Transparent local Egress HTTPS MITM proxies for `shell` traffic.
- Browser sidebar / DOM autofill execution (the `login` schema and opaque handle contract are reserved here; browser automation is tracked separately).
- Plaintext secret export, reveal-in-UI controls, or CSV credential import/export.
- Migrating existing **Provider Configuration**, **MCP Connection**, or Web Search credentials into the **Credential Vault**.

## Further Notes

- Architectural rationale and rejected alternatives (A2UI secret routing, V1 vault encryption/Keychain, Egress MITM proxy, and Payment Cards) are recorded in [ADR 0022](../agents/adr/0022-credential-vault-boundaries.md).
- At-rest storage intentionally aligns with [ADR 0021](../agents/adr/0021-simplify-daemon-home-and-startup.md); database backups and snapshots of `~/.metheus/metheus.sqlite3` must continue to be handled as sensitive credential material.
- Once this specification is reviewed, it can be published to the `x-metheus/metheus` GitHub issue tracker with a link to this file and broken down into implementation tickets.
