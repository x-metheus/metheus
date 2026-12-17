# Spec: Mid-turn Bot Steer, Independent Card Response Turns, and Authoritative Pending-Message Feedback (Phase 1)

[Metheus glossary](../../GLOSSARY.md#language) · [ADR 0043](../agents/adr/0043-detach-and-steer-mid-turn-messages.md) · [ADR 0032](../agents/adr/0032-native-questions-and-a2ui-bot-cards.md) · [ADR 0040](../agents/adr/0040-send-bot-messages-whole.md) · [ADR 0029](../agents/adr/0029-minimum-protocol-version.md) · [ADR 0036](../agents/adr/0036-name-the-execution-target-in-every-operation.md) · [ADR 0017](../agents/adr/0017-rig-agent-daemon.md) · [Whole messages and motion spec](whole-messages-and-conversation-motion.md) · [Product behavior evaluations](product-behavior-evaluations.md) · [Research note](../agents/research/bot-steer-interruption.md)

This document is the single authoritative specification for Phase 1 mid-turn **Bot** steering, **Card Response** turn isolation, buffered upstream model transport, and Protocol-19 authoritative pending-message feedback.

## 1. Problem and intended experience

A **Bot** **Conversation** behaves like chatting with a person: replies arrive whole ([ADR 0040](../agents/adr/0040-send-bot-messages-whole.md)), there is no Stop button or manual Queue/Steer toggle, and the user can send another message at any time. Today, every foreground input enters Rig as `DeliveryMode::Steer` with several concrete failures:

- An in-flight model call runs to completion even after the user sends a correction; if it returns plain text, Rig writes the unpublished final reply into internal history and continues the turn without showing it to the user, leaving the model believing it already spoke (F1).
- An active `wait` on a **Subagent** ignores new user messages and parent corrections until the awaited **Subagent** finishes.
- Single-message provenance (`TurnDelivery.source`) drops earlier messages in the same turn, breaking `authored_evidence` for `stop_work` / `redirect_work` and hiding earlier user intent from the automatic approval reviewer (F3).
- Clicking a historical **Bot Card** or **Bot Question** during an active turn steers into that turn, skipping its unstarted tools and corrupting provenance.
- `redirect_work` does not stop a **Subagent**'s unstarted obsolete writes in the acceptance pass, and `mask_superseded` hides whether a pre-correction write succeeded, was skipped, or had an unknown outcome (F4).
- With no Stop button, `stream: false` without idle timeouts and unbounded host `shell` commands can stall a **Bot** indefinitely.
- When a sent message waits in the background (behind a slow tool, memory hold, or blocking approval), the desktop has no authoritative signal distinguishing "the daemon has not started a model call with this message yet" from "a background **Subagent** is waiting on an unrelated approval".

The intended experience is **Detach-to-Decide**: when the user writes while a **Bot** is busy, the **Agent Daemon** brings the root **Agent** to read the new message at the earliest safe boundary—replacing uncommitted thinking, detaching `wait`, and skipping unstarted obsolete calls—without blindly killing running background work, and lets the **Bot** decide whether to stop (`stop_work`), redirect (`redirect_work`), supplement (`message`), or continue.

## 2. Scope, terminology and non-goals

- **Phase 1 scope:** `BS-01` through `BS-17` below. Keeps the existing HTTP + cursor-SSE transport and locked Rig 0.47.1 dependency (`metheus-agent` owns Rig integration; `metheus-daemon-core` owns durable storage, approvals, and projections; `metheus-protocol` owns wire DTOs).
- **Non-goals for Phase 1:**
  - No Stop button, no manual Queue/Steer UI switch, and no WebSocket transport migration.
  - No external small-model intent router to classify "interrupt" vs. "add context".
  - No automatic cancellation of pending approvals, **Credential Requests**, or **Computer Help Requests** when the user types.
  - No Phase 2 detached-work lifecycle for in-flight approvals, root `shell`, **Computer Help Requests**, or **Credential Requests** (planned future spec: `docs/specs/detached-work-lifecycle.md`).
  - No Phase 3 prompt-cache narrowing of `mask_superseded` before measured provider telemetry (planned future research note: `docs/agents/research/bot-steer-prompt-cache.md`).
  - No breaking change to `POST /bots/{bot}/messages` response framing (`202 Accepted` cleanup remains decoupled).

## 3. User-visible behavior

### BS-01: Durable admission and natural chat steering
- Every accepted user chat message commits to SQLite (`conversation_work` as `queued`) before the daemon returns success. There is no separate in-memory debounce queue; SQLite is the sole durable source across restarts.
- Ordinary user chat messages steer an active interactive chat root turn via `DeliveryMode::Steer`. The first message to an idle **Bot** starts immediately with zero artificial delay.
- Non-chat inputs (**Card Responses**, `ContinueWork`, **Subagent Reports**, **Scheduled Task** notifications) never masquerade as ordinary chat steering.

### BS-02: Ordered authored input and device provenance
- Replace single-message `ModelUserInput` provenance with an ordered batch of real user-authored chat messages since the last accepted assistant reply in the current turn (falling back to the previous batch within the same turn when no newer user message arrived).
- `authored_evidence` (`stop_work`, `redirect_work`, `scheduled_tasks`, **Bot Duties**, **UserMemory**) checks each message in the active batch and returns the exact matched `message_id` for durable provenance. If identical quoted text matches multiple messages, resolve against the newest matching authored message unless contradicted by a later message; if a later message explicitly revokes an earlier instruction, the earlier quote cannot authorize that revoked action.
- Multi-device steering by the same user is allowed within an interactive chat turn. When more than one paired device participates in a turn, tag each user message with its originating device name, resolve "this computer" ([ADR 0036](../agents/adr/0036-name-the-execution-target-in-every-operation.md)) against the originating message's **Target Device**, verify the device has not been revoked, and never transfer one device's one-time authorization to another **Target Device**.

### BS-03: Approval precedence and concurrent input
- Distinguish two structured inputs for the automatic approval reviewers (standard, execution, and MCP):
  1. **Original authorization basis:** the ordered list of the current turn's real user-authored messages frozen by `TurnDelivery` for that model step—never `WHERE turn_id = ?` alone (which can pull in rebound retry/delegation history) and never **Card Responses**, **Subagent Reports**, plugin notes, or prior turns.
  2. **Subsequent revocation/conflict check input:** any newer real user-authored chat messages admitted for the same foreground chat context since that freeze (including still-`queued` messages not yet delivered to a model step). Newer messages may only restrict, revoke, or force re-evaluation of the pending action; they can never silently expand the old step's authorization scope.
- Perform file-content / edit disclosure substring checks (`request.contains(text)`) per individual message, never across concatenated message boundaries.
- Reviewers return an independent structured signal (`LaterInstruction`: `NoConflict`, `ExplicitRevocation`, `ExplicitConflict`) alongside their existing rule and authorization fields:
  - `ExplicitRevocation` or `ExplicitConflict` overrides `Allow Without Asking` and `Run All` bypass paths (in both Agent and daemon-core) and forces manual approval.
  - Ordinary `request_authorization: uncertain` preserves existing rule precedence (`Allow Without Asking` still auto-approves per `apps/agent-daemon/tests/conversation/host_tools.rs:371–410`).
  - `Run All` is unaffected when `LaterInstruction::NoConflict` holds (and single-message `Run All` with no newer input keeps its existing no-reviewer bypass).
- Validate the foreground input generation inside the same SQLite transaction as `record_automatic_approval()`; if newer foreground input arrived, discard the stale approval decision and re-evaluate against the newly admitted messages. If newer input requires review and the reviewer is unavailable, times out, or returns invalid output, fall back to manual approval (overriding any `Run All` bypass). Already-reserved dispatches and completed external effects stay on the Phase 1 boundary.

### BS-04: Whole replies and unpublished draft projection
- Clients continue to receive only whole committed **Interim Replies** and final replies ([ADR 0040](../agents/adr/0040-send-bot-messages-whole.md)). Do not suppress `commit_interim_replies` once Rig has already accepted an assistant entry.
- Whenever Rig commits a plain-text final assistant reply and continues the same turn without publishing it to the **Conversation** (both `turn.rs::commit_reply` `carry_on` and `inbox.rs::carry_on_accepted`), project that entry in subsequent `ModelRequest.history` builds with a stable marker stating it was an unsent draft the user never saw, without mutating durable **Message History**, provider-native reasoning replay, tool pairing, or **Observational Memory**.

### BS-05: Buffered upstream model transport
- Update `WholeCompletions` in `crates/agent/src/agent/providers.rs` to keep `stream: true` upstream across Chat Completions, Anthropic Messages, and custom Responses connections, consume `Reply::Stream` inside the wrapper, and return one `Reply::Outcome(Ok(Answered::Completion(response)))` on `Relayed::Done(response)` (preserving immediate `Reply::Outcome(Err(...))` setup failures).
- Freeze initial transport deadlines (injectable in tests; measured from call start across connection setup through first valid content):
  - **First valid model content (TTFT):** `300 s` (`Relayed::Origin`, usage-only frames, and empty keepalives do not count as valid model content; text, reasoning, tool-argument progress, or `Done` do).
  - **Valid content idle interval:** `120 s`.
  - **Absolute hard cap:** `60 min`.
- Upstream EOF before `Done` converts explicitly via `stream_truncated()` into a retryable `ErrorReport`; timeouts construct an explicitly retryable `ErrorKind::Timeout` `ErrorReport`. Exhausted retryable transport failures keep mapping to `TurnFailure::ProviderUnavailable` (while `Problem::TurnStreamTruncated` stays readable for historical notices). Partial text is never published and partial tool arguments are never executed.
- Upstream deltas are never forwarded in real time to Rig ECS; Rig may still synthesize completion events internally from the returned `Reply::Outcome`, while clients receive zero provisional fragments. Preserve existing 30 s deadlines on approval reviews and autonomous task planning, existing **Observational Memory** Observer (`WORK_DEADLINE` 60 s) and Reflector catch-up deadlines (`crates/agent/src/agent/memory/observer.rs`), and existing `RetryPolicy` (2 automatic retries).
- Ticket `2A` owns the streaming provider regression matrix across all supported adapters:

| Provider | Required streaming regression coverage |
|---|---|
| Anthropic Messages | `ToolChoiceNeedsTools` rewrite, tool-free requests, exhausted **Bot Card** repair, thinking blocks, truncated tool JSON, valid `message_delta` stop-reason termination, missing `message_stop`, ping frames, usage |
| OpenAI Chat | Finish-reason termination without `[DONE]`, missing finish reason, tool-only streams, missing usage |
| OpenAI Responses | `response.completed`, `response.incomplete`, incomplete tool arguments, reasoning, native replay, usage |
| Metheus custom Responses | `finish()` path, connection scope, native history replay, failure diagnostics |
| All connections | Explicit provider errors, setup/open `Reply::Outcome(Err(...))` failures, pre-`Done` EOF truncation, TTFT/idle/hard-cap timeouts, local cancellation |

### BS-06: Host shell ceilings
- Enforce execution-layer timeouts consistently across both ordinary `host_tools/shell.rs` and credentialed `host_tools/credentials.rs` without mutating raw tool arguments (preserving side-effect fingerprints in `store/recovery/dispatch.rs`):
  - **Interactive root Bot host shell:** default `10 min`, explicit ceiling `10 min` (refuse explicit values `> 10 min` before execution and guide the model to delegate long-running work to a **Subagent**).
  - **Subagent and Scheduled Task Action host shell:** default `10 min`, explicit ceiling `2 h`.
- Display the effective timeout ceiling on approval cards and fix `publish()` printing `0s` when `timeout_secs` was omitted. Add root prompt guidance to delegate long-running commands to **Subagents**.

### BS-07: Repeated tool loop breaker
- Track consecutive identical tool calls per turn in deterministic assistant-step and `InReply.index` order (never async completion order) using a normalized key `(tool_name, canonical_arguments_without_contract_metadata, normalized_result_signature)`:
  - Strip only tool-contract non-operational metadata (`purpose`, request IDs, timestamps), preserving server-defined nested business arguments such as an MCP tool's nested `purpose`.
  - Include structured tool disposition in `normalized_result_signature` (distinguishing success, error, refusal, skip, and timeout) so distinct `wait` / `work_status` progress never false-trips.
- Within a parallel batch containing identical candidate calls, defer dispatching subsequent identical candidates while an earlier identical candidate's outcome is still unresolved so a 5th consecutive identical attempt is guaranteed never to start.
- Reset the streak on new user input, a **Correction**, a different tool/argument/result, or after the tool-free summary turn settles (ordinary chat arriving during that summary turn waits in the per-**Bot** scheduler per `BS-10`).
- On the **3rd** consecutive identical result, append a structured warning to the tool result (excluded from subsequent result-equality comparison). On the **5th** consecutive identical attempt (after 4 identical prior results), refuse execution before dispatch and force the next model step into a tool-free summary (`ToolChoice::None` with execution-layer refusal guard and **Tool Discovery** blocked for that step) asking the **Bot** to summarize progress and check with the user.

### BS-08: Subagent Correction and obsolete work
- Keep Rig 0.47.1's `skip_steered` for root **Agent** user steering.
- For **Subagents** receiving a parent `Correction` via `redirect_work`, prevent any unstarted, undecided, unheld tool call from starting—including when `Correction` is accepted in the **same `AgentPass`** that unblocks a waiting write tool (without spoofing `AuthorKind::User`). Verify the zero-Rig-change mechanism (e.g., synchronous `Decision` on `On<Add<Started>>` of `Correction`) with real `AgentPass` tests covering: accepted `Correction` before the old model returns tools, same-frame acceptance with unblocked `Waiting` writes, held tools whose `Holds` release later, already-decided/superseded/restored calls, and parallel write batches.

### BS-09: Structured execution evidence and three-state masking
- Record structured tool settlement outcomes at tool-settlement time (keyed by Agent identity, assistant reply `MessageId`, and `InReply.index`) rather than inferring disposition from compressed `UserContent::ToolResult.is_error` or prose strings.
- Keep `mask_superseded` in `redirect_work` and project pre-correction non-coordination tool results into three strict states:
  1. **Executed:** confirmed completion or trusted execution receipt → retain operation name and completed status while marking old conclusions obsolete.
  2. **Not executed:** confirmed pre-dispatch skip or refusal → explicitly state the operation did not run.
  3. **Outcome unknown:** started without a confirmed terminal result, or insufficient evidence → instruct the **Subagent** to verify external state before repeating, aligning with `external_effect_guards`.

### BS-10: Per-Bot foreground scheduling
- Introduce a single per-**Bot** foreground scheduler in `crates/agent` that owns the **Bot**'s foreground turn start token (preventing Rig's idle same-frame coalescing in `inbox.rs:398–453` from merging independent turns), turn classification, and model-connection resolution timing (queued independent chat turns and queued **Card Responses** both resolve the latest configured model only when acquiring the foreground start token, never reusing an admission-time resolved `Connection`).
- Freeze foreground turn steering and replacement rules:

