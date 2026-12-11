# Coding Standards

Judgement-call standards enforced during code review (`.agents/skills/code-review/SKILL.md`). Deterministic checks belong in CI, type definitions, or tests rather than here.

## Connection-Generation Isolation (ADR 0027)

- Scope every paired daemon interaction—HTTP, SSE, attachment downloads, Device Notification payloads/clicks, MCP OAuth cleanup, and `DesktopTools` approval gates—to its originating `ConnectionScope` (`expectedOrigin`, `connectionGeneration`).
- Reject or drop stale-generation results and callbacks on both Rust and TypeScript sides; never fall back to the active generation when cleaning up an earlier session.
- Keep device bearer tokens and native credentials out of WebView JS, logs, and `Debug` output.

## Local Daemon Lifecycle & Wire Contracts (ADR 0026, ADR 0029)

- Keep `/health` and `protocol_version_mismatch` frozen; put lifecycle/internal probes on dedicated loopback-only authenticated `/internal/*` routes.
- Track unpaired Step 1 onboarding launches separately from `saved_instance` so `app-bound` exit cleans up failed onboarding launches without stopping a previous local daemon after disconnect or a remote switch.
- Propagate coded lifecycle read/write errors to the UI instead of collapsing them into legacy `mode: None`.
- Touch `~/.metheus/` only on explicit local selection or an existing local pairing.
- Persist and transmit stable identifiers or `Option` from the Agent Daemon (never hardcoded English fallback labels or `0` sentinel timestamps); render localized fallbacks on desktop across all 4 Display Languages.

## Rust Concurrency & Errors

- Follow [rust-best-practices](.agents/skills/rust-best-practices/SKILL.md).
- Keep mutex lock scopes free of any blocking I/O (SQLite transactions, filesystem canonicalization/reads, network I/O, or streaming attachment downloads).
- Use `.expect(...)` on poisoned internal mutexes. [clippy.toml](clippy.toml) bans `PoisonError::into_inner`.
- Redact request bodies and credentials in manual `fmt::Debug` implementations; prefer typed enums over boolean flags on IPC boundaries.
- Normalize keys identically across live dispatch and migrations for side-effect guards and effect receipts; preserve receipts across `waiting` delegations and rerun handoffs, and clear them symmetrically on every terminal outcome (success and terminal failure).

## Desktop Frontend & i18n

- Share one confirmation and warning guard across every UI entry point for the same action, including the update banner, About, and the protocol block page.
- Fail closed on timeouts or transport errors in destructive or process-stop checks, such as probing a Managed Agent Daemon before an update. Fail open for advisory UI hints, such as a remote protocol `/health` refresh, so verified offline actions stay available.
- Preserve the last confirmed TanStack Query `data` for safety guards (e.g., `settings.data?.active === null`) so failed background refetches never fail open; invalidate cached settings on `provider_unconfigured` signals.
- Follow shadcn component composition (`CardTitle`, semantic headings) and [docs/i18n.md](docs/i18n.md): use **Agent Daemon** consistently and keep all 4 Display Languages (`en`, `ja`, `zh-Hans`, `zh-Hant`) complete.
