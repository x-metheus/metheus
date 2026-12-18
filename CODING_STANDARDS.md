# Coding Standards

Judgment-call invariants not fully enforceable by CI, types, or tests.

## Shared Behavior

- Trace a production call through each new abstraction. The layer claiming to select a target, authorize an operation or resolve state must own that decision. Flag callers that already made it, pass-through layers with no independent contract, and parallel copies of the same mutable state. Protocol translation, cancellation and lifetime management can each justify a boundary.
- Represent authorization and revocation as typed decisions grounded in authored evidence. For literal commands, define the accepted grammar and how to handle ambiguity in the approved spec, then test those boundaries.

## Connection & Lifecycle Boundaries

- Scope every paired daemon interaction (HTTP, SSE, attachment downloads, Device Notifications, MCP OAuth cleanup, `DesktopTools` approvals) to its originating `ConnectionScope` (`expectedOrigin`, `connectionGeneration`); drop stale-generation results and callbacks instead of falling back to the active generation.
- Touch `~/.metheus/` only on explicit local selection or an existing local pairing.
- Persist and transmit stable identifiers or `Option` from the Agent Daemon (never hardcoded English fallback labels or `0` sentinel timestamps); render localized fallbacks on desktop across all 4 Display Languages.

## Rust Concurrency & Recovery

- Keep synchronous `std::sync::Mutex` lock scopes free of blocking I/O (SQLite transactions, filesystem reads/canonicalization, network I/O, or streaming downloads).
- Prefer typed enums over boolean flags on IPC boundaries.
- Normalize keys identically across live dispatch and migrations for side-effect guards and effect receipts; preserve receipts across `waiting` delegations and rerun handoffs, and clear them symmetrically on every terminal outcome.

## Desktop Frontend

- When a user action depends on independent async data sources, trace different completion orders. Check whether a late response overrides the user's choice, redirects navigation or moves an interactive element the user is about to select.
- Share one confirmation and warning guard across every UI entry point for the same action (update banner, About, protocol block page).
- Fail closed on timeouts or transport errors in destructive or process-stop checks (e.g., probing a Managed Agent Daemon before an update). Fail open for advisory UI hints (e.g., remote protocol `/health` refresh) so verified offline actions stay available.
- Preserve the last confirmed TanStack Query `data` for safety guards (e.g., `settings.data?.active === null`) so failed background refetches never fail open; invalidate cached settings on `provider_unconfigured` signals.
