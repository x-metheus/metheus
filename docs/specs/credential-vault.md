# Credential Vault

Status: Proposed for review before implementation.

This specification uses the [Metheus glossary](../../GLOSSARY.md#language) and records the implementation requirements for [ADR 0022](../agents/adr/0022-credential-vault-boundaries.md), extending [ADR 0018](../agents/adr/0018-route-tools-through-agent-daemon.md) and [ADR 0021](../agents/adr/0021-simplify-daemon-home-and-startup.md).

The original at-rest storage decision below was superseded for 0.1.x. Current storage, key handling and recovery requirements are in [Credential Vault encryption at rest](credential-vault-at-rest-encryption.md) and [ADR 0031](../agents/adr/0031-encrypt-credential-vault-secret-values.md).

## Problem Statement

Users want **Bots** to act on external APIs, authenticated services, and local or remote command-line workflows on their behalf—using personal API tokens, website logins, or one-time values such as verification codes and `sudo` passwords—without pasting secrets into chat. Pasting secrets into a **Conversation** exposes plaintext to model prompts, third-party LLM providers, **Message History**, **Observational Memory**, tool transcripts, and logs, and makes prompt-injection exfiltration trivial.

These user-provided task credentials are distinct from Metheus infrastructure keys (**Provider Configurations**, **MCP Connections**, and Web Search). Users need a single place to store reusable credentials, a safe inline form when a **Bot** needs a missing or one-time secret, and hard execution boundaries so a **Bot** can use credentials through controlled HTTP (and future browser) injectors without seeing their plaintext values or sending them to unauthorized hosts, alongside an explicitly approved temporary-file escape hatch for command-line tools.

## Solution

Add an **Agent Daemon**-owned **Credential Vault** shared across **Bots**, paired with a dedicated inline **Credential Request** form in **Conversations** and a write-only **Credential Vault** section in **Desktop Settings**.

**Bots** inspect only non-sensitive credential metadata and server-classified `secret: false` fields, reference credentials by opaque handle through controlled injectors, and raise a **Credential Request** that pauses execution until the user supplies or selects a credential. Submitted secrets travel directly from the client form to the **Agent Daemon** without entering the model context or any generic generative UI loop.

- **Controlled HTTP injection (`http_request`)** keeps secret capture and request injection inside the **Agent Daemon** and passes only handles and placeholders through the model. It enforces strict `allowed_hosts` validation, DNS-pinned outbound transport, and `GET`/`HEAD`-only execution inside read-only **Scheduled Task** **Runs**. Upstream responses are untrusted and undergo best-effort scrubbing.
- **Command-line temporary-file delivery (`shell` and paired `desktop_shell`)** keeps secrets out of **Message History**, prompts, and process `argv`, but is explicitly documented and approved as **plaintext disclosure to the command process** (and therefore potentially to the Bot)—always requiring per-use manual approval that **Bot Approval Rules** cannot auto-approve, and using two-phase delivery on paired **Target Devices** so secret bytes are sent only after local approval succeeds.

## User Stories

1. As a Bot user, I want my Bot to call an authenticated external API using a saved **Vault Credential** without ever seeing the secret token, so that my credentials stay out of prompts, **Message History**, **Observational Memory**, logs, and upstream LLM providers.
2. As a Bot user, I want the **Credential Vault** to be strictly separate from **Provider Configurations**, **MCP Connections**, and Web Search keys, so that task credentials do not interfere with Metheus infrastructure settings.
3. As a Bot user, I want all **Bots** on the same **Agent Daemon** to share one **Credential Vault**, so that I do not have to re-enter the same API token or login for each Bot.
4. As a Bot user, I want to add, edit metadata for, partially rotate secret fields on, and delete **Vault Credentials** manually in **Desktop Settings**, so that I can prepare or maintain credentials outside a chat turn.
5. As a Bot user, I want the **Credential Vault** to support API Token / Secret, Login, and Custom Key-Value templates with extensible fields, so that I can store both single tokens and multi-field credentials such as username plus password.
6. As a Bot user, I want **Desktop Settings** and every daemon HTTP API to be strictly write-only for `secret: true` fields, so that no client view or compromised WebView can read plaintext secrets back out of the daemon.
7. As a Bot user, I want a Bot to pause and show a native inline **Credential Request** card in the **Conversation** when it needs a missing or one-time secret, so that I can supply it securely without typing it into chat.
8. As a Bot user, I want the Bot to choose the default persistence (`vault` or `ephemeral`) and prefill suggested `allowed_hosts` from context so I do not have to retype them every time, while the card prominently displays the exact bound host(s) and persistence mode directly above Submit so I can spot phishing or override them before submitting.
9. As a Bot user, I want the daemon to determine which fields are `secret: true` from the credential template (defaulting all unknown/custom fields to `secret: true`) and badge any `secret: false` field as visible to the Bot, so that a prompt-injected Bot cannot mark a password as non-secret to read it back.
10. As a Bot user, I want to pick an existing matching **Vault Credential** directly from a **Credential Request** card instead of retyping it, so that I can satisfy a request with credentials I already stored.
11. As a Bot user, I want to decline or cancel a **Credential Request**, so that the Bot receives a clean denial and cannot proceed without my consent.
12. As a multi-device user, I want a pending **Credential Request** to appear and synchronize across all clients paired with the same **Agent Daemon** with an addressable **Device Notification** and reconnect catch-up, so that I can answer it from whichever device or Bot view I am using and see it resolved everywhere.
13. As a Bot user, I want pending **Credential Requests** to become `stale` when I stop the work or when the **Agent Daemon** restarts, so that orphaned prompts can never be submitted into unrelated work later.
14. As a Bot user, I want a Bot to list **Vault Credential** metadata (handle, name, kind, bound hosts, field names, and `secret: false` values such as a login username) with bounded output size, while clearly knowing in Settings that metadata is sent to the model provider so I never put secrets in names or descriptions.
15. As a Bot user, I want to bind an API Token or Login **Vault Credential** to one or more destinations before saving it. I can authorize an exact host or a single level of subdomains under an explicit DNS suffix, so `http_request` can only send the credential to destinations covered by my bindings.
16. As a Bot user, I want **Bots** to have zero silent mutation tools—no ability to edit, overwrite, delete, or widen `allowed_hosts` on any **Vault Credential**—so that all credential edits and host expansions happen exclusively through my actions in **Desktop Settings**.
17. As a Bot user, I want already-saved **Vault Credentials** to be usable by default within their bound `allowed_hosts`, with an optional per-credential switch to require manual approval on every use (off by default), so that everyday tasks and unattended **Scheduled Tasks** run smoothly while high-risk credentials can stay gated.
18. As a Bot user, I want the daemon's authenticated HTTP tool to enforce single-lookup DNS pinning (blocking DNS-rebinding SSRF), bypass environment proxies, enforce HTTPS by default (allowing plaintext `http://` only for explicitly bound loopback or RFC 1918/ULA private hosts), refuse cross-host or scheme-downgrade redirects, cap response sizes as untrusted content, and apply best-effort scrubbing of secret values and sensitive header names.
19. As a Bot user, I want **Ephemeral Secrets** (such as a 2FA code, temporary token, or `sudo` password) to live only in daemon memory scoped to the originating Turn or **Run** (inheritable by inline **Subagents**, denied to detached background work) with a 10-minute hard TTL from submission, and be zeroized immediately on work completion, cancellation, timeout, or daemon restart.
20. As a Bot user, I want `shell` and paired `desktop_shell` commands to optionally receive an **Ephemeral Secret** or **Vault Credential** via a short-lived temporary file placed outside every Bot-readable scope and deleted immediately on exit (plus startup cleanup after crashes), always gated by explicit per-use manual approval that **Bot Approval Rules** cannot auto-approve and that clearly warns the command process will read the plaintext secret.
21. As a user with paired **Target Devices**, I want `desktop_shell` credential delivery to use two-phase transmission so the plaintext secret is never sent over the paired tool channel until after I approve the local native dialog on the **Target Device**.
22. As a user with unattended **Scheduled Tasks**, I want a **Run** to use eligible stored **Vault Credentials** automatically within their bound hosts—restricted strictly to `GET`/`HEAD` in read-only Runs—and to fail fast with an `actionable_failure` **Device Notification** and clear Settings + Retry recovery path if a required credential is missing or requires approval.
23. As a self-hosting user, I want **Vault Credentials** to follow the same simple `metheus.sqlite3` + OS `0600` storage model established by [ADR 0021](../agents/adr/0021-simplify-daemon-home-and-startup.md) behind a clean storage module boundary, so that headless remote daemons and **Scheduled Tasks** operate without unlock prompts while keeping an upgrade path to OS Keychain encryption or external password managers.

## Implementation Decisions

### Domain model and credential types

- Model **Vault Credentials** with a `kind` template (`api_token`, `login`, `custom`) plus an extensible list of typed fields (`name`, `label`, `secret: bool`, value):
  - `api_token`: `token` (`secret: true`, required), optional non-secret fields (e.g., `header_name`, `client_id` as `secret: false`).
  - `login`: `username` (`secret: false`), `password` (`secret: true`), optional `totp_secret` (`secret: true`). Preserves the exact shape required by future browser autofill without schema changes.
  - `custom`: arbitrary user- or request-defined fields; unknown field names default to `secret: true`.
- Store non-sensitive metadata on every **Vault Credential**: stable opaque handle/ID, monotonically increasing `revision` (bumped on every metadata, `allowed_hosts`, or secret mutation), human-readable `name`, `kind`, optional `description`, `allowed_hosts` list, `require_approval_on_use` boolean (default `false`), `allow_in_query` boolean (default `false`), field descriptors (`name`, `label`, `secret`), `created_at`, `updated_at`, and `last_used_at`.
- Enforce normative **`allowed_hosts` grammar and matching rules** (validated identically on Settings writes, `request_credential` admission, and post-substitution request dispatch):
  - **Canonicalization**: lowercase hostnames, strip a single trailing DNS dot, convert Unicode hostnames via IDNA/punycode, reject percent-encoding, URL userinfo (`user@host`), port `0`, paths, fragments, and oversized strings.
  - **Matching semantics**: A wildcard is allowed only as the entire leftmost label before an explicit DNS suffix of at least two labels. It matches exactly one label over HTTPS on the default port. The suffix itself, deeper subdomains, and global wildcards are excluded.

    | Rule | Matches | Rejects |
    | --- | --- | --- |
    | `api.github.com` | `https://api.github.com/...` and `https://api.github.com:443/...` | `http://api.github.com`, `https://api.github.com:8443`, `https://evilapi.github.com`, `https://sub.api.github.com` |
    | `*.internal.corp` | `https://api.internal.corp/...` (exact single subdomain label, HTTPS default port) | `https://internal.corp` (apex), `https://a.b.internal.corp` (multi-label), `http://api.internal.corp` |
    | `api.example.com:8443` | `https://api.example.com:8443/...` | `https://api.example.com/...` (443), `http://api.example.com:8443` |
    | `http://127.0.0.1:8080` | `http://127.0.0.1:8080/...` (explicit loopback binding) | `http://127.0.0.1:9090`, `https://127.0.0.1:8080` |
    | `http://[::1]:8080` | `http://[::1]:8080/...` | `http://[::1]:80` |
    | `*`, `*.*`, `*.com` | Never valid (rejected at save/request time) | — |

  - **Network class allowlist / denylist**:
    - Plaintext `http://` bindings are permitted **only** for loopback (`localhost`, `127.0.0.0/8`, `::1`), RFC 1918 private IPv4 (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`), and IPv6 ULA (`fc00::/7`) hosts (or explicitly bound internal hostnames whose resolved IPs all fall within those classes).
    - Always deny link-local / cloud metadata ranges (`169.254.0.0/16`, `fe80::/10`), unspecified addresses (`0.0.0.0/8`, `::`), multicast, CGNAT (`100.64.0.0/10`), and IPv4-mapped IPv6 encodings that resolve into denied ranges.
  - Saving an `api_token` or `login` **Vault Credential** through **Desktop Settings** or a **Credential Request** requires at least one valid `allowed_hosts` entry. Updates that would leave either kind without a binding are rejected. For shell-only use, a `custom` **Vault Credential** or an **Ephemeral Secret** can have an empty list. `http_request` rejects every credential with an empty list before dispatch.

### Storage, write-only API, and memory hygiene

- Follow [ADR 0021](../agents/adr/0021-simplify-daemon-home-and-startup.md) for at-rest storage: persist **Vault Credentials** in `metheus.sqlite3` under OS `0600` permissions (and Windows user-profile ACLs), separated cleanly from `provider_credentials`, `provider_configurations`, `mcp_connections`, and `web_search_settings`.
- Implement persistence as a dedicated daemon store module (`vault` store with schema `initialize` called during store startup, matching existing store modules) behind a narrow internal storage boundary (`VaultStore`) so OS Keychain-backed encryption or external backends (such as 1Password or Bitwarden) can be swapped in later without changing tool execution or API contracts.
- Wrap saved `secret: true` values in memory with `rig_core::wire::Secret`, consistent with existing provider and MCP credentials. Keep all secret values out of `tracing` logs at every log level, **Conversation** events, **Message History**, **Observational Memory**, and **Recall** records.
  - Rig 0.47.1 `wire::Secret` redacts `Debug` and serialization and provides no zeroizing drop or owned-buffer accessor. The daemon uses a redacted `zeroize::Zeroizing<String>` owner for Ephemeral Secrets, including resolved copies, so eviction wipes the registry buffer. [Rig 0.47.1 source](https://raw.githubusercontent.com/0xPlaygrounds/rig/v0.47.1/crates/rig-core/src/wire/secret.rs)
- Keep the daemon HTTP API strictly **write-only** for `secret: true` fields:
  - Settings routes expose list/get (metadata, `revision`, `secret: false` values, and boolean presence indicators for `secret: true` fields—following the existing `hasApiKey` / `hasCredential` pattern), create, update metadata / partial secret rotation (leaving omitted existing secret fields intact unless explicitly overwritten or cleared), and delete.
  - No HTTP endpoint may ever return plaintext `secret: true` values.
- Store **Ephemeral Secrets** exclusively in an in-memory daemon registry keyed by opaque handle and bound to a strict **scope key**:
  - Interactive chat uses the originating Turn ID; a **Scheduled Task** uses the originating **Run** ID; inline **Subagents** spawned within that work inherit the parent scope key; detached background work gets a distinct scope and is denied access to parent **Ephemeral Secrets**.
  - Enforce a hard TTL of **10 minutes** measured from user submission time, checked at handle resolution time (in-flight calls that already resolved the handle are not aborted mid-flight).
  - Zeroize and evict immediately when the owning Turn/Run completes, fails, is stopped, exceeds the 10-minute TTL, or when the daemon restarts.

### Bot tools, capture safety, and authorization boundaries

- Expose metadata discovery via a read-only Bot tool (`vault_list`):
  - Supports an optional substring filter and caps output (e.g., at most 50 entries per call with a `truncated` flag) so large vaults cannot overflow tool-result budgets.
  - Returns opaque handle, `name`, `kind`, `description`, `allowed_hosts`, `require_approval_on_use`, `last_used_at`, field descriptors, and `secret: false` values only. Never includes `secret: true` values.
  - Document in **Desktop Settings** that credential names, descriptions, host bindings, and non-secret fields are sent to the configured model provider and persisted in **Message History**; users must not put secrets into metadata fields.
- Expose interactive capture via a Bot tool (`request_credential`):
  - Parameters: `label`, `reason`, `kind` (`api_token`, `login`, `custom`), `persistence` (`"vault"` or `"ephemeral"`, proposed by the Bot from context), optional `url` (`https://` only), optional `suggested_name`, optional `allowed_hosts`, and `fields` (`[{ name, label, placeholder?, secret?: bool }]`).
  - The Bot may omit the suggested host bindings. When the user submits a new `api_token` or `login` with `vault` persistence, the daemon requires at least one valid binding, including when the user changes the persistence to `vault`.
  - **Server-enforced field secret classification**: the daemon derives `secret: bool` from the `kind` template (`api_token.token`, `login.password`, `login.totp_secret` are always `true`; all unknown/custom field names default to `true`). If a Bot request declares `secret: false` on a template-secret field, reject the tool call immediately. Any allowed `secret: false` field is visibly badged on the client card as *"Visible to Bot"*.
  - **Validation and abuse limits**: validate `allowed_hosts` with the same parser used by **Desktop Settings**, restrict `url` to `https://` with valid host, enforce `fields.len() <= 8`, restrict field names to `[a-z0-9_]`, enforce length caps on `label` (≤120 chars), `reason` (≤400 chars), `suggested_name` (≤120 chars), and `placeholder` (≤120 chars), allow at most **one** pending **Credential Request** per **Bot** at a time (a second concurrent call is refused), and rate-limit repeated requests within the same Turn after declines.
  - Reuses the approval pause/resume lifecycle: persists a pending **Credential Request** metadata row in SQLite (no secrets), holds a oneshot channel in daemon memory, appends a `credential_request` SSE event (`status: "pending"`) to the **Conversation**, emits an addressable `device_notification`, and suspends the tool future until fulfilled, declined, or marked `stale`.
  - Returns only an opaque handle (`vault:<id>` or `ephemeral:<id>`), resolved `persistence`, `allowed_hosts`, and `secret: false` field values (or a structured declined/cancelled result) back to the Bot.
- Enforce a hard **no-mutation rule** for Bots in V1:
  - Provide **no** Bot tool that creates without user capture, updates, rotates, deletes, or widens `allowed_hosts` on any **Vault Credential**.
  - All edits, host expansions, partial rotations, and deletions happen exclusively in **Desktop Settings**. When a credential is missing a required host or fails authentication, the Bot directs the user to update it in **Desktop Settings**.
- Enforce default usability within bounds and revision checks:
  - When `require_approval_on_use` is `false` (default), any **Bot** on the daemon may invoke a stored **Vault Credential** via `http_request` for targets matching `allowed_hosts` without prompting.
  - When `require_approval_on_use` is `true`, each invocation routes through manual approval, capturing each referenced credential's ID and `revision` at proposal time and re-verifying existence and matching `revision` inside the daemon before dispatch (marking stale / refusing dispatch if edited or deleted during the wait).
  - Out-of-scope host requests are always hard-rejected by the daemon; manual approval cannot override `allowed_hosts`.

### Controlled HTTP tool (`http_request`)

- Add a daemon-side authenticated HTTP tool (`http_request`) separate from anonymous public `web_fetch`, gated by an operator `config.toml` flag (`http_request_enabled`, defaulting to `true`, independent of `host_tools_enabled`).
- Support HTTP methods (`GET`, `POST`, `PUT`, `PATCH`, `DELETE`, `HEAD`), URL, headers, query parameters, and request body, with explicit credential references (`credentials: [<handle>, ...]` plus `{{secret:<handle>.<field>}}` placeholders).
- **Constrained placeholder substitution**:
  - Allow placeholders **only** in header values, request body, and—when `allow_in_query = true` on the credential—query parameter values. Never allow placeholders in URL scheme, host, port, authority, userinfo, or path.
  - Perform **single-pass, non-recursive** substitution so a secret value containing `{{secret:...}}` is sent literally and never expands another credential.
  - Reject any substituted secret value containing CR/LF (`\r`, `\n`) or invalid HTTP header bytes when placed in a header.
  - Require the declared `credentials` handle set to equal the exact set of handles referenced in placeholders; handle multi-credential calls **atomically** (if any referenced credential fails existence, scope, host, revision, or approval checks, refuse the entire request before dispatch).
  - Re-parse and re-validate the final URL and `allowed_hosts` **after** substitution.
- **Hardened outbound transport** (reusing the `web_fetch` transport discipline):
  - Reject URL userinfo, port `0`, and oversize URLs.
  - Resolve DNS **once** per hop, verify every resolved IP matches the network class allowed by the bound `allowed_hosts` rule (public-only for standard HTTPS bindings; explicitly permitted loopback/RFC 1918/ULA only for matching private bindings; always blocking denied link-local/metadata/multicast/CGNAT ranges), and pin only the checked addresses on the HTTP connector to prevent DNS-rebinding SSRF.
  - Disable implicit environment proxies (`.no_proxy()`).
  - Disable automatic redirect following (`Policy::none()`) and use a bounded manual redirect loop (max 5 hops): on credentialed requests, **refuse any redirect to a different host, different port, or scheme downgrade** without forwarding credentials and return the redirect target metadata to the Bot.
- **Response hygiene and untrusted labeling**:
  - Reuse `web_fetch`'s response limits (`BODY_LIMIT = 512 KiB`, `TEXT_LIMIT = 24 KiB`) and wrap returned payloads with `untrusted_content` and `truncated` metadata; reject or summarize non-text binary content types.
  - The daemon resolves and injects secrets internally. The model-facing request and daemon-generated records carry only references and non-secret data. An authorized upstream can echo or transform the injected value in a response, and an arbitrary transformation can evade scrubbing. Treat all returned upstream content as untrusted.
  - Apply **best-effort scrubbing** of injected `secret: true` values (raw, URL-encoded, standard/URL-safe Base64) from returned response headers, body, and transport error messages. Redact sensitive header names (`Authorization`, `Proxy-Authorization`, `Cookie`, `Set-Cookie`, and configured `header_name`) from echoed request summaries.
  - Update `last_used_at` on each referenced **Vault Credential** on dispatch.

### Command-line temporary-file delivery (`shell` and `desktop_shell`)

- Support optional temporary-file secret delivery for daemon-host `shell` (when `host_tools_enabled = true`) and paired `desktop_shell` (**Target Device**), keeping secret values out of **Message History**, prompts, and process `argv`.
- **Explicit security boundary**: document clearly in both the spec, ADR 0022, and the approval prompt that delivering a secret to a Bot-authored shell command is **plaintext disclosure to the command process (and therefore potentially to the Bot)**—a command can copy or transform the file, bypassing output scrubbing and the 10-minute TTL.
- **Mandatory per-use approval (immune to auto-allow rules)**:
  - Both **Ephemeral Secrets** and stored **Vault Credentials** may be attached to a shell command **only** after explicit per-use manual approval showing the exact command, attached credential label(s), field names, and a clear warning that the command process will read plaintext.
  - **Bot Approval Rules** (`Allow without asking`) and **Run all** mode **must never** auto-approve a command with attached vault/ephemeral secrets.
  - Capture credential IDs and `revision`s at approval proposal time and re-verify before execution.
- **Two-phase delivery for paired `desktop_shell`**:
  - **Phase 1 (pre-approval)**: the daemon sends only the command and sanitized credential descriptors (credential labels, field labels, plaintext-access warning) over the paired desktop SSE channel so the **Target Device** displays its native local approval dialog. **Zero secret bytes are transmitted in the pre-approval frame.**
  - **Phase 2 (post-approval)**: only after local `authorize()` succeeds on the same authenticated session does the daemon deliver the single-use secret payload to the **Target Device**; denied, cancelled, or stale calls never receive secret bytes, and pending-target retries never replay secret payloads.
  - The Desktop App verifies the HTTPS certificate. At pairing, the App stores a separate native credential in the OS keyring and the daemon stores only its verifier. The daemon requires this credential and the trusted reverse proxy's HTTPS ingress proof at session registration and authorization. See [Desktop connection setup](../../apps/agent-daemon/README.md#desktop-connection).
- **Isolated temp directory, platform permissions, and crash cleanup**:
  - Place delivery files strictly inside a dedicated private temp directory outside every Bot-readable scope (daemon private scratch or `<DaemonHome>/cache/secrets/<execution-id>/` on the daemon host; a dedicated user-private temp directory under `%LOCALAPPDATA%` / OS temp on the **Target Device**—never inside **Agent Workspace** or an approved desktop folder scope).
  - Create the directory with `0700` and each secret file with `0600` on Unix; on Windows rely on user-profile inherited ACLs (and delete-on-close where supported by the child invocation).
  - Unlink (and best-effort zeroize) the secret file and its execution directory immediately on normal exit, timeout, or abort; additionally run a **startup sweep** on both daemon and desktop startup to remove any leftover files from prior crashes or `SIGKILL`.
  - The Desktop App excludes the private directory from its file tools and serializes credential file leases against its shell calls. These controls cover Metheus-managed operations. Shell commands and other processes running as the same OS user share the user's filesystem access, including descendants that survive a command. Process-level isolation from that user requires a separate OS security boundary.
  - Apply best-effort stdout/stderr scrubbing of raw, URL-encoded, and Base64 secret variants before returning output to the Bot.

### Conversation sync, approvals, retries, and Scheduled Tasks

- Extend the per-Bot SSE event stream with `credential_request` events (`status`: `pending`, `fulfilled`, `declined`, `stale`—using `fulfilled` rather than binary `allowed` because capture supplies structured data or selects a handle) containing only non-sensitive metadata and outcome status—never secret values.
- Extend the cross-Bot global `device_notification` payload for `credential_request_required` to include `bot` and `requestId` (never values), and add a `GET /bots/{bot}/credential-requests?status=pending` catch-up endpoint so clients viewing another Bot or reconnecting via **Conversation Sync** can reliably render active cards.
- Extend the approval event payload and client `BotApproval` type with an optional structured credential detail object (`credentialLabels`, `fieldNames`, `method`, `targetHost`, `plaintextCommandAccess: bool`—never values), maintaining backwards-compatible deserialization for existing stored approval rows.
- Accept the first valid client resolution (`POST` to the daemon's credential-request resolution endpoint), broadcast the terminal state to all paired clients, reject duplicate submissions, and mark pending requests `stale` on work stop, Bot cancellation, or daemon restart.
- When a credential is missing, ask the user to review the **Credential Vault** in **Desktop Settings**. For an expired or evicted **Ephemeral Secret**, the Bot can raise a fresh **Credential Request** during interactive work. The previous request stays settled and its handle retains its original lifetime.
- The Agent Daemon can retry transient failures on verified `GET`/`HEAD` calls within a bounded budget and rechecks credential revisions before dispatch. A credentialed operation requiring per-use approval needs a fresh decision for each invocation.
- Authenticated `POST`, `PUT`, `PATCH`, and `DELETE` requests and credentialed shell calls reserve a durable side-effect guard at dispatch. A concurrent matching call returns `already_running`. The first match against an unresolved outcome returns `outcome_unknown` so the Bot can verify external state or consult the user in Chat. If the Bot invokes the matching operation again, show a mandatory **Approve once** / **Deny** prompt with an unknown-outcome warning. For `desktop_shell`, present that prompt natively on the **Target Device**. Approving checks credential revisions and one-time credential lifetime again before atomically replacing the unknown guard at dispatch. A denied or stale decision leaves the unknown guard in place.
- Successful mutating operations leave bounded, secret-free receipts until their Turn or **Scheduled Task** **Run** succeeds. Continuations and reruns use these receipts to avoid silently repeating changes that already took effect. [Autonomous recovery spec](conversational-timeline-and-status.md#autonomous-retry-side-effect-guards-effect-receipts-and-context-compaction)
- **Scheduled Tasks and read-only Runs**:
  - Add `vault_list` to the read-only execution permission allowlist.
  - Permit `http_request` inside read-only **Runs** **only** when the HTTP method is `GET` or `HEAD`; any mutative method (`POST`, `PUT`, `PATCH`, `DELETE`) returns `READ_ONLY_REFUSAL`.
  - Unattended **Scheduled Task** **Runs** deliberately diverge from interactive approval waiting for credentials: invoking `request_credential`, invoking `http_request` on a credential with `require_approval_on_use = true`, or invoking shell credential delivery in an unattended Run fails the tool call immediately with a structured refusal message, emits an `actionable_failure` **Device Notification**, and guides the user to add or adjust the credential in **Desktop Settings** before rerunning the **Scheduled Task**.

### Desktop UI and A2UI boundary

- Render **Credential Request** cards inline in the **Conversation** using Metheus's native shadcn/Base-UI form components:
  - Render Bot-authored `label`, `reason`, and `url` strictly as **untrusted plain text** (`whitespace-pre-wrap` + truncation, no Markdown rendering, no linkification beyond the single validated `https://` `url` showing its full host with `rel="noopener noreferrer nofollow"` and never auto-opened).
  - Display a high-contrast destination banner directly above **Submit** showing the exact `allowed_hosts` (editable by the user) and persistence mode ("Will save to Credential Vault" vs "One-time use only — expires after this task or 10 minutes", with an optional override control).
  - Mask all `secret: true` inputs, display plain inputs for `secret: false` fields with an explicit *"Visible to Bot"* badge, allow selecting an existing compatible **Vault Credential** instead of retyping, and provide **Submit** / **Decline** actions.
  - POST directly to the daemon's write-only resolution endpoint and clear form state immediately on submission.
  - After fulfillment, show the saved credential name or **Used once** according to the resolved persistence.
- Add a **Credential Vault** section to **Desktop Settings** (searchable via the existing Settings search bar):
  - List saved **Vault Credentials** with name, kind, `allowed_hosts`, `last_used_at`, and approval badge, plus a brief notice that metadata is visible to the model provider.
  - Support creating a new entry (API Token, Login, Custom Key-Value), editing metadata (`name`, `description`, `allowed_hosts`, `require_approval_on_use`, `allow_in_query`), partial secret rotation (overwriting individual secret fields without revealing existing values), and deleting an entry.
- Keep **Credential Requests** strictly decoupled from **A2UI** (`a2ui-project/a2ui`): any future adoption of A2UI for diversified **Bot** outputs runs on an independent rendering track and never wraps, generates, or intercepts **Credential Request** form submissions.
- Update the [Daemon directory layout](daemon-directory-layout.md) and Agent Daemon guide alongside implementation to reflect **Vault Credentials** in `metheus.sqlite3` and the new HTTP/tool routes.

## Testing Decisions

### Primary test seam

Use Metheus's existing **spawned-process client-to-Daemon HTTP/SSE integration harness** (spawning the daemon executable with isolated absolute `HOME`/`USERPROFILE`/`TMPDIR`, a scripted model provider, local loopback `http://127.0.0.1:<port>` mock upstream servers using explicit loopback `http://` bindings, a simulated paired desktop tool channel, and existing `assert_secret_free` log verification). Follow the prior art in the daemon's `conversation` test suite (host tools, desktop tools, MCP, provider settings, web search, and scheduled tasks).

To test the 10-minute **Ephemeral Secret** TTL and HTTPS-specific transport checks deterministically through this seam, expose a minimal test-only TTL configuration knob (e.g., an internal test override or constructor-injected clock for unit/harness checks) and use loopback `http://127.0.0.1:<port>` bindings for mock upstreams (plus targeted transport tests for HTTPS-only enforcement, DNS pinning, and redirect rejection).

Good tests assert only externally observable behavior:
- Outbound HTTP requests actually received by mock upstream servers (headers, body, host, absence of forwarded secrets on cross-host redirects, proxy bypass).
- Daemon HTTP API responses, SSE event streams, **Message History**, **Observational Memory**, tool outputs, and `RUST_LOG=trace` logs via `assert_secret_free`.
- SQLite persistence across daemon restarts, revision staleness rejections, ephemeral handle eviction on scope end or TTL expiry, and temp-file isolation/cleanup on disk.

### Secondary test seams

- **Desktop frontend Bun tests**: verify conversation session SSE handling for `credential_request` (`pending` → `fulfilled` / `declined` / `stale`), cross-Bot catch-up via `GET /bots/{bot}/credential-requests?status=pending`, plain-text rendering of Bot-authored card text, and write-only Settings / form submission payloads (clearing sensitive state immediately after submit).
- **Native desktop verification**: exercise the inline **Credential Request** card, **Desktop Settings → Credential Vault** CRUD/partial rotation flow, and `desktop_shell` two-phase local approval dialog in the Tauri development window (`mise run dev`).

### Acceptance cases

1. **Settings write-only CRUD, partial rotation, and persistence**: Create one API Token, one Login, and one Custom Key-Value **Vault Credential** in **Desktop Settings**. Verify that creating an API Token or Login with an empty binding, or removing its last binding, is refused. Verify that a Custom credential can be saved without a binding. Restart the **Agent Daemon** and reconnect a paired client. Verify all metadata, `revision`, `allowed_hosts`, and `secret: false` values (such as Login username) persist, `secret: true` fields are never returned by any GET endpoint, rotating only `password` on a multi-field Login preserves `totp_secret` while bumping `revision`, and deleting an entry prevents further use.
2. **Daemon-side HTTP injection, response caps, and best-effort scrubbing**: Have a Bot list vault metadata (`vault_list`), pick a saved API Token bound to a local loopback `http://127.0.0.1:<port>` mock server, and invoke `http_request`. Verify that the model-facing request uses the handle and placeholder in place of the secret, the upstream receives the real secret in the requested header/body, and `last_used_at` updates. Verify that oversized responses are truncated and labeled `untrusted_content`, and that the tested raw, URL-encoded, and Base64 echoes are scrubbed before reaching the Bot. Verify that the daemon-generated request records, **Conversation** events, **Message History**, **Observational Memory**, and `RUST_LOG=trace` logs exclude those test secret values (`assert_secret_free`).
3. **Hard `allowed_hosts` grammar, DNS pinning, proxy bypass, placeholder constraints, and redirect blocking**: Verify rejection of empty HTTP bindings, global `*` wildcards, apex and multi-label matches on `*.internal.corp`, label-substring bypass (`evilapi.github.com`), mismatched port, URL userinfo, public plaintext `http://`, cloud metadata IP (`169.254.169.254`), placeholders in host/path/query (when `allow_in_query = false`), recursive `{{secret:...}}` expansion, CRLF header injection, undeclared handles, `HTTP_PROXY` hijacking, and `302` cross-host redirects. Verify valid exact host, single-label subdomain, and explicit `http://127.0.0.1:<port>` loopback bindings succeed.
4. **Server-enforced `fields[].secret`, phishing visibility, abuse limits, and no silent Bot mutation**: Verify a Bot calling `request_credential` with `secret: false` on `login.password` is rejected, unknown custom fields default to `secret: true`, invalid `url` (non-`https://`) or >8 fields or a second concurrent pending request per Bot is rejected, card text renders as plain text, and no Bot tool exists to silently edit, rotate, delete, or widen `allowed_hosts` on any **Vault Credential**.
5. **In-chat Credential Request (Bot-decided persistence, override, existing picker)**: Trigger `request_credential` with `persistence: "vault"` and another with `persistence: "ephemeral"`. Verify the first saves to SQLite and survives daemon restart and the second stays memory-only. Both return an opaque handle, resolved persistence, actual `allowed_hosts`, and only `secret: false` field values. Verify the user can override persistence, edit host bindings, or pick an existing compatible credential. Refuse saving a new API Token or Login with empty `allowed_hosts`, including after switching from `ephemeral` to `vault`. Allow an empty binding for an **Ephemeral Secret** and refuse its use over HTTP.
6. **Multi-client sync, cross-Bot catch-up, decline, and `stale` handling**: Connect two paired clients (client A viewing a different Bot, client B viewing the originating Bot). Raise a **Credential Request** and verify client A receives an addressable `device_notification` with `bot` and `requestId` and can fetch the pending request via `GET /bots/{bot}/credential-requests?status=pending`. Submit from client B and verify client A transitions to `fulfilled` and duplicate submissions are rejected. Repeat with decline, work stop, and daemon restart while pending; verify decline returns cleanly and stop/restart marks pending requests `stale`.
7. **Ephemeral Secret lifecycle (Turn/Run scope, inline Subagent inheritance, detached denial, TTL)**: Supply an **Ephemeral Secret** during a Turn. Verify multiple calls and an inline **Subagent** spawned by that Turn can use the handle, while a detached background task or concurrent unrelated **Conversation**/**Bot** is rejected. Verify the handle becomes invalid immediately when the Turn ends, when stopped, when the test TTL expires, or after a daemon restart (while an already in-flight HTTP call finishes normally).
8. **Per-credential approval toggle, revision staleness, and multi-credential atomicity**: Enable `require_approval_on_use` on a **Vault Credential**. Verify `http_request` pauses for manual approval showing credential label, method, and target host, proceeds on approval, and aborts on denial. Edit or delete the credential in Settings while approval is pending and verify the approval is rejected as stale without dispatching. Reference two credentials in one `http_request` where the second fails host validation and verify the entire call is rejected before dispatch.
9. **Command-line temp-file delivery (`shell` and two-phase `desktop_shell`)**: Attach an **Ephemeral Secret** (and separately a stored **Vault Credential**) to daemon-host `shell` (`host_tools_enabled = true`) and paired `desktop_shell`. Verify: (a) even with **Bot Approval Rules** set to `Allow without asking` / `Run all`, manual approval is still required with command + credential labels + plaintext warning; (b) for `desktop_shell`, zero secret bytes appear in the pre-approval SSE frame, and denial delivers zero secret bytes; (c) the temp file is created outside **Agent Workspace** and approved desktop scopes (`0600` on Unix; user-private ACL on Windows), readable by the command, and deleted immediately after normal exit, timeout, and cancellation; (d) a leftover file placed in the dedicated secret temp directory is swept on daemon/desktop startup.
10. **Scheduled Task unattended behavior, read-only Runs, and tool retries**: Run a normal **Scheduled Task** using a saved **Vault Credential** (`require_approval_on_use = false`) against an allowed host and verify unattended success. Run a read-only **Scheduled Task** (such as an autonomous task) and verify `vault_list` and `http_request` (`GET`/`HEAD`) succeed while `http_request` (`POST`/`DELETE`) returns `READ_ONLY_REFUSAL`. Trigger a **Run** missing a credential or hitting `require_approval_on_use = true` and verify immediate failure + `actionable_failure` notification without hanging, followed by recovery after adding/updating the credential in **Desktop Settings** and rerunning from **Scheduled Tasks**. Verify a call whose **Ephemeral Secret** has expired instructs the Bot to make a fresh **Credential Request**.

## Out of Scope

- **Payment Cards** (credit/debit card storage, CVV handling, and automated checkout flows).
- **A2UI (`a2ui-project/a2ui`)** integration or general generative Bot UI surfaces (tracked as a separate initiative).
- Per-credential Bot allowlists (`allowed_bots`) or per-credential HTTP method matrices (`allowed_methods`) beyond the global read-only Run `GET`/`HEAD` restriction.
- Bot-initiated credential update/rotation/host-expansion diff cards (all edits happen in **Desktop Settings** in V1).
- Application-level at-rest encryption or OS Keychain master-key management for the **Credential Vault** (deferred behind `VaultStore`).
- External password manager backends such as 1Password, Bitwarden, or Infisical (deferred behind `VaultStore`).
- Transparent local Egress HTTPS MITM proxies for `shell` traffic.
- Browser sidebar / DOM autofill execution (the `login` schema and opaque handle contract are reserved here; browser automation is tracked separately).
- Plaintext secret export, reveal-in-UI controls, or CSV credential import/export.
- Migrating existing **Provider Configuration**, **MCP Connection**, or Web Search credentials into the **Credential Vault**.

## Further Notes

- Architectural rationale and rejected alternatives (A2UI secret routing, V1 vault encryption/Keychain, Egress MITM proxy, Payment Cards, and cross-Bot RBAC) are recorded in [ADR 0022](../agents/adr/0022-credential-vault-boundaries.md).
- At-rest storage intentionally aligns with [ADR 0021](../agents/adr/0021-simplify-daemon-home-and-startup.md); database backups and snapshots of `~/.metheus/metheus.sqlite3` must continue to be handled as sensitive credential material.
- Once this specification is reviewed, it can be published to the `x-metheus/metheus` GitHub issue tracker with a link to this file and broken down into implementation tickets.