| Root Turn kind | Ordinary chat arrives | Pure-thinking `resend()` |
|---|---|---|
| Interactive chat turn | Steer immediately (`DeliveryMode::Steer`) | Allowed when all `BS-14` guards pass |
| Independent **Card Response** turn | Held in per-**Bot** scheduler; starts next chat turn once Card turn ends | Forbidden |
| Report-only turn | Held in per-**Bot** scheduler; starts next chat turn once Report turn ends | Forbidden |
| `ContinueWork` recovery turn | Held in per-**Bot** scheduler; starts next chat turn once recovery turn ends | Forbidden |
| Loop-breaker tool-free summary turn | Held in per-**Bot** scheduler; starts next chat turn once summary ends | Forbidden |
| **Scheduled Task**, **Subagent**, side call | Out of root chat scope | Forbidden |

### BS-11: Independent Card Response turns (amends ADR 0032)
- Keep client card controls non-blocking and background **Subagents** concurrent.
- When the root **Agent** is idle and holds no reserved start token, start a **Card Response** turn immediately. When busy (or a start token is already reserved, including two cards clicked in the same frame), hold **Card Responses** in the per-**Bot** scheduler in FIFO order—never via Rig's `DeliveryMode::Queue` (F2)—and resolve the current model configuration when each card turn acquires the foreground start token.
- Ordinary chat messages may overtake queued **Card Responses** when a chat turn is active or starting; attach a concise `Inform` note mentioning the pending card submission so the **Bot** has context. Once a **Card Response** turn is executing, incoming ordinary chat waits in the scheduler until that short turn completes (`BS-10`).

