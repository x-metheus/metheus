# Spec: Whole Bot messages and Conversation motion

[Metheus glossary](../../GLOSSARY.md#language) · [ADR 0040](../agents/adr/0040-send-bot-messages-whole.md) · [ADR 0028](../agents/adr/0028-exclude-tool-activity-from-conversation-timeline.md) · [ADR 0032](../agents/adr/0032-native-questions-and-a2ui-bot-cards.md) · [ADR 0029](../agents/adr/0029-minimum-protocol-version.md)

## Problem Statement

A **Bot**'s reply text streams into the **Conversation** fragment by fragment, while its **Bot Questions** and **Bot Cards** appear only when the reply commits. Text that types itself out reads as machine output rather than a message from a person. A message that keeps growing also cannot share an entrance animation with the user's own messages, and it conflicts with layout animation and scroll anchoring.

Motion in the desktop is inconsistent elsewhere too. Only icons and the **Bot Avatar** animate. Messages, the **Activity Status** and **Bot Cards** change abruptly. Easing values are hard-coded in each component. Three separate mechanisms decide whether to reduce motion: icons follow the OS preference, avatars follow a **Desktop Settings** switch, and the status shimmer follows a CSS media query.

## Solution

- **Whole messages.** Every model call is one non-streaming completion request (ADR 0040). Reply text reaches clients only as committed messages. Each **Interim Reply** and final reply appears whole.
- **One motion system.** Shared easing and duration tokens, one **Desktop Settings** choice of Full, Reduced or Off, and one place that combines it with the OS preference.
- **Message motion.** The user's messages and the **Bot**'s messages enter the same way when they arrive live. The **Activity Status** hands over to the arriving message without a gap.
- **Bot Card motion.** A card enters with its reply. When it is updated in place, changed values move to their new state instead of jumping. Charts draw in and show a readout on hover.

## User Stories

### Whole messages

1. As a **Bot** user, I want each **Bot** message to appear complete, as a message from a person would, so that the **Conversation** reads like a chat and not like generated output.
2. As a **Bot** user, I want a reply's text, **Bot Questions** and **Bot Cards** to appear together, so that I never act on half of a reply.
3. As a **Bot** user, I want an **Interim Reply** to appear whole when the **Bot** sends it and the **Bot** to keep working afterward, so that long tasks still feel responsive.
4. As a **Bot** user, I want the **Activity Status** and the **Bot Avatar** to show that the **Bot** is working until its message appears, so that I never wonder whether it stalled.
5. As a **Bot** user, if I send a new message while the **Bot** is still writing, I want it to take my message into account without any partial text appearing and disappearing.
6. As a **Bot** user, I want a provider failure to show the existing error and **Retry**, never a half-written reply.

### Motion setting

7. As a desktop user, I want one **Desktop Settings** choice for motion (Full, Reduced or Off) that applies to the whole app, including **Bot Avatars**, so that I control motion in one place.
8. As a desktop user with the OS "reduce motion" preference on, I want Metheus to reduce motion even when the app setting is Full.
9. As a desktop user who had turned off avatar animation, I want that choice to carry over as Reduced.

### Message motion

10. As a **Bot** user, I want my message to enter the **Conversation** smoothly when I send it, and to stay in place without animating again when the **Agent Daemon** confirms it.
11. As a **Bot** user, I want a **Bot** message to enter the same way mine do, with its **Bot Questions** and **Bot Cards** following in order.
12. As a **Bot** user, I want the **Activity Status** to give way to the arriving message in one motion, and to change its phrase smoothly while work continues.
13. As a **Bot** user, I want messages that were already there (on opening a **Conversation**, loading earlier messages, reconnecting or switching **Bots**) to appear without animation, so that the screen never fills with moving content.
14. As a **Bot** user, I want the view to stay pinned to the newest message while it enters when I am already at the end.
15. As a **Bot** user, I want approvals, **Credential Requests** and **Computer Help Requests** that arrive live to enter the same way as messages.

### Bot Card motion

16. As a **Bot** user, when a **Bot** updates a card in place, I want metrics and progress to move from their old values to their new ones and changed values to be briefly highlighted, so that I can see what changed.
17. As a **Bot** user, I want table rows to move to their new positions when I sort or filter or when the card updates, and rows that are added or removed to fade, so that I can follow a record.
18. As a **Bot** user, I want a chart to draw in when its card first arrives live and to move to new values when it updates.
19. As a **Bot** user, I want to point at a chart and read the value and label at that position.
20. As a **Bot** user, I want submitting, settling, withdrawing and draft-conflict changes on a card to resize and change state smoothly rather than jump.

## Implementation Decisions

### Delivery order

1. Whole messages: the daemon and the client together.
2. Motion foundation, in parallel with 1.
3. Message motion, after 1 and 2.
4. Bot Card motion and the chart readout, after 2.

### Whole messages (ADR 0040)

- Wrap the handler once in `model_connection()` in `crates/agent/src/agent/providers.rs`, where every built-in and Responses connection is built. The wrapper rewrites `EffectKind::Completion { stream: true }` to `stream: false` and passes everything else through. Rig 0.47.1's kernel always asks for a stream (`rig-ecs` `stage.rs`), but it accepts a whole `Reply::Outcome` (`rig-core` `Reply::into_stream`). All model calls are covered: **Bot** turns, **Subagents**, **Scheduled Task** **Runs**, and memory and summary calls.
- Delete the `stream_deltas` system, the `streamed` flag on the reply turn, fragment publishing (`publish_fragment`), provisional bookkeeping in the store, `discard_reply_segment` and `settle_provisional`. Keep `ReplySink`, because committed records still fan out through it. `commit_interim_replies` is unchanged.
- Replace `StreamProgress` and `TurnFailure::StreamTruncated`: every model failure now happens before output. Stop writing `TurnStreamTruncated`. Keep the code readable, because earlier failure notices may hold it.
- When steering replaces a running model step, its result is discarded with no client event.
- Add no request timeout and no streaming fallback. A provider that only streams, or a gateway that drops idle connections, fails through the existing infrastructure-failure path.

### Protocol compatibility (ADR 0029)

- **What must survive:** persisted messages, **Interim Replies** and failure notices, including `TurnStreamTruncated`.
- **Which versions interoperate:** a new daemon with a protocol-15 desktop, and a new desktop with a protocol-15 daemon. No version needs raising.
  - The new daemon stops sending `fragment`, `fragment_snapshot` and `fragment_discarded` events, and sends an always-empty `provisional` list in the **Conversation Snapshot** so older desktops keep parsing it.
  - The new desktop stops reading `provisional` and drops those events. Its SSE reader already ignores unknown events without an `id`. Against an older daemon, text then appears when the reply commits.
- **What can be removed later:** the `provisional` snapshot field, `ReplyFragment`, `ReplySegment` and the three event names, when a later release raises both minimum versions.

### Motion foundation

- A single desktop module owns the motion tokens: three durations, an enter ease, an exit ease and one spring for the `motion` library. CSS custom properties in `index.css` carry the same values for Tailwind classes. Replace the hard-coded `cubic-bezier` values in components with these tokens.
- **Desktop Settings** gains **Motion**: Full, Reduced or Off. It replaces "Animate Bot avatars" in `appUiStore` and General Settings. If the new key is missing, a stored `metheus.animateBotAvatars=false` becomes Reduced. Add the labels to every catalog under `lib/i18n`.
- The effective level is the stricter of the setting and the OS `prefers-reduced-motion`. It is applied in one place:
  - `MotionConfig` at the app root;
  - a `data-motion` attribute on the root element for CSS, with a Tailwind custom variant;
  - `useIconMotion` and `useBotAvatarMotion`.
- The levels behave as follows:
  - **Full** animates everything below.
  - **Reduced** keeps opacity changes only: no movement, number tweens or chart drawing, and avatars use `static` motion.
  - **Off** removes transitions entirely.

### Message motion

- Only items that arrive live animate. Snapshot loads, earlier pages, reconnect catch-up and **Bot** switches render without entrance. The live-or-replayed distinction comes from the existing `caught_up` boundary in `conversationSession`.
- The entrance uses only opacity and transform, so an item takes its final height in the first frame and the scroller's anchoring and autoscroll stay correct. Bot Questions and Bot Cards in the same reply follow the text in order, with a short shared stagger.
- A pending user message keeps its `message.id` key when it is committed. Its move into the timeline is a layout transition, never a second entrance.
- The `streaming-reply` item now holds only the **Activity Status**. Its exit and the arriving message's entrance start in the same frame. A phrase change crossfades in place.
- The avatar no longer derives `replying` from provisional text in `conversationActivity`. It shows the working pose until the message lands, then plays the existing `done` cue. The avatar package is unchanged.

### Bot Card motion

- All motion is client-side, in the Metheus components that render the catalogs. Nothing is added to the A2UI catalogs, `show_card` or card storage. The model cannot request or influence motion (ADR 0032).
- **Revision updates:** the card keeps the previous rendered data model for each component and compares it with the new one.
  - `Metric` and `Progress` tween numeric values.
  - A changed value gets a short highlight.
  - `Table` rows animate their layout keyed by the stable record key the card already requires. Unkeyed rows simply re-render.
- **Chart:** a draw-in on the first live mount only. On an update with the same point labels, points move to their new positions; otherwise the chart crossfades.
- **Chart readout:** on pointer hover, a crosshair and a label/value readout appear at the nearest point. They are `aria-hidden`; keyboard and screen-reader users keep the existing focusable value list.
- **State changes:** submitting, settled, withdrawn, removed-field and draft-conflict changes use layout transitions on the card.

## Testing Decisions

Test behavior at the existing seams. Child tickets carry behavior-level acceptance criteria and keep existing checks passing. The scenarios below run once all children land.

- **Daemon** (`crates/agent/src/agent/conversation/tests.rs`, fake provider):
  - the provider receives non-streaming requests for turns, **Subagents** and summaries;
  - a mixed text and tool turn commits its **Interim Reply** and final reply whole, with no fragment events;
  - steering mid-step emits no discard;
  - a transport failure maps to the provider-unavailable failure, never `TurnStreamTruncated`;
  - the snapshot's `provisional` list is empty.
- **Protocol** (`crates/protocol/tests/conversation.rs`): the snapshot still serializes `provisional`. Existing `TurnStreamTruncated` notices still decode.
- **Client** (`apps/metheus/tests/conversation-sync.test.ts` and component tests):
  - fragment events from an older daemon are ignored, and the reply appears at commit;
  - entrance runs only for live items;
  - a committed pending message does not enter again;
  - the setting migration and the stricter-of rule for Reduced and Off;
  - Bot Card value tweens, keyed row reordering, and the chart readout's nearest-point selection.
- **Manual, pre-merge:** watch a multi-step turn with an **Interim Reply**, a **Bot Question** and an updated **Bot Card** in `mise run dev` at Full, Reduced and Off, and record it.
- Re-run #385 (accessibility and narrow layouts) and #390 (live reply evaluation, including time to usable output) against the revision after this spec lands. Both stay open as release checks for spec #367.

## Out of Scope

- Model-authored motion or animation data (Lottie, SVG, CSS, video) in replies or **Bot Cards**.
- A Stop control in the **Conversation**.
- A streaming fallback or per-provider streaming setting.
- Agent cursor or click overlays on the **Bot Screen**, and GIF or video replay of **Bot** work.
- New animation libraries. Use the existing `motion` dependency.
- Removing the deprecated protocol fields before a release raises the minimum versions.
