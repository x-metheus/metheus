# Coding Standards

Judgement-call standards enforced during code review (`.agents/skills/code-review/SKILL.md`). Deterministic checks belong in CI, type definitions, or tests rather than here.

## Connection-Generation Isolation (ADR 0027)

- Scope every paired daemon interaction—HTTP, SSE, attachment downloads, Device Notification payloads/clicks, MCP OAuth cleanup, and `DesktopTools` approval gates—to its originating `ConnectionScope` (`expectedOrigin`, `connectionGeneration`).
- Reject or drop stale-generation results and callbacks on both Rust and TypeScript sides; never fall back to the active generation when cleaning up an earlier session.
- Keep device bearer tokens and native credentials out of WebView JS, logs, and `Debug` output.

## Local Daemon Lifecycle & Wire Contracts (ADR 0025, ADR 0026)

- Keep `/health` and `protocol_version_mismatch` frozen; put lifecycle/internal probes on dedicated loopback-only authenticated `/internal/*` routes.
- Track unpaired Step 1 onboarding launches separately from `saved_instance` so `app-bound` exit cleans up failed onboarding launches without stopping a previous local daemon after disconnect or a remote switch.
- Propagate coded lifecycle read/write errors to the UI instead of collapsing them into legacy `mode: None`.
- Touch `~/.metheus/` only on explicit local selection or an existing local pairing.

## Rust Concurrency & Errors

- Follow [rust-best-practices](.agents/skills/rust-best-practices/SKILL.md).
- Keep mutex lock scopes free of blocking I/O (stream attachment downloads to a staged temp file before acquiring the publication lock).
- Treat poisoned internal mutexes as fatal invariant failures (`.expect(...)`), not recoverable IPC errors.
- Redact request bodies and credentials in manual `fmt::Debug` implementations; prefer typed enums over boolean flags on IPC boundaries.

## Desktop Frontend & i18n

- Preserve the last confirmed TanStack Query `data` for safety guards (e.g., `settings.data?.active === null`) so failed background refetches never fail open; invalidate cached settings on `provider_unconfigured` signals.
- Follow shadcn component composition (`CardTitle`, semantic headings) and [docs/i18n.md](docs/i18n.md): use **Agent Daemon** consistently and keep all 4 Display Languages (`en`, `ja`, `zh-Hans`, `zh-Hant`) complete.