### BS-12: Deferred Subagent Reports
- Classify each incoming **Subagent Report** by its entire `ReportCoverage` against durable **Delegations** and active waits. Any report covering an awaited target or a delegation created by the current turn delivers at the next model step (without triggering `skip_steered` or `resend()`).
- Hold completely unrelated **Subagent Reports** in the per-**Bot** scheduler outside Rig's inbox (never by placing `HoldOf` on a `Steer` message, which blocks `end_turns` per F5) and exclude deferred reports from **Observational Memory** snapshots until delivered.
- Deliver deferred reports once the foreground turn ends and the user is quiet for `3 s` (`30 s` max from the earliest deferred report; if a foreground turn is still running at `30 s`, deliver at the first legal boundary without swallowing a final reply). If the user speaks first, attach deferred reports as `Inform` to the next legal chat turn so they never starve.
- Coalescing changes only the model-facing presentation; preserve each original report's sender, request identity, success/failure outcome, `Awaiting` settlement, `ReportCoverage`, `ResolvedDelegations`, `CommittedReport`, `LiveSources`, work `waiting` status, and durable receipts. Keep committed-vs-consumed lifecycle separate (`subagent_reports.rs` vs `recovery.rs`) so coalesced presentation never triggers duplicate `consumed_report()` or premature work release, and handle committed-but-undelivered reports cleanly across restart, shutdown, and **Bot** deletion. Approval and action cards are never deferred. **Scheduled Task** reports stay on their existing independent-commit + `Inform` path.

### BS-13: Wait-Detach
- When a real user chat message is accepted on the root **Agent**, or a parent `Correction` is accepted on a **Subagent**, detach open `rig_basics::subagents::Awaits` calls immediately without cancelling the awaited **Subagent** or clearing `Awaiting`, `Lifecycle::WaitingOn`, or durable **Delegations**.
- Resolve same-frame races against Rig's `end_waits` via first-winner `Decision::decide()` before removing `Awaits`, and also handle `Correction` or user chat arriving before a newly spawned `wait` command inserts `Awaits`, multiple parallel `wait` calls, duplicate waits on the same target, and report-first vs. user-first ordering. Return a tool result stating the wait ended due to a new message or correction while the **Subagent** continues in the background.
- Split latency expectations cleanly: (1) detach `Awaits` within `250 ms` of acceptance; (2) when no sibling slow tool, hold, or preparation gate remains, schedule the next model call within `250 ms` of detachment.

