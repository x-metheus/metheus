# Steer mid-turn Bot messages by detaching waits and replacing uncommitted thinking

## Status

Accepted for design. Amends [ADR 0032](0032-native-questions-and-a2ui-bot-cards.md) and [ADR 0040](0040-send-bot-messages-whole.md). Detailed Phase 1 requirements, protocol contract, and delivery order live in [the Bot Steer specification](../../specs/bot-steer-interruption.md); historical community and codebase investigation lives in [the research note](../research/bot-steer-interruption.md).

## Decision

Metheus lets users supplement, correct, or stop work in ordinary chat while a **Bot** is busy, without adding a Stop button or manual Queue/Steer controls. The **Agent Daemon** preserves already-dispatched external effects and committed replies, replaces only eligible uncommitted model thinking, detaches open waits without cancelling background **Subagents**, and lets the root **Bot** decide the next action from the complete ordered user context.

**Card Responses** carry distinct execution and authorization provenance, so they run in dedicated turns scheduled by the **Agent Daemon** rather than steering into an active chat turn. Whether an ordinary user message is still awaiting its first model dispatch and which human requests directly block the foreground turn are determined authoritatively by the **Agent Daemon** (Protocol 19), not inferred heuristically by the desktop client.

## Considered Options

- **Add a Stop button and explicit Queue/Steer UI toggles.** Rejected. Breaks the chat-native **Conversation** model ([ADR 0040](0040-send-bot-messages-whole.md)) and still fails to separate natural mid-turn corrections from context additions.
- **Route mid-turn messages through a separate fast classifier model.** Rejected. False positives kill valid background work, false negatives miss wrong writes, and single-model deployments may not have a fast side model.
- **Use Rig's `DeliveryMode::Queue` to isolate Card Responses or cross-device inputs.** Rejected. In Rig 0.47.1, `Queue` continues the same turn via `carry_on`, can reorder behind later `Steer` messages, swallows unpublished final replies, and provides no turn or permission isolation.
- **Keep `stream: false` with a fixed total model timeout.** Rejected. Either cuts off legitimate slow reasoning or takes too long to detect stalled providers and streaming-only gateways.
- **Auto-cancel pending approvals whenever the user types in chat.** Rejected. Breaks questions about the pending action and races with SQLite approval commits and dispatch reservations.
- **Infer pending-message and blocking-request hints on the desktop from existing `Work.status` and `waitingForUser`.** Rejected. `running` precedes actual model start (e.g., during memory snapshot holds), manual retries re-queue old messages, and `waitingForUser` mixes background **Subagent** approvals with root blockers.
- **Replace `mask_superseded` with append-only correction instructions for prompt caching.** Rejected. Risks leaking obsolete facts into corrected answers; cache scope narrowing stays deferred to a separate measured research track.

## Consequences

- Phase 1 ships with a single additive protocol bump (Protocol 19, keeping minimum supported versions at 15 under [ADR 0029](0029-minimum-protocol-version.md)) and targets zero changes to locked Rig 0.47.1 (contingent on verifying same-frame `Correction` gating in tests).
- Explicit user revocations in a multi-message turn take precedence over `Allow Without Asking` and `Run All` bypasses, while ordinary authorization uncertainty keeps existing rule behavior.
- Phase 1 covers waiting on **Subagents** (`wait`) and uncommitted thinking; detaching foreground approvals, long root `shell` commands, **Computer Help Requests**, and **Credential Requests** is deferred to a separate Phase 2 detached-work lifecycle specification.
- Cancelled in-flight model attempts cannot guarantee immediate upstream stop or zero billing and are accounted as `unknown` usage rather than `0`.
