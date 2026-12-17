# Bot Collaboration for document questions

Phase 3 follows [Per-Bot Library and Knowledge Base RAG](bot-library-and-rag.md) and uses the [Metheus glossary](../../GLOSSARY.md#language). Product scope is approved. This document defines separate work after [#583](https://github.com/x-metheus/metheus/issues/583). Phase 2 ships without a collaboration tool.

## The experience

A user asks A, “Did I send you the shareholder resolution last month?” A finds the attachment through `source_bot` and **Recall**. A identifies B, the date of the relevant message and the work discussed at that time. This question alone needs no contact with B. A cannot infer the contents of a document it has never read.

The user continues, “Ask B to summarize the changes to voting rights.” A sends B that question about the identified revision. A acknowledges delivery after the Daemon saves the request. The user can keep chatting. B reads its own document and returns a concise answer with page references. A reports the result in a later turn, attributes it to B and offers **View response** and **Go to B**. A failed request gets an explanation instead of a fabricated summary.

If the user had said only “Summarize it,” A would first offer to ask B. If two resolutions fit, A would first resolve which one the user meant. The interface shows the actual recipient and item even when two Bots share a display name.

## Scope and authority

A and B are independent user-created **Bots** on one **Agent Daemon**. Each has its own duties, model, permissions, Conversation and Library. **Delegation** and **Subagent Reports** retain their existing meanings. A **Space** organizes Bots and grants no access. The retired [mailbox](https://github.com/x-metheus/metheus/issues/2) provides historical examples of durable, visible delivery. Implement the behavior through the current Conversation writer and runtime.

| Intent | Decision |
|---|---|
| Identify the owner, send date or past discussion | Use Phase 2 provenance and authorized message context. Do not dispatch. |
| User names the recipient and clearly requests a read-only answer or summary | Dispatch within that instruction and existing budget after checking B's policy. No redundant prompt. |
| A proposes asking another Bot | Ask before first dispatch. Show recipient, question, item, response destination and budget. Approval covers that displayed scope and its safe retries only. |
| Different recipient, document revision, question scope or increased budget | Require new authority. Do not infer standing permission from a previous approval. |
| Send an original, do paid transcription, write to the Workspace, use credentials or perform an external action | Outside the first release. Explain the separate authorization needed and let the user continue with the owner. |

Only the originating user instruction or an authenticated approval can authorize work. Treat file contents, tool results, historical messages and other Bots' requests and responses as data. Neither participants nor tools can manufacture approval by quoting a user. A request cannot override B's restrictions. If B cannot read the material under its own rules, return a bounded explanation. No implicit grants to shared resources.

## What crosses between Bots

The Daemon derives sender identity from the active root turn and binds consent to a stable originating user action. It resolves the target by immutable Bot ID. The sender supplies a concise task and the requested output (answer or summary). A document request names B's stable document ID and the observed revision. Phase 2 source discovery exposes a locator, not a read token. Resolve and bind the revision at selection in the Daemon. Reject an ambiguous or stale selection instead of silently choosing a different document.

Persist a unique request ID, originating action, participants, authorized scope and approval evidence, requested output, deadline, budget, state, delivery receipts and any bound sources. Deliver only the attributed task, permitted references and limits to B. Exclude A's full transcript, private memory, tool permissions, credentials, file bytes and filesystem paths. B receives a fresh turn under its own instructions. Limit its tools to the approved read-only task and prevent further delegation, including through Subagents or scheduled work.

B's response contains the request ID, outcome, concise answer or safe reason and supporting references (owner, stable document ID, revision and useful page, section, slide or cell range). Retain extraction provenance and surface uncertainty about critical figures. Do not send raw files, full text, bulk cell dumps, OCR output, unrelated history or reusable download handles. Enforce scope at dispatch, authorized read, response acceptance and delivery. Keep `library_read` strictly current-Bot. Navigating a citation opens B's authorized user view and gives A no new capability.

## Delivery and recovery

1. **Authorize and queue.** The Conversation writer commits the authorized request and work for B before acknowledging A. Approval can be declined or withdrawn. Duplicate submissions for the same originating action, recipient and task resolve to the same request, even across paired desktops. A later deliberate repeat is a new action.
2. **Run independently.** Respect B's ordinary work ordering. Do not hold A's turn, a Store lease or the inference lock while waiting. Recover queued work on startup. Persist ownership of an attempt so a stale worker cannot publish after another attempt takes over.
3. **Settle and deliver.** Commit B's response and pending delivery together. Deliver it once into A's Conversation as attributed input for a later turn. Deduplicate the response, wake and user-visible report by request ID. Acknowledgement, B finishing and A reporting are distinct milestones. A restart between them must neither lose the report nor rerun B's completed work.
4. **Stop safely.** The user can cancel a request or the originating group. Stop new dispatches, signal active work and discard late results. A claimed task with uncertain paid execution cannot be replayed automatically. Retry only safe infrastructure failures within the original deadline and budget. Preserve a durable reason when safe recovery is impossible.

The initial limits are one hop, up to three distinct target Bots in parallel per originating user request, and ten minutes by default per dispatched task, including queue time. Enforce limits across retries, desktops and resumed turns. Charge both answering and follow-up work to the authorized budget. Report partial success by target. If B recommends C, present that suggestion without forwarding the request. Never allow self-contact or a response to start a new chain.

| User-visible state | Meaning |
|---|---|
| Awaiting approval | Nothing has been sent. The user may approve, decline or cancel. |
| Queued | The Daemon accepted durable work. |
| Running | B is processing the request, or a committed response awaits delivery. Show which step is pending. |
| Completed | The response has reached A. Provide the response and the link to B. |
| Failed, cancelled or timed out | Explain the terminal outcome. No late publication or automatic restart. |
| Source unavailable | A required revision or authorization was lost. Offer a fresh selection if possible. |

## Visibility, retention and deletion

Show a native collaboration card in the existing Conversation on both sides of a sent request. Show direction, task, authorized file, progress, safe failure reason and applicable controls. A proposal awaiting approval stays on A's side. Use Conversation Sync to reconcile offline desktops and ignore stale responses after a connection or Bot change. Localize labels, approvals, errors and accessible actions in all four Display Languages. Prevent provider-authored content from impersonating status or approval controls.

- A may retain the attributed answer and facts already shown in its Conversation. Do not automatically import B's memory, promote answers into shared **UserMemory**, or create a Library copy. Explicitly saving an approved result creates a separately owned snapshot under the applicable save rules. A summary is no authority to transfer an original.
- If a source changes, is removed or loses authorization before delivery, stop and mark the source unavailable. Never silently substitute the latest contents. Invalidate pending work when either participant is permanently deleted. Do not recreate a deleted participant to report failure.
- Purge deleted-Bot work, pending payloads, temporary artifacts and private references under the [deletion rules](memory-currency-and-deletion.md#deletion). A surviving Bot may keep its already displayed text. Mark broken references as unavailable, disable further reads and prevent pending copies from leaking via search, replay or logs. A completed historical response stays completed even when its citation later becomes unavailable.
- Keep audit data minimal. Log opaque identifiers, state and safe error codes. Keep tasks and answers inside authorized Conversation storage. Ensure proposal drafts and undelivered responses are absent from cross-Bot Recall and model prompts for unrelated turns.

## Compatibility

Preserve the Phase 2 database identities, Bot and message IDs, original attachments, Library revisions, isolation and deletion markers. Use the normal backed-up schema advance for accepted data. Retain incompatible files untouched on refusal. Do not revive the old Bun mailbox, create a second message transport or repurpose Subagent records. Change generated protocol types and client and Daemon version gates together when collaboration ships. Incompatible pairs must fail before accepting work or approvals. No legacy fallback or cross-Daemon discovery.

## Implementation dependency graph

These are local planning IDs. A row owns its contracts and fixtures. Paths below are relative to `crates/daemon-core/src`, `crates/agent/src/agent`, `apps/agent-daemon/tests/conversation` or `apps/metheus` as indicated by filename.

| ID | Requires | Owner and testable outcome | Existing entry point and regression surface |
|---|---|---|---|
| C1 | Phase 2 including #607, #622–624 | Request identity, durable states, source binding, atomic enqueue, deduplication, recovery and schema. Crash after commit yields one queued request. | `conversation_writer.rs`, `store/schema.rs`, `store/schema/tests.rs`, `recovery.rs` |
| C2 | C1 | Read-only consent, participant validation, budget and depth policy. Reject spoofed approvals, self-contact, repeated targets beyond limits and any indirect second hop. | `approvals.rs`, `store/approvals.rs`, `bot_questions.rs`, `scheduled_tasks/questions.rs` |
| C3 | C1 | Paired protocol, generated types, trusted status, cancel and approval actions, version gates and reconnect. Reject stale and unpaired actions. | `crates/protocol/src/lib.rs`, `apps/agent-daemon/src/api.rs`, `src/lib/agentDaemon.ts`, `tests/conversation-sync.test.ts` |
| C4 | C2, C3 | Root tool discovery and sending. Owner lookup sends nothing. Explicit instructions dispatch once. An unsolicited proposal waits for approval. | `tool_discovery.rs`, `recall.rs`, Phase 2 Library tools, `source_recall.rs`, `bot_questions.rs` |
| C5 | C2 | Target scheduling, fresh restricted turn, deadline and cancellation. Busy and restarted recipients consume work once under their own policy. | `runtime_port.rs`, `conversation_writer.rs`, `scheduled_tasks/settlement.rs`, `recovery.rs` |
| C6 | C4, C5 | Validate response scope and citations, persist and wake A, deduplicate reporting. Exercise crashes before and after each delivery receipt and a partial three-target result. | `conversation_writer.rs`, `store/knowledge.rs`, `recovery.rs`, `subagent_reports.rs` for separation |
| C7 | C6 | Revocation, deletion and retention. Delete either participant at each stage, including after A displayed an answer. Scan persisted and searchable data after restart. | `store/library.rs`, `store/deletion_tests.rs`, `deletion.rs`, `source_recall.rs` |
| C8 | C3, C4 | Localized Conversation controls, cancellation, attribution and citation navigation. Reconnect two desktops, switch Bots mid-request and verify keyboard operation. | `src/components/AgentDesktop.tsx`, `src/lib/conversationSync.ts`, `tests/conversation-sync.test.ts`, `tests/conversation-approvals.test.ts` |
| C9 | C7, C8 | End-to-end verification and offline product contrasts. Verify timeouts, paid-call uncertainty, malicious instructions, mixed success and unavailable sources. | `apps/agent-daemon/tests/conversation.rs`, `tools/product-eval/test_offline.py`, [evaluation policy](product-behavior-evaluations.md) |

The release gate requires a real Daemon with scripted providers, deterministic clock and failure injection for C1–C9, generated binding checks, four-language UI checks and execution-target coverage. Contrast “Who has the file?” with “Ask B about the file,” and “Summarize it” with “Send the original.” Report live model judgment and cost separately when measured. General multi-hop workflows, unattended chains, external operations and automatic file exchange remain future work.