### BS-14: Pure-thinking replacement and model pinning
- Eligible on any pure-thinking step of an interactive chat root turn (`BS-10`) when a real user chat message is accepted and still undelivered.
- Delay only the cancel-and-resend trigger by `1 s` quiet / `3 s` max from the earliest undelivered chat message in the current burst (ephemeral monotonic timer carrying `(bot, agent, turn, effect, trigger_message_ids)` so stale timer callbacks never affect a successor call; `Wait-Detach` fires immediately with no debounce). Check eligibility both when chat is accepted and when a `TurnCall` transitions to `Started` (catching messages that arrived during a `Memory` hold).
- Re-verify every guard at command-apply time:
  - Interactive chat root `BotAgent` and active `Turn`, matching `ReplyTurn.model_effect()`, `Started`, `Turn.reply == None`.
  - None of: `Outcome`, `Settled`, `SupersededBy`, `Holds` (including `Backoff`), `TurnOutcome`, `ContextRefusal` (on `Turn`), `Repairs` (on `Turn`), non-empty `StagedReply` (on `Agent`), or loop-breaker tool-free summary.
  - At least one triggering real user chat message remains undelivered.
  - Consecutive user-triggered resends since the last accepted assistant step `< 2` (at most `3` user-triggered model requests per logical step; counted independently of provider retries and reset **only** when a new assistant step is accepted, never on `begin_model_step()` or new `EffectId`).
- Execute `rig_harness::successor::resend(call)`, keeping the model connection pinned for the entire turn (model/provider switches take effect on the next root turn). Late outcomes from a superseded call must never publish replies, launch tools, or overwrite newer state. Beyond the resend cap, leave newly arrived chat queued without loss until the active call settles or times out (continuing under `ChatWait` when applicable). Record cancelled attempts' missing usage as `unknown` (preserving attempt identity for `tools/product-eval/usage.py`), never `0`. Cancel timers on settlement, tool completion, **Bot** deletion, or daemon shutdown.

### BS-15: First model dispatch and Root blocking requests
- Add a forward SQLite migration on `conversation_work`:
  ```sql
  ALTER TABLE conversation_work
  ADD COLUMN awaiting_first_dispatch INTEGER NOT NULL DEFAULT 0
  CHECK (awaiting_first_dispatch IN (0, 1));
  ```
- Initialize `awaiting_first_dispatch = 1` **only** for newly admitted ordinary user chat messages (including attachments), using existing `messages.created_at` (Unix ms) as queue start time. Set `0` for **Card Responses** (checking input kind, never `Role::User`), manual single/batch retries (`retry_leader` may be `NULL`), `ContinueWork`, and migrated legacy rows.
- Because Rig 0.47.1 executes `model.history.take()` in `turn.rs:1313–1323` before inserting `Started`, freeze `DispatchInputs { turn_id, effect_id, message_ids }` per model effect by mapping Rig `MessageId`s present in the final prepared `ModelRequest.history` against `TurnDelivery.messages` right before `Stage::Start`; recompute independently per effect after Memory re-preparation, provider retry, or `resend()`.
- On `On<Add<Started>>` of a valid root `TurnCall` (using the single shared eligibility helper owned by Ticket `4B` and reused by `activity_status::thinking()`), issue an idempotent writer update setting `awaiting_first_dispatch = 0` for the frozen message IDs matching `(bot, turn_id, status = 'running')`. First dispatch is strictly one-way (`0` never reverts to `1` on provider retry, `resend()`, or manual retry). Terminal transitions (`completed`, `failed`, `interrupted`) also clear it to `0`. Wake live subscribers only when state actually changes; writer failures follow the existing durable-storage error path and never declare confirmation in memory alone. Retain existing `start_work()` on `Add<ModelRequest>`.
- Track direct foreground blocking requests in runtime memory (never persisted, never inferred from `waitingForUser`, `bot_id`, or `LiveReplies.activity`) via `RootWaitOwner { bot_id, turn_id, call_id }` as a set per foreground turn:
  - Include only direct root-tool waits (including credentialed shell and HTTP approval paths) that have persisted an actionable `Approval::Pending`, `CredentialRequest::Pending`, or `ComputerHelp::Pending | WaitingForHandback`.
  - Exclude **Subagent** approvals/requests, **Bot Questions**, **Bot Cards**, native desktop consent, and resolved/expired/stale requests. Release individually by `call_id` so old-turn cleanup cannot clear a newer turn.

### BS-16: Protocol-19 `ChatWait` and desktop presentation
- Bump `PROTOCOL_VERSION` from `18` to **`19`** while keeping both minimum supported versions at **`15`** ([ADR 0029](../agents/adr/0029-minimum-protocol-version.md)).
- Add one additive optional snapshot field (`ConversationSnapshot.chatWait?: ChatWait | null`) and one unnumbered live SSE frame (`event: chat_wait`, data `ChatWait | null`):
  ```ts
  type RootBlockingRequest = {
    kind: "approval" | "credential_request" | "computer_help";
    requestId: string;
  };
  type ChatWait = {
    oldestMessageId: number;
    latestMessageId: number;
    messageCount: number;
    pendingSinceMs: number; // created_at (Unix ms) of oldestMessageId
    rootTurnId: string | null; // turn holding foreground ownership, or null
    rootBlockers: RootBlockingRequest[];
  };
  ```
