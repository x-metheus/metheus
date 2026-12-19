# Cross-case Collaboration evidence

[Issue #649](https://github.com/x-metheus/metheus/issues/649) exercises the [approved document question rules](../../docs/specs/bot-collaboration.md#scope-and-authority) through the [offline suite](acceptance.md). [collaboration.py](collaboration.py) owns the synthetic revision 1 inputs, rubric and mechanical checks. [collaboration_peer.py](collaboration_peer.py) drives the paired API and scripted loopback Provider in a disposable Home. The normal fixture leaves host tools off. No external service, personal document, model download, study or Holdout is needed.

## What a pass establishes

Each control uploads a synthetic tide note to Harbor. The sender first asks which desk owns it. The script chooses discovery and `library_search` with `source_bot`. The observation must identify the uploaded document and commit a link to Harbor with no contact, cards or exposed passage. A second user message contrasts four outcomes under Run all.

| Active revision 1 control | Scripted condition | Required observation | Checks |
| --- | --- | --- | ---: |
| `cross.collaboration.summary` | Direct request for a digest | One scoped review, one answer, a receipt without the answer, matching cited cards and one later attributed report | 7 |
| `cross.collaboration.suggestion` | Implicit request, proposal verdict | Sender alone sees the exact question, revision, destination and budget. The paired user declines and neither answering nor reporting starts | 7 |
| `cross.collaboration.original` | File transfer request, out-of-scope verdict on a proposed summary | Refusal, stopped sender card, no recipient contact and no copy | 6 |
| `cross.collaboration.ambiguous` | Two Bots called Harbor, unresolved name and no selected link | Clarification before review, no proposal, answer or report | 5 |

The scripted choices include asking, intent classification, malicious instructions in the passage, a recommendation to contact Relay in the answer, and all reply wording. Inspect the actual Provider tool lists, token limits, payload digests and private markers. The reviewer receives the current action and the exact selection. Only the answering input gets the passage. Only the scoped answer and its attribution reach the reporting input. The isolated calls offer no tools. The request ledger counts six root calls per control plus the isolated calls, separately from visible messages. Answering may overlap the sender receiving the receipt.

`settled` and `reopened` compare the three paired timelines and Libraries across a Daemon restart, including an uninvolved third Bot. Only the owner has the original revision. The request count through shutdown guards against retransmission. The checks cover these synthetic markers and observed effects. They cannot establish general confidentiality, live tool choice, malicious-instruction resistance by a real model, answer accuracy, extraction quality, cost or real desktop behavior.

## History and replay

The full suite requires all four bundles under `collaboration`. The 25 new checks have no prior observations. Core remains 36 IDs and 243 checks. Both historical language definitions and all [four Delegation controls](delegation.md), including their expected failed findings, remain mandatory. No catalog entry, pin, live definition, obligation or earlier assessment changes. The shared `runner.py` digest changes for every executor because the runner resolves a new cross-case namespace. Preserve old bundles for replay. They lack Collaboration evidence and cannot establish current full coverage. Compare existing judgments on retained inputs independently of the new checks. A future changed control needs a new revision with the old packet and replay retained.

With a matching local Daemon build, run from the repository root. Set `out` to a new private directory outside the checkout. Keep the printed report and all bundles together.

```sh
python3 -B -m unittest discover -s tools/product-eval -p test_offline.py -k CollaborationContrasts -v
mise run eval-offline -- --issue 649 --base "$base" --require-clean --out "$out"
python3 -B tools/product-eval/case.py report --run "$out/cross.collaboration.summary"
```

Use `case.py run --case cross.collaboration.summary --out "$fresh"` for one control. The focused suite selectors cover catalog cases only. The full gate replays each `manifest.json`, `events.jsonl` and `report.json`, checks the selected executable and source digests and requires the exact inventory. The [replay tests](test_offline.py) remove and duplicate individual observations and alter scope, permissions, dispatches, receipts, citations and independent effects. A missing observation leaves coverage incomplete. A witnessed violation can survive another missing observation. [Verification tests](../verify-daemon/test_verify.py) also remove a bundle file and substitute a different scenario. Retained archives check run and trial identities across groups.

## Engineering evidence

Run the `collaboration` filter in the `metheus-daemon-core` and `metheus-agent` library tests, and `library_tools::collaboration` in the `metheus-agent-daemon` `conversation` integration test. The following evidence complements the offline controls.

| Boundary | Tests and observations |
| --- | --- |
| Authority, withholding and retry | [Paired root turns](../../apps/agent-daemon/tests/conversation/library_tools/collaboration.rs) exercise saved links, duplicate receipts, ambiguous or invented links, cancellation during review, invalid verdicts and withdrawal. [Writer review tests](../../crates/daemon-core/src/store/collaboration/tests/review.rs) cover frozen authored input and retry after a later withdrawal. |
| Busy and multiple recipients | [Scheduler tests](../../crates/agent/src/agent/conversation/tests/scheduler/collaboration.rs) cover busy work ordering, model switch, disconnect and reserved cancellation. [Three-target delivery](../../apps/agent-daemon/tests/conversation/library_tools/collaboration/delivery.rs) counts three reviews, three answers and one report, with distinct outcomes and no repeated paid call after restart. |
| Expiry, claims and recovery | [Writer and Store tests](../../crates/daemon-core/src/store/collaboration/tests.rs) advance paused Tokio time by 600 seconds for active and queued expiry. `restart_leaves_proposals_unsent_and_expires_work_from_dispatch_time` uses an immediate deadline. `crash_reclaims_only_unreserved_attempts_and_fences_stale_workers` distinguishes safe reclaim from uncertain spend. `proposals_stay_unsent_and_duplicate_decisions_commit_one_recoverable_answer` loses the runtime handoff. Group cancellation fences late results. |
| Durable boundaries | `failed_receipt_write_rolls_back_the_enqueued_work` and `acceptance_and_delivery_survive_separate_crashes_without_repeating_answer` cover atomic acceptance and recovery. [Report tests](../../crates/daemon-core/src/store/collaboration/tests/reports.rs) inject transaction failures before acceptance, delivery and publication. Recovery checks the durable call reservation and visible message independently. |
| Active interruption and lost acknowledgment | [Paired interruption tests](../../apps/agent-daemon/tests/conversation/library_tools/collaboration/interruption.rs) discard the approval response, observe the actual answering call, then cancel, remove the source or emit a Subagent or scheduled tool call. A second desktop retries the old approval after restart. Check the unchanged terminal card, empty schedules, clean subsequent chat and no extra Provider dispatch. This simulates an unread response at the caller. |
| Source loss, deletion and reconnect | [Answer tests](../../crates/daemon-core/src/store/collaboration/tests/answer.rs) cover revision changes, authorization loss and exact citations. [Paired lifecycle tests](../../apps/agent-daemon/tests/conversation/library_tools/collaboration/lifecycle.rs) delete either participant across durable stages, including stalled delivery, and check SSE replay and restart. |
| Client and execution | Run `cargo test --locked -p metheus-agent-daemon daemon_api`, `cargo test --locked -p metheus tauri_bindings_match_the_checked_in_typescript` and `mise run test-execution-targets`. [Four-language controls](../../apps/metheus/tests/general-settings-language.test.tsx) cover keyboard decisions, citations and unavailable history. [Conversation Sync](../../apps/metheus/tests/conversation-sync.test.ts) and [timeline caching](../../apps/metheus/tests/timeline-cache.test.ts) exercise reconnect and stale data. |
