# Spec: Whole Bot messages and Conversation motion

[Metheus glossary](../../GLOSSARY.md#language) · [ADR 0040](../agents/adr/0040-send-bot-messages-whole.md) · [ADR 0041](../agents/adr/0041-derive-activity-status-from-bot-steps.md) · [ADR 0028](../agents/adr/0028-exclude-tool-activity-from-conversation-timeline.md) · [ADR 0032](../agents/adr/0032-native-questions-and-a2ui-bot-cards.md) · [ADR 0029](../agents/adr/0029-minimum-protocol-version.md)

Revised after an independent review by codex/gpt-6.3-astra.

## Problem Statement

A **Bot**'s reply text streams into the **Conversation** fragment by fragment, while its **Bot Questions** and **Bot Cards** appear only when the reply commits. Text that types itself out reads as machine output rather than a message from a person. A message that keeps growing also cannot share an entrance animation with the user's own messages, and it conflicts with layout animation and scroll anchoring.

Without streaming, the **Activity Status** becomes the only sign of progress, but today it almost always shows the generic "Working…". The **Bot** must call `set_status`, a Deferred tool it rarely loads, and a phrase it sets is separate from the work and goes stale.

Motion in the desktop is inconsistent elsewhere too. Only icons and the **Bot Avatar** animate. Messages, the **Activity Status** and **Bot Cards** change abruptly. Easing values are hard-coded in each component. Separate mechanisms decide whether to reduce motion: icons and the avatar engine follow the OS preference, avatars also follow a **Desktop Settings** switch, and CSS uses `motion-safe:` and `motion-reduce:` media variants.

## Solution

- **Whole messages.** Every model completion attempt is one non-streaming provider request (ADR 0040). Reply text reaches clients only as committed messages. Each **Interim Reply** and final reply appears whole.
- **Derived Activity Status** (ADR 0041). The **Agent Daemon** sets the status whenever a step starts: *thinking* during a model request, a kind derived from the tool when a tool call starts, or the **Bot**'s optional `purpose` for that call. The same kind drives the **Bot Avatar**'s pose. `set_status` is removed.
- **One motion system.** Shared tokens for application transitions, one **Desktop Settings** choice of Full, Reduced or Off, and one place that combines it with the OS preference and applies it to CSS, the `motion` library, imperative icon controls, avatars and smooth scrolling.
- **Message motion.** Timeline items that arrive live enter the same way, whoever sent them. The **Activity Status** hands over to the final reply without an empty gap.
- **Bot Card motion.** When a card is updated in place, changed values move to their new state instead of jumping. Charts draw in on live arrival and show a readout on hover.

## User Stories

### Whole messages

1. As a **Bot** user, I want each **Bot** message to appear complete, as a message from a person would, so that the **Conversation** reads like a chat and not like generated output.
2. As a **Bot** user, I want a reply's text, **Bot Questions** and **Bot Cards** to appear together, so that I never act on half of a reply.
3. As a **Bot** user, I want an **Interim Reply** to appear whole when the **Bot** sends it and the **Bot** to keep working afterward, so that long tasks still feel responsive.
4. As a **Bot** user, I want the **Activity Status** and the **Bot Avatar** to show that the **Bot** is working until its message appears, so that I never wonder whether it stalled.
5. As a **Bot** user, if I send a new message while the **Bot** is still writing, I want it to take my message into account without any partial text appearing and disappearing.
6. As a **Bot** user, I want a failed attempt never to show half a reply. A transient failure retries automatically as today; if retries are exhausted, I see the existing error and **Retry**.

### Activity Status

7. As a **Bot** user, I want the status to say what the **Bot** is actually doing right now (thinking, searching the web, using Gmail, operating its computer), so that waiting for a whole message never feels like a stall.
8. As a **Bot** user, I want a long tool call to show the **Bot**'s own short description of it, such as "Finding last week's invoices", in the language of our **Conversation**.
9. As a **Bot** user, I want generic statuses in my **Display Language** and no tool names, credentials or internal details in any status.
10. As a **Bot** user, I want the **Bot Avatar** to look like it is thinking, searching, reading, writing or operating something, matching the status.

### Motion setting

11. As a desktop user, I want one **Desktop Settings** choice for motion (Full, Reduced or Off) that applies to the whole app, including **Bot Avatars**, dialogs, menus and scrolling, so that I control motion in one place.
12. As a desktop user with the OS "reduce motion" preference on, I want Metheus to reduce motion even when the app setting is Full.
13. As a desktop user who had turned off avatar animation, I want that choice to carry over as Reduced.

### Message motion

14. As a **Bot** user, I want my message to enter the **Conversation** smoothly when it appears after I send it, and not to animate again when its work state changes.
15. As a **Bot** user, I want a **Bot** message to enter the same way mine do, together with its **Bot Questions** and **Bot Cards**.
16. As a **Bot** user, I want the **Activity Status** to stay while the **Bot** keeps working after an **Interim Reply**, to change its phrase smoothly, and to give way to the final reply without an empty gap.
17. As a **Bot** user, I want items that were already there (on opening a **Conversation**, loading earlier messages, reconnecting or switching **Bots**) to appear without animation, so that the screen never fills with moving content.
18. As a **Bot** user, I want the view to stay pinned to the newest message while it enters when I am already at the end, and not to move when I have scrolled up.
19. As a **Bot** user, I want approvals, **Credential Requests** and **Computer Help Requests** that arrive live to enter the same way as messages.

### Bot Card motion

20. As a **Bot** user, when a **Bot** updates a card in place, I want numbers and progress to move from their old values to their new ones and changed values to be briefly highlighted, so that I can see what changed.
21. As a **Bot** user, I want my table sort, filter, page and focus to survive a card update, and keyed rows to move to their new positions when I sort or filter or when the card updates.
22. As a **Bot** user, I want a chart to draw in when its card first arrives live and to move to new values when it updates.
23. As a **Bot** user, I want to point at a chart and read the value and label nearest my pointer.
24. As a **Bot** user, I want submitting, settling, withdrawing and draft-conflict changes on a card to resize and change state smoothly rather than jump, without losing focus on a control that remains.

## Implementation Decisions

### Delivery order

| Ticket | Blocked by |
|---|---|
| 1. Daemon sends whole messages | — |
| 2. Desktop drops provisional reply text | — |
| 3. Motion setting and tokens | — |
| 4. Derived Activity Status and avatar poses | 1, 2 |
| 5. Live entrance and Activity Status handoff | 2, 3, 4 |
| 6. Bot Card revision motion | 3 |
| 7. Chart draw-in and hover readout | 5, 6 |

Tickets 1 and 2 are independent because both protocol-15 combinations interoperate (below). Ticket 4 follows them because it edits the same turn, interim-reply and pose code. Ticket 6 owns the card revision contract; ticket 5 owns the live-arrival decision; ticket 7 consumes both.

### Whole messages (ADR 0040)

- **Wrapper.** Wrap the handler once in `model_connection()` (agent crate, providers module), which builds every built-in Chat Completions, Anthropic Messages and custom Responses connection. The wrapper rewrites `EffectKind::Completion { stream: true }` to `stream: false` and passes `check()`, `descriptor()` and every other effect through. Verified in Rig 0.47.1: the ECS Start stage always asks for a stream, `ModelAdapter` selects a unary HTTP request from the effect's flag, and a unary `Reply::Outcome` is accepted under a streaming dispatch, with the terminal `Done` carrying the original complete response. This covers **Bot** turns, **Subagents** (they inherit the parent connection), **Scheduled Task** **Runs**, approval reviews, autonomous task planning and **Observational Memory** calls.
- **Rig still emits `StreamDelta`.** Rig synthesizes stream events from the completed response and feeds them through ECS. Metheus stops consuming them: delete `stream_deltas`, the reply turn's `streamed` flag, `StreamedModelCall`, `mark_streamed_model_calls`, `give_up_after_streaming` and their system registrations and settlement queries. Synthesized events are never published to clients.
- **Retries.** Each completion attempt is one non-streaming request. Keep the existing `RetryPolicy` (two automatic retries) and cancellation behavior. Keep the existing 30-second deadlines on approval reviews and task planning. Add no new request timeout and no streaming fallback.
- **Failure classification.** Remove `StreamProgress` and stop producing `TurnFailure::StreamTruncated` in both interactive and **Scheduled Task** classification. Retryable transport and provider failures map to provider-unavailable after the retry budget is exhausted. Keep `Problem::TurnStreamTruncated`, its recovery reader, desktop problem mapping and translations so stored notices still render.
- **Interim Replies.** Keep the accepted-step persistence barrier, receipt identity `(turnId, replyEntryId)`, admission-scoped subscribers, `LiveSources` registration, status-echo suppression (ticket 4 switches it from `set_status` to `purpose`), the sibling-tool failure barrier and the empty-final-after-interim behavior. Remove only the fragment-discard calls on steering and on suppressed interim text, and the live segment bookkeeping. Keep `ReplySink`, which committed records still use. Keep the committed-event metadata protocol-15 desktops read.
- **Completion semantics.** Preserve Rig's existing handling of reasoning and provider-native replay, structured tool calls, usage, refusals and stop reasons, and the existing public reply projection. A complete response that ends at a token limit keeps today's caller-specific behavior. An interrupted HTTP response never publishes partial text or executes partial tool arguments.
- **Regression check (hypothesis).** Rig applies Anthropic's `ToolChoiceNeedsTools` rewrite only in streaming mode, and the exhausted Bot Card repair path retains a search tool. Cover that repair case on the Anthropic wire before adding any provider-specific workaround.

### Protocol compatibility (ADR 0029)

- **What must survive:** persisted messages, **Interim Replies**, approvals and failure notices, including `TurnStreamTruncated`; reconnect cursors; the timeline cache (it never held provisional text, so no IndexedDB migration or invalidation).
- **Which versions interoperate**, with no version constant changed:
  - *New daemon, protocol-15 desktop.* The daemon stops sending `fragment`, `fragment_snapshot` and `fragment_discarded`, removes their initial replay on subscribe, and serializes `provisional: []` in every **Conversation Snapshot**. The old desktop maps that list unconditionally, so it must stay present.
  - *New desktop, protocol-15 daemon.* The desktop removes its typed fragment branches. Unnumbered legacy fragment frames fall through the SSE reader with no visual effect. Numbered `item`, `committed`, `settled` and `error` frames keep advancing the cursor with their existing behavior. The reply appears when it commits.
- **What can be removed later:** the `provisional` field, `ReplyFragment`, `ReplySegment`, the three event names and their generated bindings, when a later release raises both minimum versions. Until then, keep the DTOs, the binding registrations and the nonempty generated snapshot fixture.

### Derived Activity Status (ADR 0041)

- **When it changes.** Only interactive root turns publish, as today; **Scheduled Task** turns never do. The status changes only when a step starts:
  - when the turn's model call starts, it becomes *thinking*;
  - when a tool call starts, it becomes that tool's kind, with the call's `purpose` if one was given.

  It keeps that value until the next start; tool completion does not change it. In a step with parallel tool calls, the first call in the step's order that maps to a kind wins. Steps of a **Subagent** do not change the root's status; the root shows its `task` call. Identical consecutive values are not re-sent. Clients keep hiding the status while user input is pending, and it clears when the turn ends, as today.
- **Hook.** Model-call starts are detected at the turn's model call, and tool-call starts in the existing tool-start observer (`tool_observability`). The observer reads the raw call arguments, so tools do not publish status themselves.
- **Kinds and mapping.** One table in the agent crate maps tool names to kinds:

  | Kind | Tools | Avatar pose |
  |---|---|---|
  | `thinking` | model request in progress | `thinking` |
  | `searching` | web search | `searching` |
  | `reading` | web fetch, host/device file read, **Recall** | `reading` |
  | `writing` | host/device file edit and write, reply files | `writing` |
  | `running_command` | host/device shell | `executing` |
  | `using_computer` | **Bot Computer** and browser tools | `executing` |
  | `using_app` (+ app name) | `mcp_call`, named by the MCP app's user-facing name | `working` |
  | `contacting_service` | authenticated HTTP request | `working` |
  | `delegating` | **Subagent** `task`, `message`, `wait` | `working` |

  Tools not in the table do not change the status. These include Tool Discovery, work control, duties, scheduled-task management, memory management, vault listing, Bot Questions, Bot Cards and Credential Requests.
- **`purpose`.** An optional string parameter on web search, web fetch, authenticated HTTP request, `mcp_call`, host/device shell, **Bot Computer** and browser tools, and **Subagent** `task`. Its description tells the model: one short phrase in the **Conversation**'s language saying what this call is for, shown to the user while it runs, with no tool names or secrets. The value is scrubbed with the existing Activity Status scrubber (vault and credential-scope values, single line, 80 Unicode scalars). A blank or fully redacted value falls back to the derived kind. Tools ignore it when executing, and it never reaches an MCP server or remote request.
- **Removals.** Remove `set_status`, its prompt section and its Tool Discovery entry and aliases. Interim-text echo suppression now drops mixed-step text that equals a `purpose` in the same step.
- **Protocol (additive, raise `PROTOCOL_VERSION` only).** `ActivityStatus` and `ActivityStatusUpdate` (live frames and the snapshot) gain `kind` and an optional `app`. `text` carries only a `purpose`. A clear has no `kind` and no `text`.
  - A protocol-15 desktop treats a kind-only update as a clear and shows its generic "Working…" while work runs. That is acceptable degradation.
  - A new desktop facing a protocol-15 daemon shows `text` or the fallback, as today.
- **Desktop.** Localize each kind in all four catalogs (`using_app` interpolates the app name). Show `text` when present, otherwise the localized kind, otherwise the existing fallback. `conversationActivity.pose()` maps the kind to the avatar pose above while work is running. Other pose rules are unchanged.

### Motion foundation

- **Tokens.** One desktop module owns three durations, an enter ease, an exit ease and one spring, mirrored as CSS custom properties in `index.css`. Use them for application transitions (messages, status, cards, dialogs, menus, the scroller button). Existing icon choreography keeps its own timings; Full keeps today's behavior.
- **Setting.** **Desktop Settings** gains **Motion**: Full, Reduced or Off, replacing "Animate Bot avatars" in `appUiStore`, General Settings and its Settings search entry. If the new key is missing, a stored `metheus.animateBotAvatars=false` becomes Reduced; otherwise Full. Add labels and search keywords to every catalog under `lib/i18n`.
- **Effective level** = the stricter of the setting and the OS `prefers-reduced-motion`, updated live when either changes. It is applied in one place and reaches:
  - CSS transitions and keyframes, through a `data-motion` attribute on the document root (so portals inherit it) and Tailwind custom variants replacing `motion-safe:` / `motion-reduce:`;
  - `motion` components, through `MotionConfig` at the app root;
  - imperative icon controls (`useIconMotion`);
  - avatar mode (`useBotAvatarMotion`: Full → `full`, Reduced/Off → `static`); the avatar package keeps its own OS safeguard;
  - smooth-scroll actions such as the message scroller button (instant under Reduced and Off).
- **Levels.** Full animates everything. Reduced permits opacity changes only. Off applies final states synchronously. Switching to Reduced or Off stops incompatible running effects and leaves controls in their final state.

### Message motion

- **Live-arrival rule.** An item is eligible for entrance only when its connection accepts a previously unseen timeline item after that connection's unnumbered `caught_up` frame. Snapshots, earlier pages, promotion of an older unsettled item into its page position, duplicates, work updates, card revisions and placement changes never enter. Eligibility resets on reconnect, **Bot** change and connection change; without a `caught_up` frame nothing enters. The decision is made where `conversationSession` / `ConversationActivity` apply frames and is exposed per item; every consumer, including the chart, uses it. No durable counter or app-wide set of animated IDs.
- **User messages.** The desktop does not show a message optimistically today; it appears when the daemon's first live `item` arrives. That arrival is its entrance. Send and Retry behavior is unchanged.
- **Geometry.** Keep each registered scroller item at its final layout size from the first frame and animate its inner content with opacity and transform only. Preserve `content-visibility:auto`, the prepend anchor and following-bottom mode through entry, status removal and late content measurement (images, cards). An item that arrives while the user is scrolled away does not move the viewport and does not replay its entrance later.
- **Reply contents.** A reply's text, **Bot Questions** and **Bot Cards** enter as one group, with a short stagger in order.
- **Activity Status.** It stays visible while interactive work continues, including after an **Interim Reply** and except while user input is pending (ADR 0028). Phrase changes crossfade in place. On terminal completion, when the final reply and the end of work arrive in the same update, the status exit and the reply entrance start together; when they arrive separately, the status stays until work ends, so there is never an empty waiting gap. Background replies do not end it.
- **Avatar.** Remove the `replying` pose derived from provisional text. Keep the existing `done` eligibility rules, including suppression on replay, failure, cancellation and attention. The avatar package is unchanged.

### Bot Card motion

- **No protocol or catalog change.** Motion is client-only. Nothing is added to the A2UI catalogs, `show_card` or card storage. The model cannot request or influence motion (ADR 0032).
- **Revision contract (owned by ticket 5).** `BotCard` builds a new A2UI processor and surface per revision, and the A2UI renderer can unmount descendants, so component-local state cannot carry over. Hold the previously committed values at the stable card boundary above the A2UI surface, keyed by card identity, component ID and, for repeated records, the record key. Compare committed values only, never draft edits or unrelated rerenders. Components without a compatible previous value render the current value immediately; first mount never animates. Preserve table sort, filter, page and focus across a revision. Withdrawal clears renderer and draft state as today.
- **Values.** Tween only finite numbers with a compatible previous value (and, for Progress, the same range). Strings, missing values and changed ranges render immediately. Highlight changed displayed values in Metric, Progress and keyed table cells. Assistive technology always reads the new value immediately.
- **Tables.** Keyed rows on the visible page animate their layout on local sort, filter and revision updates; added rows fade in and removed rows fade out. Unkeyed rows re-render directly. Row actions stay bound to the same record. Controls that are removed or withdrawn become unavailable immediately, including during their exit.
- **State changes.** Submitting, settled, withdrawn, removed-field and draft-conflict changes use layout transitions on the card, without focus loss for a control that remains.
- **Chart.**
  - *Draw-in* only on live first arrival, using ticket 4's rule. History mounts, remounts and revision updates never redraw.
  - *Updates* match by the ordered label sequence with the same null positions; matching points move to their new positions, and anything else crossfades (Full, Reduced) or swaps (Off). Gaps stay unconnected across null values.
  - *Hover readout*: nearest non-null point by horizontal distance in the rendered plot bounds, ties resolved to the earlier point; crosshair plus label and formatted value with unit; hidden on pointer leave, revision change and withdrawal; `aria-hidden`. The focusable value list remains the accessible source at every motion level. A single point is centered. An all-null series has no plot and no readout.
- **Levels.** Reduced permits only opacity highlights and fades; Off skips all effects.

## Testing Decisions

Test behavior at the existing seams. Child tickets carry behavior-level acceptance criteria and keep existing checks passing. The scenarios below run once all children land.

### Daemon fake provider (ticket 1)

The daemon integration fake provider in the agent-daemon `conversation` test harness serves SSE today. Convert it so that:

- request capture is separate from response delivery. A test can read the captured request immediately, then hold the HTTP response and complete it exactly once. Fixtures that only capture a request before substituting a failure (provider settings, duties) must not deadlock;
- it serves complete Chat Completions, Responses (including reasoning and function-call items) and Anthropic Messages JSON bodies, explicit HTTP errors, and interrupted or malformed responses;
- client cancellation stays observable (the channel-lifetime checks in deletion, scheduled tasks, observational memory and work control);
- automatic Observer/Reflector replies keep working;
- direct `frame` / `chunk` users and the common helpers are both converted, and every request asserts `stream` is never `true`;
- the common daemon event reader fails on any newly emitted `fragment`, `fragment_snapshot` or `fragment_discarded`.

Tests that waited on `fragment` as a synchronization point switch to the captured outstanding request. Areas to rework: overlap and steering, reconnect and pairing, deletion and cancellation, Interim Replies and Activity Status, failed settlement, recovery and retry, staged card rollback, delegated work, crate-level retry tests (retire injected-delta retry suppression; keep ordinary retry coverage), independent memory snapshots, and direct fragment expectations across attachments, Bot Questions, graphical routing, scheduled tasks, Tool Discovery and live work control. The Computer Help transport's own `stream` flag, MCP SSE, daemon event SSE and memory transcript fragmentation are unrelated and stay.

Also update the deployment smoke provider, the release smoke provider and the memory-evaluation Chat Completions fixture to serve non-streaming JSON, preserving delayed-response scenarios. Historical evaluation baselines stay unchanged.

### Integrated scenarios

- **Whole messages:** a text-and-tool turn commits its **Interim Reply** and final reply whole, with Bot Questions/Cards on the final reply; steering mid-step shows nothing for the replaced step; an exhausted retryable failure shows provider-unavailable with Retry and keeps earlier receipts; empty `provisional` in snapshots asserted through daemon-core and daemon integration tests; the Anthropic tool-disabled card repair case.
- **Compatibility:** the new desktop with the existing nonempty generated snapshot fixture and raw legacy fragment frames shows no partial text and keeps avatar, error and replay behavior; protocol-15 DTO and binding coverage retained; historical `TurnStreamTruncated` decodes and renders through protocol, daemon-core work and desktop problem tests.
- **Motion:** live-arrival eligibility across snapshot, earlier page, pending promotion, reconnect and Bot switch; setting migration and the stricter-of rule; Bot Card revision continuity (tween, highlight, preserved table state and focus) extending the existing Bot Card cases in the desktop conversation sync tests; chart matching and nearest-point selection.
- **Activity Status:** a turn that thinks, searches with a `purpose`, calls an MCP app without one and delegates to a **Subagent** shows each status in order, with matching avatar poses. A secret in `purpose` is redacted. A **Scheduled Task** turn never changes it. A protocol-15 desktop fixture shows the fallback for kind-only updates.
- **Real WebView, pre-merge:** in `mise run dev` at Full, Reduced and Off, record a multi-step turn with an Interim Reply, a Bot Question and an updated Bot Card; a tall reply; a late-measuring attachment or card; an earlier-page prepend; an arrival while scrolled up; SVG draw-in; table row movement; and changing motion level while effects run. Final rendering must be correct when a WebView lacks an optional animation feature.
- Re-run #385 (accessibility and narrow layouts) and #390 (live reply evaluation, including time to usable output) against the revision after this spec lands. Both stay open as release checks for spec #367.

## Out of Scope

- Model-authored motion or animation data (Lottie, SVG, CSS, video) in replies or **Bot Cards**.
- Optimistic display of the user's message before the **Agent Daemon** accepts it.
- A Stop control in the **Conversation**.
- A streaming fallback, per-provider streaming setting or new request timeout.
- Agent cursor or click overlays on the **Bot Screen**, and GIF or video replay of **Bot** work.
- Evaluating `purpose` quality across providers (fold into #390's live evaluation if needed).
- Status updates from inside a **Subagent**'s own steps.
- New animation libraries. Use the existing `motion` dependency.
- Removing the deprecated protocol fields before a release raises the minimum versions.
