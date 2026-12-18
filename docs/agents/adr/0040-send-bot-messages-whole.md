# Send Bot messages whole instead of streaming model output

## Status

Accepted for design. Amends [ADR 0028](0028-exclude-tool-activity-from-conversation-timeline.md), which keyed provisional fragments for **Interim Replies**. Follows [ADR 0029](0029-minimum-protocol-version.md) for the protocol change. Amended by [ADR 0044](0044-detach-and-steer-mid-turn-messages.md) to allow buffered upstream provider streaming while keeping client-visible replies strictly whole.

## Decision

A **Bot** should read like a person in a chat: concise, and sending each message once it is written. People do not see each other's text appear word by word, so a **Bot**'s messages should not either. Whole messages also let the **Conversation** animate the user's messages and the **Bot**'s the same way. Each message enters once at a known size, together with any **Bot Questions** and **Bot Cards** in the same reply. Streamed text grows while it is shown, which conflicts with entrance and layout animation and with scroll anchoring.

Upstream provider transport may consume a provider stream inside the **Agent Daemon** connection wrapper to detect stalled generations and support streaming-only gateways (see [ADR 0044](0044-detach-and-steer-mid-turn-messages.md) and [the Bot Steer specification](../../specs/bot-steer-interruption.md#bs-05-buffered-upstream-model-transport)), but incomplete output is never forwarded to clients or executed as partial tool calls.

Reply text reaches clients only as committed messages. Each **Interim Reply** still commits when its model step is accepted, and appears whole. **Activity Status**, the **Bot Avatar**, and daemon-authoritative pending-message feedback ([ADR 0044](0044-detach-and-steer-mid-turn-messages.md)) communicate progress before a message appears. Provisional reply fragments, discards, and settlement leave the daemon and the client. The protocol drops their fields and events once a release raises the minimum versions under ADR 0029.

## Considered Options

- **Keep client-visible streaming.** Rejected. Text that types itself out reads as machine output rather than a message. A growing message cannot share the entrance animation of the user's messages, and it arrives apart from the **Bot Questions** and **Bot Cards** that [ADR 0032](0032-native-questions-and-a2ui-bot-cards.md) already holds until the reply commits.
- **Force non-streaming `stream: false` upstream.** Initially adopted to avoid streaming machinery, then replaced under [ADR 0044](0044-detach-and-steer-mid-turn-messages.md) with daemon-buffered upstream streaming so stalled providers and streaming-only gateways can be detected without brittle short total timeouts.
- **One-shot only for visible replies.** Rejected because background calls would need a second code path, with no benefit to the user.

## Consequences

- Clients see nothing from a model step until it finishes. Long generations rely on **Activity Status**, the **Bot Avatar**, and authoritative pending-message feedback ([ADR 0044](0044-detach-and-steer-mid-turn-messages.md)) to show progress.
- A failed completion attempt publishes no partial reply, so retries never have half-written text to reconcile. Interim Replies committed earlier in the turn remain durable.
- When steering replaces an uncommitted model step that is still running ([ADR 0044](0044-detach-and-steer-mid-turn-messages.md)), its whole result is discarded before entering history, like a person rewriting a message they had not sent.
- Metheus has no Stop control in the **Conversation**. Interrupting work, such as cancelling from a **Computer Help Request** or quitting an app-bound daemon, drops the running step.
- Buffering upstream provider streams inside the daemon lets stalled connections fail through the retryable infrastructure-failure path while keeping clients strictly on whole committed messages.
