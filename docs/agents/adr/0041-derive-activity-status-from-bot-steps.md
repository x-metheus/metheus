# Derive Activity Status from what the Bot is doing

## Status

Accepted for design. Amends [ADR 0028](0028-exclude-tool-activity-from-conversation-timeline.md), which had the **Bot** set its **Activity Status** through a `set_status` tool. Follows [ADR 0029](0029-minimum-protocol-version.md) for an additive protocol change and [ADR 0039](0039-separate-avatar-definitions-from-agent-state.md) for avatar states.

## Decision

The **Activity Status** describes what the **Bot** is doing right now, and the **Agent Daemon** already knows that. It updates the status itself whenever a step starts:

- while a model request is in progress, the status is *thinking*;
- when a tool call starts, the status changes to a kind derived from that tool, such as *searching* or *using an app* (by its user-facing name).

Tools that can keep the user waiting also accept an optional `purpose`. The **Bot** writes this short phrase as part of the call itself, in the **Conversation**'s language, and the status shows it while the call runs. Clients localize the derived kinds, and the **Bot Avatar** takes its pose from the same kind.

The status changes only when a step starts. A wrong phrase lasts no longer than the call it belongs to, and the status can never describe one thing while the **Bot** does another. **Interim Replies** remain the place for substantive progress.

## Considered Options

- **Keep `set_status` and load it as a Core Tool.** Rejected. The phrase is separate from the work, so it goes stale while the **Bot** moves on. Models often skip the extra call (users saw only the generic fallback), and each update costs an extra tool round. Without streaming ([ADR 0040](0040-send-bot-messages-whole.md)), a status set inside a step appears only after that step's work has started.
- **Derived kinds only.** Rejected as too generic for long tool calls. The optional `purpose` adds specificity at no extra round trip, as Claude Code's per-command `description` does.
- **Model-written text only.** Rejected because a model that omits it would leave only the generic fallback.

## Consequences

- `set_status`, its prompt guidance and its Tool Discovery entry are removed. Interim-text echo suppression compares against `purpose` instead.
- The status protocol gains a kind and an optional app name. Protocol-15 desktops ignore them: they show the `purpose` text when one is present and the generic fallback otherwise.
- A `purpose` is model-written text. It is scrubbed for secrets and length-limited exactly as `set_status` phrases were.
- **Scheduled Task** turns still never touch the interactive status, and clients still hide it while user input is pending.
