# Spec: Whole Bot messages and Conversation motion

[Metheus glossary](../../GLOSSARY.md#language) · [ADR 0040](../agents/adr/0040-send-bot-messages-whole.md) · [ADR 0041](../agents/adr/0041-derive-activity-status-from-bot-steps.md) · [ADR 0028](../agents/adr/0028-exclude-tool-activity-from-conversation-timeline.md) · [ADR 0032](../agents/adr/0032-native-questions-and-a2ui-bot-cards.md) · [ADR 0029](../agents/adr/0029-minimum-protocol-version.md)

Revised after two independent reviews by codex/gpt-6.3-astra.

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
| 5. Live entrance and Activity Status handoff | 3, 4 |
| 6. Bot Card revision motion | 3 |
| 7. Chart draw-in and hover readout | 5, 6 |

Tickets 1 and 2 are independent because both protocol-15 combinations interoperate (below). Ticket 4 follows them because it edits the same turn, interim-reply and pose code; ticket 5 inherits ticket 2 through it. Ticket 6 owns the card revision contract; ticket 5 owns the live-arrival decision; ticket 7 consumes both.

### Whole messages (ADR 0040)

- **Wrapper.** Wrap the handler once in `model_connection()` (agent crate, providers module), which builds every built-in Chat Completions, Anthropic Messages and custom Responses connection. The wrapper rewrites `EffectKind::Completion { stream: true }` to `stream: false` and passes `check()`, `descriptor()` and every other effect through. Verified in Rig 0.47.1: the ECS Start stage always asks for a stream, `ModelAdapter` selects a unary HTTP request from the effect's flag, and a unary `Reply::Outcome` is accepted under a streaming dispatch, with the terminal `Done` carrying the original complete response. This covers **Bot** turns, **Subagents** (they inherit the parent connection), **Scheduled Task** **Runs**, approval reviews, autonomous task planning and **Observational Memory** calls.
- **Rig still emits `StreamDelta`.** Rig synthesizes stream events from the completed response and feeds them through ECS. Metheus stops consuming them: delete `stream_deltas`, the reply turn's `streamed` flag, `StreamedModelCall`, `mark_streamed_model_calls`, `give_up_after_streaming` and their system registrations and settlement queries. Synthesized events are never published to clients.
- **Retries.** Each completion attempt is one non-streaming request. Keep the existing `RetryPolicy` (two automatic retries) and cancellation behavior. Keep the existing 30-second deadlines on approval reviews and task planning. Add no new request timeout and no streaming fallback.
- **Failure classification.** Preserve existing HTTP-status and refusal precedence, including authentication and rate-limit notices. Remove `StreamProgress` and output-progress-dependent classification, and stop producing `TurnFailure::StreamTruncated` in both interactive and **Scheduled Task** classification. Exhausted retryable transport and provider-unavailable failures use the existing provider-unavailable notice and Retry. Keep `Problem::TurnStreamTruncated`, its recovery reader, desktop problem mapping and translations so stored notices still render.
- **Interim Replies.** Keep the accepted-step persistence barrier, receipt identity `(turnId, replyEntryId)`, admission-scoped subscribers, `LiveSources` registration, status-echo suppression (ticket 4 switches it from `set_status` to `purpose`), the sibling-tool failure barrier and the empty-final-after-interim behavior. Remove only the fragment-discard calls on steering and on suppressed interim text, and the live segment bookkeeping. Keep `ReplySink`, which committed records still use. Keep the committed-event metadata protocol-15 desktops read.
- **Completion semantics.** Preserve Rig's existing handling of reasoning and provider-native replay, structured tool calls, usage, refusals and stop reasons, and the existing public reply projection. A complete response that ends at a token limit keeps today's caller-specific behavior. An interrupted HTTP response never publishes partial text or executes partial tool arguments.
- **Regression check (hypothesis).** Rig applies Anthropic's `ToolChoiceNeedsTools` rewrite only in streaming mode, and the exhausted Bot Card repair path retains a search tool. Cover that repair case on the Anthropic wire before adding any provider-specific workaround.

### Protocol compatibility (ADR 0029)

- **What must survive:** persisted messages, **Interim Replies**, approvals and failure notices, including `TurnStreamTruncated`; reconnect cursors. Tickets 1 and 2 leave protocol constants and the timeline-cache format unchanged; provisional reply text was never cached. Ticket 4 raises only `PROTOCOL_VERSION` for the additive status contract, and the existing versioned cache namespace follows that bump normally. No IndexedDB schema migration or bespoke cache invalidation is required.
- **Which versions interoperate** (tickets 1 and 2 change no version constant):
  - *New daemon, protocol-15 desktop.* The daemon stops sending `fragment`, `fragment_snapshot` and `fragment_discarded`, removes their initial replay on subscribe, and serializes `provisional: []` in every **Conversation Snapshot**. The old desktop maps that list unconditionally, so it must stay present.
  - *New desktop, protocol-15 daemon.* The desktop removes its typed fragment branches. Unnumbered legacy fragment frames fall through the SSE reader with no visual effect. Numbered `item`, `committed`, `settled` and `error` frames keep advancing the cursor with their existing behavior. The reply appears when it commits.
- **What can be removed later:** the `provisional` field, `ReplyFragment`, `ReplySegment`, the three event names and their generated bindings, when a later release raises both minimum versions. Until then, keep the DTOs, the binding registrations and the nonempty generated snapshot fixture.

### Derived Activity Status (ADR 0041)

- **Who publishes.** Only the interactive root that currently owns the activity publishes. A **Subagent**'s own model and tool calls never replace its status. **Scheduled Task** execution and unrelated background work cannot update or clear it. Keep the existing ownership and settlement rules in the daemon-core activity store:
  - outstanding delegated work keeps the current status while the root waits;
  - a related report turn inherits ownership and shows *thinking* when its model call starts;
  - a new unrelated interactive turn supersedes the old owner;
  - the status clears when the owned work is finished or otherwise terminal.
- **When it changes.** The status follows step starts. It remains until the next applicable start or terminal settlement; tool completion does not change it.
- **Hooks.**
  - *Thinking.* Keep `conversation::on_model_request` responsible for model-step identity and work admission. Publish *thinking* from `Add<Started>` on the active root `TurnCall` carrying `ModelRequest`, after admission. Exclude side calls, superseded calls, Subagent agents and Scheduled Task execution scopes. Automatic retries and steering replacements follow the same rule.
  - *Tool starts.* Observe them in the existing `tool_observability` observer through `Add<Started>` with `ToolRequest`, `CallOf`, `ForAgent` and `InReply`. Run status selection before its MCP logging early return. Require the calling agent to be the interactive root that owns the live `ReplyTurn`; `owning_bot` stays for logging only.
  - *Parallel calls.* Among sibling calls from one accepted assistant entry, select the lowest `InReply.index` among mapped calls that actually start, resolving simultaneous starts together. A later-starting sibling replaces the winner only if its index is lower. Calls refused before starting are ignored, and tool completion never selects another sibling.
  - Preserve the existing Interim Reply persistence barrier before any tool-start publication.
- **Publication ordering.** Publish the derived kind when the winning call starts. Resolve and scrub the optional `purpose` and app name without blocking tool dispatch or the ECS thread. Apply that asynchronous result only while its originating turn and winning call are still current. Reuse the current model effect, reply identity and call identity to reject superseded results: a later step start, a steering replacement, turn settlement or an ownership handoff invalidates earlier pending results. No timer, status history or durable state is needed. A scrub or app-name lookup failure leaves the derived kind visible, never publishes unverified text and never fails the underlying tool. Duplicate suppression compares the complete displayed status (kind, app and text).
- **Kinds and mapping.** One table in the agent crate, using the existing tool-name constants and predicates. Host and paired-device operations share names.

  | Kind | Tool identifiers | Accepts `purpose` | Running pose |
  |---|---|---|---|
  | `thinking` | root model request | — | `thinking` |
  | `searching` | `web_search` | yes | `searching` |
  | `reading` | `web_fetch`, `read`, `recall` | `web_fetch` only | `reading` |
  | `writing` | `edit`, `write`, `attach_images` | no | `writing` |
  | `running_command` | `shell` | yes | `executing` |
  | `using_computer` | `bot_computer::is_computer_tool(name)`, including window, screenshot, browser tools and `bot_computer_request_help` | yes | `executing` |
  | `using_app` | `mcp_call` | yes | `working` |
  | `contacting_service` | `http_request` | yes | `working` |
  | `delegating` | `task`, `message`, `wait` | `task` only | `working` |

  All other tools leave the status unchanged, including `mcp_list`, `mcp_register`, Tool Discovery, work control, duties, scheduled-task and memory management, vault listing, Bot Questions, Bot Cards and Credential Requests. Pending Computer Help still hides the status through the desktop's waiting predicate.
- **`purpose` arguments.** `purpose` is optional top-level tool-call metadata on the tools marked above. Its description tells the model to write one short phrase in the **Conversation**'s language saying what the call is for, which is shown to the user while it runs, with no tool names or secrets.
  - Keep the registered Rig definition, the provider-facing schema and argument validation consistent.
  - Extend `task` through Rig's plugin parameter mechanism (rig-basics flattened `extra`). Its `description` and the Subagent brief stay unchanged. Do not modify the dependency or register a second `task`.
  - Accept the field in every applicable strict decoder, including the signed-in browser inspection path that re-decodes read arguments. Remove or ignore it when constructing execution arguments.
  - Keep it out of shell operation DTOs, HTTP destinations, headers, query parameters and bodies, browser operations, approval arguments, receipt identity and MCP execution arguments.
  - For `mcp_call`, keep the top-level `purpose` separate from the server-defined nested `arguments` map, and preserve a server-defined argument named `purpose` inside that map.
  - Provider-native replay of the model's original tool call is preserved. The non-forwarding guarantee covers the invoked operation and its downstream service.
- **Display safety.**
  - Normalize and scrub `purpose` with the existing Activity Status scrubber (vault and credential-scope values) before applying its 80-Unicode-scalar limit.
  - Discard a phrase that is blank, contains only redaction markers and whitespace, or exposes a registered tool identifier or the selected MCP tool identifier. Match whole identifiers only, so prose such as "read" or "write" is not rejected. A discarded phrase falls back to the derived kind.
  - Never expose raw arguments as a fallback.
  - Resolve `using_app` from the local MCP registry's official app name or configured custom app name, with the same secret and single-line protections. If no safe name is available, use a localized unnamed-app phrase. Never show an app ID, connection ID, account, endpoint or tool name.
- **Removals.**
  - Remove `set_status`, its prompt section, and its Tool Discovery entry and aliases.
  - In `conversation::interim_text`, suppress mixed-step assistant text only when its trimmed value equals a trimmed, nonblank, top-level `purpose` supplied to a purpose-capable tool in that step. Compare all siblings, including those that did not win status selection, and ignore nested operation arguments.
  - Remove the old single-`set_status` special case. Preserve the shared projection used by memory compaction.
- **Tool Discovery.** Register purpose-bearing schemas before Tool Discovery captures definitions and before context budgeting. Keep the existing serialized-definition and deferred-load accounting, and preserve frozen historical inventory and byte baselines. Update current discovery, alias and Scheduled Task expectations for the removed tool, and re-run the existing provider-wire cost measurements for all supported APIs.
- **Protocol.** Raise `PROTOCOL_VERSION` once and keep both minimum versions at 15. Keep `ActivityStatus.text` a required string. Add optional `kind` and `app` to `ActivityStatus` and `ActivityStatusUpdate`.
  - *Snapshot.* A status with a purpose uses `activityStatus` with its text and kind. A kind-only status uses `activityStatus: null` and an additive optional `activityStep` with `turnId`, `kind` and optional `app`. The two are mutually exclusive projections of the same in-memory status. With no active status, neither is present.
  - *Live updates* always include `turnId` and `text`. A kind-only update has `text: null` and a kind. A turn-addressed clear has `text: null` and no kind. Initial SSE replay sends the current update, or `null` when there is no status.
  - *New reader.* It recognizes a kind before interpreting null text as a clear, and ignores clears addressed to a different turn. A missing or unknown kind falls back to the text or the localized generic status.
  - *Protocol-15 desktop.* It ignores the additive fields. A kind-only live update clears its matching phrase, and a kind-only snapshot restores no custom phrase, so it shows its existing generic fallback while interactive work is visible.
  - *New desktop, protocol-15 daemon.* Text-only updates and snapshots are accepted unchanged.
- **Desktop.**
  - Localize each kind in all four catalogs; `using_app` interpolates the app name, with an unnamed-app variant. Show `text` when present, otherwise the localized kind, otherwise the existing fallback.
  - Keep the existing `waitingForUser` predicate for hiding the status: pending approvals, native desktop consent, Credential Requests and Computer Help Requests hide it. A blocking Bot Question or Bot Card can require avatar attention without hiding the status.
  - In `conversationActivity.pose()`, apply the kind-to-pose mapping only in the existing running branch, after attention, and keep the queued, waiting, blocked, unknown and idle precedence.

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
- **Activity Status.**
  - Visibility derives from existing interactive work and `waitingForUser` state. It stays visible after an **Interim Reply** while work continues, and phrase or kind changes crossfade in place.
  - A status clear removes the phrase and kind, leaving the generic fallback while work still qualifies. A `committed` or `settled` frame alone does not end the indicator. A reply renders from its accepted timeline `item`.
  - When the reply's first live item and the last eligible work completion are applied before the same render, coordinate the reply's entrance with the status exit. If they render separately, the reply enters immediately and the indicator stays until qualifying work ends.
  - End the indicator normally for an empty final response, an update-only response, a failure or a cancellation. Do not wait for an additional message or add a handoff timeout. Background replies do not end it.
- **Avatar.** Remove the `replying` pose derived from provisional text. Keep the existing `ConversationActivity.observe` completion eligibility and the idle/attention check. Never infer `done` from a status clear, a kind change, a background reply or an animation completing. The avatar package is unchanged.

### Bot Card motion

- **No protocol or catalog change.** Motion is client-only. Nothing is added to the A2UI catalogs, `show_card` or card storage. The model cannot request or influence motion (ADR 0032).
- **Revision contract (owned by ticket 6).** `BotCard` builds a new A2UI processor and surface per revision, and the A2UI renderer can unmount descendants, so component-local state cannot carry over. Hold the previously committed values at the stable card boundary above the A2UI surface, keyed by card identity, component ID and, for repeated records, the record key. Compare committed values only, never draft edits or unrelated rerenders. Components without a compatible previous value render the current value immediately; first mount never animates. Preserve table sort, filter, page and focus across a revision where the corresponding controls and fields still exist. Withdrawal clears renderer and draft state as today.
- **Values.** Tween only finite numbers with a compatible previous value (and, for Progress, the same range). Strings, missing values and changed ranges render immediately. Highlight changed displayed values in Metric, Progress and keyed table cells. Assistive technology always reads the new value immediately.
- **Tables.** Keyed rows on the visible page animate their layout on local sort, filter and revision updates; added rows fade in and removed rows fade out. Unkeyed rows re-render directly. Row actions stay bound to the same record. Controls that are removed or withdrawn become unavailable immediately, including during their exit.
- **State changes.** Submitting, settled, withdrawn, removed-field and draft-conflict changes use layout transitions on the card, without focus loss for a control that remains.
- **Chart.**
  - *Draw-in* only on live first arrival, using ticket 5's rule. History mounts, remounts and revision updates never redraw.
  - *Updates* match by ordered labels and null positions. In Full, compatible points move to their new positions and incompatible series crossfade. In Reduced, updates may crossfade but points never move. In Off, they swap directly. Gaps stay unconnected across null values at every level.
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

Ticket 1 owns conversion of the fake provider and existing streaming fixtures. Ticket 2 owns the desktop's legacy fragment compatibility coverage. Ticket 4 owns the status protocol bindings, current status fixtures and replacement of `set_status`-based scenarios, including the fast-sibling durability barrier, failed Interim Reply persistence and staged-question cases. Keep the nonempty legacy provisional fixture (agent-daemon bindings tests).

Also update the deployment smoke provider, the release smoke provider and the memory-evaluation Chat Completions fixture to serve non-streaming JSON, preserving delayed-response scenarios. Historical evaluation baselines stay unchanged.

### Integrated scenarios

- **Whole messages:** a text-and-tool turn commits its **Interim Reply** and final reply whole, with Bot Questions/Cards on the final reply; steering mid-step shows nothing for the replaced step; an exhausted retryable failure shows provider-unavailable with Retry and keeps earlier receipts; empty `provisional` in snapshots asserted through daemon-core and daemon integration tests; the Anthropic tool-disabled card repair case.
- **Compatibility:** the new desktop with the existing nonempty generated snapshot fixture and raw legacy fragment frames shows no partial text and keeps avatar, error and replay behavior; protocol-15 DTO and binding coverage retained; historical `TurnStreamTruncated` decodes and renders through protocol, daemon-core work and desktop problem tests.
- **Motion:** live-arrival eligibility across snapshot, earlier page, pending promotion, reconnect and Bot switch; setting migration and the stricter-of rule; Bot Card revision continuity (tween, highlight, preserved table state and focus) extending the existing Bot Card cases in the desktop conversation sync tests; chart matching and nearest-point selection.
- **Activity Status.**
  - *Status sequence.* Exercise model start, a purpose-bearing search, an MCP call with and without a resolved app name, delegation, an outstanding Subagent report and final settlement. Verify the status and running pose at each applicable step.
  - *Selection and ordering.* Cover parallel calls with unmapped and refused siblings, duplicate suppression, steering, stale-turn clears, Scheduled Task exclusion and Subagent isolation. Hold a purpose scrub or app-name lookup until after the next model call starts, then release it: the older result cannot replace the newer status. Repeat across settlement and steering.
  - *Purpose handling.* Verify redaction, the fully redacted fallback, scrub failure, same-step echo suppression and unchanged execution arguments, including a server-defined nested `purpose` and a signed-in browser read followed by an operation.
  - *Compatibility.* Exercise snapshot restore and initial SSE replay in both protocol directions, including a previous phrase followed by a kind-only update.
  - *Unchanged behavior.* Preserve existing waiting, attention, cancellation and `done` behavior. Verify separate and batched delivery of the final reply and work completion, including an empty final after an Interim Reply.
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
