# Send Bot messages whole instead of streaming model output

## Status

Accepted for design. Amends [ADR 0028](0028-exclude-tool-activity-from-conversation-timeline.md), which keyed provisional fragments for **Interim Replies**. Follows [ADR 0029](0029-minimum-protocol-version.md) for the protocol change.

## Decision

A **Bot** should read like a person in a chat: concise, and sending each message once it is written. People do not see each other's text appear word by word, so a **Bot**'s messages should not either. Whole messages also let the **Conversation** animate the user's messages and the **Bot**'s the same way. Each message enters once at a known size, together with any **Bot Questions** and **Bot Cards** in the same reply. Streamed text grows while it is shown, which conflicts with entrance and layout animation and with scroll anchoring. Every model call is a single non-streaming completion request. The reply is not streamed and then held back until it ends; the provider is never asked to stream.

Rig 0.47.1's ECS kernel always dispatches model calls as `EffectKind::Completion { stream: true }`, with no option to change this. Its handlers may still answer with a whole `Reply::Outcome`, which the kernel accepts as a finished stream (`Reply::into_stream`). Metheus therefore wraps the handler once, where it builds every provider connection, and requests `stream: false`. This covers **Bot** turns, **Subagents**, **Scheduled Task** **Runs**, and memory and summary calls alike.

Reply text reaches clients only as committed messages. Each **Interim Reply** still commits when its model step is accepted, and appears whole. **Activity Status** and the **Bot Avatar** are the only signs of work before a message appears. Provisional reply fragments, discards, and settlement leave the daemon and the client. The protocol drops their fields and events once a release raises the minimum versions under ADR 0029.

## Considered Options

- **Keep streaming.** Rejected. Text that types itself out reads as machine output rather than a message. A growing message cannot share the entrance animation of the user's messages, and it arrives apart from the **Bot Questions** and **Bot Cards** that [ADR 0032](0032-native-questions-and-a2ui-bot-cards.md) already holds until the reply commits.
- **Stream from the provider and reveal the text when it ends.** Rejected. It keeps the streaming machinery while offering nothing the user can see.
- **One-shot only for visible replies.** Rejected because background calls would need a second code path, with no benefit to the user.

## Consequences

- Clients see nothing from a model step until it finishes. Long generations rely on **Activity Status** to show that the **Bot** is working.
- A failed completion attempt publishes no partial reply, so retries never have half-written text to reconcile. Interim Replies committed earlier in the turn remain durable.
- When steering replaces a model step that is still running, its whole result is discarded, like a person rewriting a message they had not sent.
- Metheus has no Stop control in the **Conversation**. Interrupting work, such as cancelling from a **Computer Help Request** or quitting an app-bound daemon, drops the running step.
- Without streaming, a provider sends nothing until the reply is complete. A provider or gateway that only streams, or that drops idle connections during long generations, will fail through the existing infrastructure-failure path. Add no streaming fallback until a supported provider is shown to need one.