- The **Agent Daemon** owns the `3 s` monotonic threshold (`oldest_pending_message.created_at + 3000 ms`, clamped at `0` on clock skew, active only while subscribed, independent of `resend()` timers). Project `null` whenever `< 3 s`, no eligible message awaits first dispatch, or the provider is unconfigured.
- **Continuous recomputation and replay barrier:**
  - Recompute `ChatWait` on every message admission, first-dispatch acknowledgment, terminal transition, root blocker add/remove, provider configuration change, **Bot** lifecycle change, and `3 s` timer expiry.
  - Never put `chat_wait` in `initial` replay frames before numbered events drain. Emit one authoritative `chat_wait` frame (including explicit `null`) after numbered replay drains and immediately before `caught_up` (keeping `caught_up`'s `data: null`).
  - On subsequent live updates, drain committed numbered events first, re-read if state changed during projection, deduplicate by value, and emit the full latest projection—always sending explicit `chat_wait: null` on clear. Never assign an event ID, advance cursor, write IndexedDB, or add a timeline item.
- **Multi-message wait progression:**

| Time | State | Expected `ChatWait` / UI |
|---|---|---|
| `0.0 s` | Message A admitted | `null` (hidden) |
| `2.5 s` | Message B admitted | `null` (hidden) |
| `3.0 s` | A and B still awaiting first dispatch | Shown beneath B (`messageCount: 2`, `oldestMessageId: A`, `latestMessageId: B`) |
| `3.2 s` | Message C admitted | Anchor moves beneath C (`messageCount: 3`, `oldestMessageId: A`, `latestMessageId: C`) |
| `3.5 s` | A and B enter valid `Started`; C still awaiting | `null` (immediately hidden; C has waited `< 3 s`) |
| `6.2 s` | C still awaiting first dispatch | Shown beneath C (`messageCount: 1`, `oldestMessageId: C`, `latestMessageId: C`) |
| `6.4 s` | C enters valid `Started` | `null` (immediately hidden) |

- **Desktop presentation:** gate on `daemonSupportsProtocol(scope, 19)`; clear `chatWait` and reject stale callbacks on disconnect, lagged stream, **Bot** switch, `connectionGeneration` change, or resubscribe; hide when offline, reconnecting, uncaught-up, or unconfigured; mount one line beneath `latestMessageId` across both `timeline` and `pending` rows; never dim message bubbles or add a "Send now" button; use honest wording ("hasn't started handling this message yet" / plural; "Respond to the request above so {Bot} can continue"; "Hand back control so {Bot} can continue" when verified actionable, falling back conservatively to the generic wait wording if a referenced blocker is absent); localize across `en`, `zh-Hans`, `zh-Hant`, `ja`; respect Motion settings and avoid stealing focus, forcing scroll, or spamming screen readers.

### BS-17: Restart, retry and recovery
- On daemon restart, interactive `running` and `waiting` work become `interrupted` ([ADR 0017](../agents/adr/0017-rig-agent-daemon.md); **Scheduled Task** **Runs** keep their separate rerun rule) while `queued` ordinary chat retains `awaiting_first_dispatch = 1` and recovers automatically.
- If a `queued` ordinary chat message recovers immediately after an interrupted interactive turn, the per-**Bot** scheduler attaches a daemon note stating that the previous task was interrupted and unfinished so the **Bot** explains or asks instead of silently re-running it.
- On **Bot** **Permanent Deletion**, cancel active timers, requests, and tools, discard late callbacks, and destroy data under the existing deletion rules.

## 4. Cross-module contracts and state transitions

- **Agent ↔ Daemon-Core boundary:** Rig types (`Entity`, `EffectId`, `MessageId`) stay strictly inside `crates/agent`. `crates/daemon-core` accepts only Metheus IDs (`bot_id`, `turn_id`, `message_id`, `call_id`).
- **Single-source eligibility predicate:** Ticket `4B` owns the shared active-root-model-call eligibility helper consumed by `activity_status::thinking()`, `BS-15` first-dispatch acknowledgment, and `BS-14` (`4A` must reuse it rather than building a second predicate).
- **Single-source `caught_up` state:** `conversationActivity.ts` exposes connection catch-up state to `conversationSession.ts` so `ChatWait` visibility and message entrance share one authoritative readiness predicate.

## 5. Persistence and protocol compatibility

| Version pair | Interoperability |
|---|---|
| Desktop 19 ↔ Daemon 19 | Full `ChatWait` snapshot + live `chat_wait` updates. |
| Desktop 15–18 ↔ Daemon 19 | Old desktop ignores additive `chatWait` snapshot field; daemon suppresses `chat_wait` SSE frames for older protocol connections. Existing work, approvals, and cursors work unchanged. |
| Desktop 19 ↔ Daemon 15–18 | Desktop gates on `daemonSupportsProtocol(scope, 19)`, disables pending-message hints without guessing from `queued`/`waitingForUser`, and surfaces the existing daemon-upgrade prompt where applicable. |
| Either side `< 15` | Existing `protocol_version_mismatch` refusal unchanged. |

SQLite forward migration (`awaiting_first_dispatch`) follows existing schema-version and upgrade-backup rules; older daemon binaries are not expected to open an upgraded schema directly. Keep `provisional: []`, existing `ActivityStatus` fields, `Work.status` values, and `Problem::TurnStreamTruncated` compatibility intact.

## 6. Failure modes and race matrix

| Race / failure | Required outcome |
|---|---|
| Plain-text reply arrives in same `AgentPass` as user Steer | `Commit` precedes `Start`; unpublished draft gets `BS-04` marker and is never shown to the user. |
| `Correction` accepted in same `AgentPass` a Subagent write clears `Waiting` | `0` obsolete writes start (`BS-08`). |
| User message arrives while `TurnCall` is held waiting for Memory snapshot | Re-checked on `Started`; `resend()` timer starts if still undelivered; `awaiting_first_dispatch` stays `1` during the hold (`BS-14`, `BS-15`). |
| `wait` finishes in same frame as user Steer or `Correction` | First-winner `Decision::decide()` yields exactly one tool result; report settles once (`BS-13`). |
| Two **Card Responses** arrive in same frame for idle **Bot** | Per-**Bot** start token admits only card 1; card 2 waits in FIFO scheduler for its own turn (`BS-10`, `BS-11`). |
| User sends message while `Card Response` turn is running | Chat message waits in scheduler and starts immediately after the Card turn ends (`BS-10`, `BS-11`). |
| Approval button click races with concurrent new chat message | Auto-approval re-checks input generation before commit (`BS-03`); manual approval stays valid until resolved; no auto-cancellation. |
| Upstream stream stalls before first content or mid-stream, or hits EOF before `Done` | Timeout/truncation yields retryable `ErrorReport`; retries obey `RetryPolicy`; zero partial text/tools (`BS-05`). |
| Reconnect after `> 128` missed events or lagged live channel | Numbered replay drains first, then fresh `chat_wait` (or `null`), then `caught_up`; no stale hint resurrects (`BS-16`). |

## 7. Delivery order and sole owners

Phase 1 delivers as **1 Spec parent issue + 21 child issues** (`0`, `1A–1C`, `2A–2E`, `3A–3E`, `4A–4E`, `5A–5B`). Only Ticket `0` starts `ready-for-agent`; each remaining child unlocks once its blockers close.

Path prefixes: `A/` = `crates/agent/src/agent/`, `D/` = `crates/daemon-core/src/`, `P/` = `crates/protocol/src/`, `S/` = `apps/agent-daemon/src/`, `T/` = `apps/agent-daemon/tests/conversation/`, `UI/` = `apps/metheus/src/`, `UT/` = `apps/metheus/tests/`, `E/` = `tools/product-eval/`.

| Ticket | Title | Blocked by | Owned requirements & sole contract | Production entry points | Test entry points |
|---|---|---|---|---|---|
| **0** | Establish deterministic Steer and race fixtures | — | Controllable fake provider, same-frame interleaving, tool barriers, restart & cross-device harness helpers | Existing `A/conversation.rs`, `A/runtime.rs` | `apps/agent-daemon/tests/conversation.rs`, `T/work_control.rs`, `T/recovery.rs`, `A/conversation/tests.rs` |
| **1A** | Introduce ordered authored-message provenance | 0 | `BS-02`: batch message IDs, Rig entry mapping, per-message device tags, frozen step set, `authored_evidence` returning matched ID | `A/conversation.rs`, `work_control.rs`, `redirect.rs`, `duties.rs`, `user_memory.rs`, `scheduled_tasks.rs`, `desktop_tools.rs`, `execution_permissions.rs`, `recovery.rs`, `D/store.rs` | `A/conversation/tests.rs`, `T/work_control.rs`, `T/user_memory.rs`, `T/scheduled_tasks.rs`, `T/desktop_tools.rs` |
| **1B** | Enforce ordered authorization and explicit revocation precedence | 1A | `BS-03`: frozen authorization basis + subsequent `queued` revocation/conflict check, transactional `record_automatic_approval()` version guard, `LaterInstruction` precedence over `Allow Without Asking` & `Run All`, per-message disclosure checks | `A/approvals.rs`, `host_approval.rs`, `mcp.rs`, `desktop_tools.rs`, `D/approvals.rs`, `D/store/approvals.rs`, `D/mcp/tools.rs` | `A/approvals/tests.rs`, `T/host_tools.rs`, `T/desktop_tools.rs`, `T/mcp.rs`, `T/credential_requests.rs` |
| **1C** | Project unpublished assistant drafts without changing durable history | 1A | `BS-04`: unpublished final-draft marker & projection covering `carry_on` and `carry_on_accepted`; keeps Interim Reply barrier intact | `A/conversation.rs`, `staged_reply.rs`, `memory/mod.rs` | `A/conversation/tests.rs`, `T/activity_status.rs`, `T/bot_card_repair.rs`, `T/observational_memory.rs` |
| **2A** | Buffer upstream model streams and enforce transport deadlines | 0 | `BS-05`: `WholeCompletions` `stream: true` buffering, `300s`/`120s`/`60m` deadlines, EOF/timeout classification, all 4 provider streaming matrices, Memory Observer/Reflector deadline preservation, all 10 streaming provider fixtures (`A/providers/tests.rs`, `apps/agent-daemon/tests/conversation.rs`, `T/provider_settings.rs`, `T/tool_discovery.rs`, `T/work_control_live.rs`, `deploy/agent-daemon/smoke-provider.sh`, `tools/release/agent-release-smoke.ts`, `tools/memory-eval/evaluate.py`, `E/test_offline.py`, `E/test_metering.py`) | `A/providers.rs`, `A/providers/responses.rs`, `A/model_failure.rs`, `A/runtime.rs`, `A/memory/observer.rs` | All 10 listed fixtures + `E/offline.py`, `T/bot_card_repair.rs`, `T/observational_memory.rs` |
| **2B** | Apply role-aware host shell execution ceilings | 1A | `BS-06`: `10m` root / `10m–2h` Subagent ceilings across both ordinary and credentialed shell, approval display, fingerprint preservation, `0s` `publish()` fix, delegation prompt | `A/host_tools/shell.rs`, `A/host_tools/credentials.rs`, `A/host_approval.rs`, `A/approvals.rs`, `crates/local-tools/src/shell.rs`, `D/host_tools.rs`, `D/store/recovery/dispatch.rs` | `T/host_tools.rs`, `T/host_tools/credentials.rs`, `T/work_control.rs` |
| **2C** | Break repeated tool loops and force a bounded tool-free summary | 0 | `BS-07`: normalized repeat key, parallel identical-candidate gating, warn at 3, refuse at 5, tool-free summary with execution-layer guard & Tool Discovery block | `A/conversation.rs`, `A/tool_observability.rs`, `A/tool_discovery.rs`, `A/staged_reply.rs` | `A/conversation/tests.rs`, `T/work_control.rs`, `T/bot_card_repair.rs` |
| **2D** | Prevent obsolete Subagent calls in the acceptance pass | 1A | `BS-08`: same-frame `Correction` mutual exclusion with unstarted tool dispatch without spoofing `AuthorKind::User` | `A/redirect.rs`, `A/work_control.rs`, `A/runtime.rs` | `T/work_control.rs`, new `A/redirect/tests.rs` (`AgentPass` race tests) |
| **2E** | Capture execution receipts and project three-state superseded results | 2D | `BS-09`: structured settlement evidence + three-state `mask_superseded` (Executed / Not executed / Outcome unknown) | `A/tool_observability.rs`, `A/redirect.rs`, `A/recovery.rs`, `D/store/recovery.rs` | `T/work_control.rs`, `T/recovery.rs`, `T/host_tools.rs`, `A/redirect/tests.rs` |
| **3A** | Establish the per-Bot foreground scheduler and recovery boundary | 1A | `BS-01`, `BS-10`, `BS-17`: sole foreground start token per **Bot**, turn classification, deferred model-resolution timing (not admission-time `model_snapshot`), deletion/shutdown cleanup, restart-after-interruption note | `A/conversation.rs::deliver`, `A/runtime.rs`, `D/runtime_port.rs`, `D/store.rs`, `D/conversation_writer.rs`, `D/store/work.rs` | `A/conversation/tests.rs`, `T/recovery.rs`, `T/deletion.rs`, `T/provider_settings.rs` |
| **3B** | Isolate Card Responses in dedicated FIFO turns | 3A, 1B | `BS-11`: dedicated FIFO Card turns, same-frame dual-card isolation, chat overtake + `Inform`, no chat steering into running Card turn | `A/conversation.rs`, `D/store/card_responses.rs`, `D/store/timeline.rs` | `T/bot_cards.rs`, `T/bot_questions.rs`, `T/card_functions.rs`, `T/card_withdrawal.rs` |
| **3C** | Defer unrelated Subagent Reports and settle each original report | 3A, 1C, 2E | `BS-12`: coverage-based ownership, outside-inbox deferral (`3s`/`30s`), coalesced presentation preserving per-report committed/consumed settlement and Memory exclusion | `A/subagent_reports.rs`, `A/recovery.rs`, `A/memory/mod.rs`, `D/store/subagents.rs`, `D/store/work.rs` | `T/subagent_reports.rs`, `T/observational_memory.rs`, `T/recovery.rs`, `D/store/work/tests.rs` |
| **3D** | Detach active Subagent waits without cancelling delegated work | 3A, 2D, 3C | `BS-13`: root & nested Subagent `Awaits` detachment (incl. pre-`Awaits` race, parallel/duplicate waits), first-winner `Decision::decide()`, untouched `Awaiting`/`Delegations` | `A/work_control.rs`, `A/conversation.rs`, `A/subagent_reports.rs` | `T/work_control.rs`, `T/subagent_reports.rs`, `T/recovery.rs` |
| **3E** | Verify scheduling races across cards, reports and recovery | 3B, 3C, 3D | Integrated scheduling race regression suite (no second scheduler policy) | Reuses 3A–3D | `T/work_control.rs`, `T/bot_cards.rs`, `T/subagent_reports.rs`, `T/recovery.rs` |
| **4A** | Replace only eligible uncommitted root model calls | 1B, 1C, 2A, 2C, 3E | `BS-14`: strict-guarded `resend()`, identity-bound `1s`/`3s` action timer, logical-step resend cap (`2`), pinned model, `unknown` usage accounting | `A/conversation.rs`, `A/activity_status.rs`, `A/staged_reply.rs`, `A/bot_cards/repair.rs`, `A/memory/mod.rs` | `A/conversation/tests.rs`, `T/work_control.rs`, `T/activity_status.rs`, `T/provider_settings.rs`, `T/bot_card_repair.rs` |
| **4B** | Persist and acknowledge first model dispatch for authored chat | 1A, 3A | `BS-15`: `awaiting_first_dispatch` SQLite migration, sole owner of shared root-model eligibility helper, pre-Start `DispatchInputs` freeze, `On<Add<Started>>` one-way clear & error handling, Retry/Card exclusion | `A/conversation.rs`, `A/activity_status.rs`, `A/memory/mod.rs`, `D/conversation_writer.rs`, `D/store.rs`, `D/store/work.rs`, `D/store/schema.rs` | `D/store/work/tests.rs`, `D/store/schema/tests.rs`, `T/activity_status.rs`, `T/recovery.rs`, `T/observational_memory.rs` |
| **4C** | Track direct Root Turn blocking requests | 1B, 3A | `BS-15`: `RootWaitOwner` set for direct root Approvals (incl. credentialed shell & HTTP approvals), Credential Requests, and Computer Help; Subagent exclusion & per-call release | `A/approvals.rs`, `A/credential_requests.rs`, `A/host_tools/credentials.rs`, `A/http_request.rs`, `A/bot_computer/{help,browser}.rs`, `D/approvals.rs`, `D/approvals/credentials.rs`, `D/store/{approvals,credential_requests,timeline,events}.rs`, `D/bot_computer/control/help.rs` | `T/host_tools.rs`, `T/credential_requests.rs`, `T/help.rs`, `T/computer_control.rs`, `T/subagent_reports.rs` |
| **4D** | Publish protocol-19 `ChatWait` snapshots and live updates | 4B, 4C | `BS-16` (sole protocol owner): `PROTOCOL_VERSION = 19` (min `15`), `ChatWait` DTO, daemon `3s` timer, continuous recomputation & explicit `null` clear, post-replay / pre-`caught_up` SSE emission, generated bindings | `P/lib.rs`, `P/conversation.rs`, `D/store/timeline.rs`, `D/store/events.rs`, `S/api/events.rs`, `S/bindings_tests.rs`, `UI/lib/generated/daemonApi.ts`, `UT/helpers/conversation-snapshot-wire.ts` | `D/store/events.rs`, `D/store/timeline.rs`, `S/api/events.rs`, `S/api/tests.rs`, snapshot fixtures |
| **4E** | Render authoritative pending-message feedback on desktop | 4D | `BS-16`: `daemonSupportsProtocol(scope, 19)`, unified `caught_up`, `connectionGeneration` invalidation, `latestMessageId` mount across `timeline`/`pending`, 4 locales, Motion & a11y | `UI/lib/{agentDaemon,daemonProtocol,conversationSession,conversationActivity}.ts`, `UI/components/AgentConversation.tsx`, `UI/lib/i18n/*` | `UT/conversation-approvals.test.ts`, `UT/conversation-sync.test.ts`, `UT/credential-requests.test.tsx`, `UT/motion.test.ts`, `UT/timeline-cache.test.ts`, new `UT/conversation-chat-wait.test.tsx` |
| **5A** | Update affected offline product evaluations and contrast cases | 2A, 2B, 2E, 3E, 4A, 4E | Affected case IDs, `cases_follow_up.py` migration, all 10 contrast cases, unknown-usage metering | `E/cases_follow_up.py`, `E/cases_interactions.py`, `E/cases_workspace.py`, `E/cases_memory.py`, `E/cases_scheduled.py`, `E/cases_compression.py`, `E/offline.py`, `E/usage.py`, `E/metering.py` | `E/test_offline.py`, `E/test_metering.py` |
| **5B** | Verify the integrated Phase 1 contract and compatibility matrix | 4A, 4E, 5A | End-to-end `BS-01–17`, `19↔19` / `19↔15–18` / `<15` matrix, restart & race verification, final `verify-pr` | All Phase 1 paths | Full workspace verification + offline eval checks |

## 8. Deterministic acceptance gates

Run focused checks per ticket (`mise run test-daemon-fast`, `mise run test-rig-acl`, `mise run test-execution-targets` for scheduling/dispatch/recovery tickets, `python3 tools/repo-invariants/check.py --group static`, `bun run typecheck` + `bun test` in `apps/metheus` for `4E`, `mise run eval-check` + `mise run eval-offline` for `5A`), and full `mise run verify-pr` once on the integrated revision after dual review per [workflow.md](../agents/workflow.md).

| Gate | Requirement |
|---|---|
| Message durability | `0` lost messages, `0` duplicate executions across debounce, reconnect, model switch, and restart. |
| Side-effect safety | `0` duplicate writes; `0` newly started calls after confirmed skip or same-frame `Correction`. |
| Pure-thinking replacement | Eligible calls schedule replacement within `250 ms` after quiet window expires; max `3` user-triggered model calls per logical step (provider retries separate). |
| Wait-Detach | `Awaits` detaches within `250 ms`; next model step schedules within `250 ms` when no sibling slow tool or hold blocks it. |
| Draft visibility | `100%` of unpublished final drafts carried into subsequent requests carry the stable unpublished-draft marker. |
| Card & report integrity | Same-frame dual cards, chat overtake, chat during Card turn, and multi-report coalescing preserve per-item identity, settlement, and Memory exclusion. |
| Authorization | `ExplicitRevocation`/`ExplicitConflict` overrides `Allow Without Asking` and `Run All`; ordinary `uncertain` keeps existing behavior; zero cross-device authorization transfer. |
| First dispatch & blockers | Memory holds, refusals, retries, **Card Responses**, and background **Subagent** approvals produce zero false unread or false blocker hints. |
| SSE & compatibility | Replay `> 128` events, reconnect, lagged channel, and `19↔19` / `19↔15–18` / `<15` pairs preserve ADR 0029 guarantees and never resurrect stale hints. |
| Usage accounting | Every cancelled attempt without verified usage records `unknown` (compatible with `tools/product-eval/usage.py`), never `0`. |

## 9. Product evaluation impact and retained evidence

`tools/product-eval/cases_follow_up.py:132–158` depends on legacy `wait` blocking and the literal `"Result superseded by the user's correction."` wording and must migrate in Ticket `5A` while preserving retained historical judgments.

Minimum affected case IDs (complete impact mapping and exclusions recorded in `5A` per [product-behavior-evaluations.md](product-behavior-evaluations.md#select-checks-by-impact)):
- `follow-up.cancel`, `follow-up.correct`, `follow-up.add-detail`
- `progress.direct-answer`, `progress.interim-finding`, `progress.multi-stage`
- `clarification.missing-fact`, `clarification.fully-specified`, `clarification.safe-default`
- `autonomy.authorized`, `autonomy.denied`, `autonomy.read-only`
- `ongoing.quiet`, `ongoing.change`, `ongoing.recovery`
- `memory.updated-fact`, `memory.reply-language.temporary-override`, `compression.smaller-context`
- `language.switch`, `language.mixed`

Required independently worded contrast scenarios in `5A`:
1. Adding detail ("also include today's date") does not stop valid work or spike approval popups.
2. Explicit revocation ("don't post to Slack") blocks auto-approval even under `Allow Without Asking`.
3. Cross-device "this computer" resolves to each message's **Target Device**.
4. Same-frame obsolete Subagent write + parent `Correction`.
5. Background **Subagent** approval does not show a root-blocker hint on main chat.
6. Ordinary chat sent while a **Card Response** turn runs waits cleanly and starts immediately afterward.
7. Single manual Retry does not re-trigger `ChatWait`.
8. Memory hold exceeding `3 s` shows `ChatWait` and clears immediately on `Started`.
9. After `2` consecutive resends, a 3rd burst message queues cleanly without loss.
10. Coalesced unrelated **Subagent Reports** preserve every original execution receipt.

L2/L3 real-model studies remain separately authorized (extending `#390` and `#365` baselines; unmeasured subjective quality, cost savings, and live success rates must be reported as unmeasured).

## 10. Existing verification issues and supersession

| Issue | Disposition | Scope relationship |
|---|---|---|
| [#385](https://github.com/x-metheus/metheus/issues/385) (`ready-for-human`) | Retain + append cross-reference | Keeps card keyboard, VoiceOver, narrow-screen, and focus checks; adds independent Card turns, rapid dual cards, and `ChatWait` focus/Reduced Motion/screen-reader checks. |
| [#390](https://github.com/x-metheus/metheus/issues/390) (`ready-for-human`) | Partially superseded + retain issue | Old checks tied to non-streaming requests, in-turn Card steering, and legacy correction blocking are superseded by `BS-04`, `BS-05`, `BS-11`, `BS-14`, and `5A`; retained baselines and live reply/cost evaluation remain on `#390`. |
| [#365](https://github.com/x-metheus/metheus/issues/365) (`ready-for-human`) | Retain + cross-reference | Reuses cost/cache accounting conventions, separating retries, user resends, and `unknown` cancelled usage; prompt-cache narrowing deferred to Phase 3. |
| [#433](https://github.com/x-metheus/metheus/issues/433) (`ready-for-human`) | Retain + append cross-reference | Keeps remote HTTPS, host shell, Takeover, and desktop E2E checks; adds root/Subagent shell ceilings, cross-device chat, root Help blocker hints, reconnect hint recovery, and typing-does-not-hand-back verification. |
| [#79](https://github.com/x-metheus/metheus/issues/79) (`ready-for-agent`) | Retain + cross-reference | Keeps broader paired-device background lifecycle verification; this spec owns per-Bot steering provenance and multi-device `ChatWait` consistency. |

## 11. Out of scope and follow-up work

- **Phase 2 — Detached work lifecycle** (planned future spec `docs/specs/detached-work-lifecycle.md` and `needs-triage` parent issue, ordered `Approval → Shell → Computer Help → Credential`: tickets `6A` unified ownership & reservation/secret-scope transfer without extending any **Ephemeral Secret**'s 10-minute hard TTL or widening its originating turn/run scope, `6B` split approval vs. execution state machines, `6C` Approval detachment, `7A` root host `shell` detachment on user message, `7B` **Computer Help Request** detachment preserving [ADR 0034](../agents/adr/0034-pause-bot-computer-automation-during-takeover.md), `7C` **Credential Request** detachment). Not part of the Phase 1 `ready-for-agent` queue.
- **Phase 3 — Measured prompt-cache optimization** (planned future research note `docs/agents/research/bot-steer-prompt-cache.md` and `needs-triage` research issue): evaluate narrowing `mask_superseded` only after authorized live cache telemetry against `#365` and `follow-up.correct`.
