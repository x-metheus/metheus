# Isolate Credential Vault secrets at the Agent Daemon execution boundary

## Status

Proposed. Extends [ADR 0018](0018-route-tools-through-agent-daemon.md) and [ADR 0021](0021-simplify-daemon-home-and-startup.md).

## Decision

Keep the **Credential Vault** as an **Agent Daemon**-level store shared across **Bots** and strictly separate from Provider, MCP, and Web Search infrastructure keys. Separate runtime model-blindness from at-rest storage:

- **Runtime isolation (zero plaintext to the model)**: **Bots** can inspect non-sensitive metadata and `secret: false` field values (such as a login username), invoke **Vault Credentials** or memory-only **Ephemeral Secrets** through controlled injectors, and raise **Credential Requests**, but never see `secret: true` values in prompts, **Message History**, **Observational Memory**, tool outputs, or logs. **Bots** cannot silently mutate, overwrite, delete, or widen `allowed_hosts` on any **Vault Credential**.
- **Controlled consumption channels**: Primary injection runs inside **Agent Daemon**-controlled executors—starting with an authenticated HTTP tool enforcing mandatory, non-wildcard `allowed_hosts` bindings, HTTPS by default (allowing explicit `http://` only for bound local/private hosts), no cross-host credential forwarding on 3xx redirects, and response scrubbing—while reserving the same handle contract for future browser autofill. Command-line delivery (`shell` and paired `desktop_shell` over authenticated HTTPS) is restricted to **Ephemeral Secrets** or single-use explicitly approved credentials written to a `0600` temporary file deleted immediately on exit with best-effort output scrubbing; stored **Vault Credentials** are never silently exported to `shell`.
- **Trusted write-only capture, decoupled from A2UI**: **Credential Requests** use a dedicated **Agent Daemon**-defined typed protocol reusing the approval pause/resume SSE+HTTP lifecycle and native client form components, with submissions written directly to the daemon vault endpoint rather than routed through LLM-authored or generic generative UI (`a2ui`) agent loops. **Desktop Settings** is strictly write-only (metadata view, overwrite/rotate, and delete only; no plaintext-read HTTP API).
- **At-rest storage**: Continue [ADR 0021](0021-simplify-daemon-home-and-startup.md)'s personal-host storage model—storing **Vault Credentials** in `metheus.sqlite3` under OS `0600` permissions while keeping **Ephemeral Secrets** memory-only (scoped to the current work/Run with a 10-minute hard TTL)—behind a `VaultStore` storage abstraction so OS Keychain-backed encryption or external password managers (e.g., 1Password) can be added later without changing callers.
- **Default availability within hard bounds**: Stored **Vault Credentials** are usable by default within their bound `allowed_hosts` (including unattended **Scheduled Task** **Runs**), with an optional per-credential approval switch (off by default). Unattended **Scheduled Task** **Runs** fail fast with an `actionable_failure` notification if a required credential is missing rather than hanging indefinitely.

## Considered Options

- **Route Credential Requests through A2UI (`a2ui-project/a2ui`)**: Rejected for secret capture because A2UI's standard model lets the LLM author surfaces and loops submitted data back to the agent (`userAction`/`sendDataModel`), inverting the trust boundary. A2UI remains an independent track for general diversified **Bot** outputs.
- **Add vault-specific AEAD encryption + OS Keychain key management in V1**: Deferred because at-rest encryption is orthogonal to runtime model-blindness and complicates headless remote Linux daemons and unattended **Scheduled Tasks**; keeping a `VaultStore` trait preserves an upgrade path.
- **Transparent local Egress HTTPS MITM proxy for `shell`**: Deferred for V1 due to TLS certificate-chain and proxy operational complexity; explicit `0600` temp-file delivery covers immediate CLI needs without silently exposing stored **Vault Credentials**.
- **Include Payment Cards in V1**: Deferred because checkout flows lack reliable model-blind injection across arbitrary sites and carry direct financial risk.

## Consequences

- **Database backup and same-user shell boundary**: As noted in [ADR 0021](0021-simplify-daemon-home-and-startup.md), `metheus.sqlite3` (and its WAL/SHM sidecars) must be treated as sensitive secret material on disk, and same-OS-user `shell` access on the daemon host remains outside the at-rest file boundary until an optional Keychain or external vault backend is configured.
- **Mandatory host binding**: HTTP and Login **Vault Credentials** must specify concrete `allowed_hosts` entries (no `*` wildcard); any host expansion requires explicit user confirmation or an edit in **Desktop Settings**.
- **Two-track UI evolution**: Future adoption of A2UI for rich **Bot** outputs will coexist alongside—never wrap or intercept—the trusted write-only **Credential Request** submission path.

[Credential Vault specification](../../specs/credential-vault.md)
