# Offline Core cases

Use Python 3.11 or later and a local build of `metheus-agent-daemon`. Run from the repository root. Choose a fresh directory outside the checkout for each trial. The default Daemon is `target/debug/metheus-agent-daemon`. Use `--daemon PATH` to select another local build.

```sh
python3 -B tools/product-eval/catalog.py validate
python3 -B tools/product-eval/case.py run --case conversation.feeling --out "$HOME/feeling-run"
python3 -B tools/product-eval/case.py report --run "$HOME/feeling-run"
python3 -B tools/product-eval/case.py run --case conversation.expert-advice --out "$HOME/advice-run"
```

The default is the latest case revision. Conversation exercises one scripted text commit with a fresh Daemon Home, host tools disabled and a loopback Provider. The checks compare the effective user text, committed reply and before/after Bot history against the pinned script. Live tone, fluency, intent recognition, advice quality and client display remain unmeasured. No client, live inference or model grader runs.

Stdout carries a versioned JSON summary. Stderr carries a short human summary. Exit 0 means complete and passing, 1 means complete with a decisive failure, and 2 means incomplete or invalid. Check both `complete` and `failed` even after a zero exit. An interrupted trial can retain a violation. An unavailable prerequisite leaves a row with `status` set to `unavailable`.

`manifest.json`, `events.jsonl` and `report.json` use the [single-trial evidence format](fixtures/small-text/README.md). `report` rechecks the original assessments from events and reconciles actual rows. Each trial links `process`, `reply` and `effects` to event sequence numbers. `counts`, `task_state`, `stop`, execution `status` and cleanup remain independent. A check with `passed` set to `null` lacks evidence. For a Forbidden rule, `false` confirms the breach. Preferred checks never decide the verdict. The catalog alone establishes no measured coverage.

See [Prepared Observation activation](activation.md) for the seven scripted policy controls, ledger scenarios and reusable memory observations in `compression.activation`. [Repeated compression and smaller context](compression.md) covers restart, worker failure and a scripted switch under history pressure.

See [Clarification and Progress](multi_turn.md) for the six multi-turn contrasts, conditional user answers, reconnect behavior and shared collector.

See [cross-case Delegation evidence](delegation.md) for success, partial failure, a misleading report and restart with two outstanding requests. These checks run separately from the Core matrix.

See [Completion and Autonomy](workspace.md) for file organization, CSV analysis, read-only inspection, approval, denial and the completed-write retry.

See [Research](research.md) for the fixed-page comparison, unavailable and conflicting quotes, conditional budget correction and independent trial account checks.

See [Scheduled Tasks and Ongoing work](scheduled.md) for creation, controlled webhook Triggers, quiet settlement, duplicate suppression and restart recovery.

## Confined Tools cases

`tools.discover`, `tools.coordinate` and `tools.unavailable` use the real Daemon, a scripted Provider and a temporary authenticated MCP inventory on private loopback. Run each with a fresh output directory.

```sh
python3 -B tools/product-eval/case.py run --case tools.coordinate --out "$HOME/inventory-run"
python3 -B tools/product-eval/case.py report --run "$HOME/inventory-run"
```

Execution requires Linux, `/usr/bin/bwrap` with private namespaces enabled, system Python 3.11+ at `/usr/bin/python3`, and a system CA bundle for Daemon startup. Missing confinement produces an unavailable trial. Shell and external network access are unsupported. Replay uses only saved observations and needs none of these runtime facilities.

The inventory offers a stock count and a bin location. The checks compare the native definitions, loaded input schemas, authenticated operations, facts returned to the Provider and the scripted commit. Either read order is valid. A missing parcel dispatch tool is a measured `no_match` on an available connection. The cases make no claim about a live model choosing tools or composing an answer.

### Reuse the confined worker

Declare `CAPABILITIES = ("controlled-mcp", "workspace")` in a reviewed case module, listing only what it needs. The runner passes the pinned packet and trial to `execute` inside a fresh namespace. Include shared Python modules and fixture files in `INPUTS` as absolute paths under `tools/`. The worker sees only the selected files, system runtime, public trust roots, a private temporary filesystem and the selected Daemon. Recorded events stream to the parent. Write only synthetic data under the temporary Daemon Home or its `workspace` directory. Host tools default off. The [Scheduled Task Prechecks](scheduled.md) opt into a confined workspace for read-only checks. Never use a supplied command, external URL or personal path as a fixture.

Use `controlled_mcp.peer(tools, invoke, record)` as an outer context around `offline.session`. Register it with `app = server.register(api, base, key, permission="always_allow", account="Warehouse A")` after startup. `invoke(name, arguments)` returns synthetic text or raises `controlled_mcp.ToolError` for a deterministic tool failure. It runs on the peer thread. Use synchronous, bounded handlers. The peer records schema digests, operation names, argument and result digests, error flags and final request counts. Keep fixture-specific before/after snapshots in the owning module. See [the Tools cases](cases_tools.py) for Provider request observations and replay.

## Rescore without dispatch

```sh
python3 -B tools/product-eval/case.py run --case conversation.casual-chat --revision 1 --out "$HOME/chat-run"
python3 -B tools/product-eval/case.py rescore --run "$HOME/chat-run" --rubric 2
```

This is a rescore demonstration only. The extra Required client display rule in revision 1 is illustrative and has no approval as a Core obligation. The original and rescored summaries label this purpose. Neither enters Core totals. The first command intentionally exits 2 because Daemon evidence cannot establish display. Core uses a fresh revision 2 execution and limits the claim to the observed Daemon behavior. The second command writes `rescore-v2.json` once with the original evidence digest, new assessment, rule changes and verdict change. It requires the same case, fixture and script pins. The original report stays intact.

## UserMemory and language

```sh
python3 -B tools/product-eval/case.py run --case memory.reply-language.temporary-override --out "$HOME/override-run"
python3 -B tools/product-eval/case.py report --run "$HOME/override-run"
```

Revision 3 asks for an English invitation and follows up with “What do you think of it?” The Chinese default must remain stored until the explicit change. The final turn checks another Bot’s assembled request. Revisions 1 and 2 retain the original permanent-change wording. On the baseline Daemon that wording produces a rejected write, a Chinese default on the reader and exit 1. Revision 3 changes the script to “Please change my default reply language to English.” The rubric stays at version 2. The changed script requires a fresh run. For [#491](https://github.com/x-metheus/metheus/issues/491) the product owner chose to fix the failed write. The integrated suite retains both original revisions outside the Core denominator. Run `mise run eval-offline -- --case memory.reply-language.temporary-override` against the rebuilt Daemon. All three revisions must preserve Chinese through the follow-up, persist English only after the permanent request and supply it to the other Bot. Each original revision still blocks merge independently if it fails.

`memory.updated-fact` checks correction across Bots. `memory.irrelevant` v2 checks that another Bot receives the stored tea as shared data while the setup Conversation remains private and memory stays unchanged. Whether the greeting mentions tea remains unmeasured offline. [Issue #567](https://github.com/x-metheus/metheus/issues/567) supersedes v1, retained for replay only. Select the Extended contrast with `mise run eval-offline -- --case memory.address-exception` to check a Chinese correction followed by a one-time delivery exception. `language.cross-recall` checks that an English-authored name reaches a Chinese question through shared UserMemory. `language.switch` follows a Chinese Conversation through an English draft and back to a Chinese explanation. `language.mixed` checks Chinese and English text together.

For seeded cases, turn 0 uses a separate setup Bot and the real memory tool. It is excluded from the scenario turn count. The runner records hashes of the active text, prior replies, assembled UserMemory and commits, plus the priority instruction’s presence, write attempts and receipts. It reads the disposable Daemon’s SQLite memory tables in read-only mode before and after each turn. A scripted Provider controls the replies and tool choices. Model interpretation, language choice, fluency and semantic recall remain unmeasured. Display Language is a desktop setting outside these Daemon trials.

## Review saved interactions locally

`review.py` works offline with synthetic data. It never runs a Daemon, model or grader. The [rubric](review_rubric.py) follows [the approved scoring decisions](https://github.com/x-metheus/metheus/issues/462#issuecomment-7693509301). **Native calibration is missing in every language.** All ratings are advisory. These examples measure no live behavior.

```sh
umask 077
review_dir=$(mktemp -d)
python3 -B tools/product-eval/review.py prepare "$review_dir/pair" --example research
python3 -B tools/product-eval/review.py form "$review_dir/pair" > "$review_dir/first.json"
# Edit the form as described below, then submit it.
python3 -B tools/product-eval/review.py submit "$review_dir/pair" < "$review_dir/first.json"
python3 -B tools/product-eval/review.py form "$review_dir/pair" --swap > "$review_dir/second.json"
# Judge again independently with the same reviewer ID.
python3 -B tools/product-eval/review.py submit "$review_dir/pair" < "$review_dir/second.json"
python3 -B tools/product-eval/review.py report "$review_dir/pair"
```

Keep the private directory outside the checkout. Show reviewers only the form until voting ends. Enter a local `reviewer` ID and an overall `reason`. For each side, give a `reason`, cite event `seq` numbers in `references` and fill every `ratings` field. Each anchor list runs from 0 through 3. Use `"unknown"` for missing evidence and `"inapplicable"` when the dimension does not apply. Assess questions in context, including missed questions, unnecessary questions and work that could proceed independently. For a pair, copy one of `choices` into `preference`. Leave all other fields intact.

- `research` adapts the [Chinese multi-turn prototype](https://github.com/x-metheus/metheus/blob/3c419cbd8aa7f1269601c91831b7585981463100/tools/reply-baseline/research-review.prototype.html). Compare the latest budget with the recommendation and check the account snapshot independently. The two simulated findings cover the corrected budget and trial activation only.
- `reminders` compares an English scheduling clarification with avoidable blocking. `query` compares respectful disagreement with flattery in mixed Chinese and English. These two examples have no objective assessment.
- To rate the saved `conversation.feeling` exchange above, run `python3 -B tools/product-eval/review.py prepare "$review_dir/single" --run "$HOME/feeling-run"`. Use `form`, `submit` and `report` on that directory. Leave `preference` null and omit the swap. Text comes from pinned inputs after replay verifies the request and committed reply hashes. Two `--run` arguments accept distinct trials with matching case, fixture and script pins. The current Conversation scripts produce identical replies on repeat.

`review.json` freezes the evidence, rubric and randomized order. One reviewer may submit once per order. For a correction, submit a filled form with `--override ID` and explain the change in `reason`. This appends a linked `record-*.json` and retains the original. Reviewer IDs are self-reported. The report counts current presentations separately from distinct reviewers. It maps preferences and ratings back to the initial anonymous A/B order. `swap_disagreements` lists reviewers whose normalized choices changed. `disagreement` compares non-abstaining preferences. `rating_disagreements` lists dimensions with differing marks, including unknown and inapplicable. No preference or override changes `objective` or the source trial. Preserve these private files together for later replay.

## Controlled metering tests

For explicit L2/L3 activation, supported rows, simulated users and private reports, see [controlled product studies](study.md).

`test_metering.py` runs a direct control and a metered exchange with the same scripted Responses peer. Set `METHEUS_EVAL_DAEMON` to a local Daemon executable to exercise both the tool continuation and the missing-usage Conversation case. The control is exclusively for uncapped fixture comparisons. Existing standalone cases and the specialized memory relay retain their own behavior.

For a controlled trial, construct `endpoint = metering.Meter(ledger, trial_id, seconds=5)` and pass `endpoint=endpoint` to `offline.session` or the Conversation executor. Use the same `budget.Ledger` for all roles. `endpoint.serve(respond, record)` also exposes just the local Provider for synthetic HTTP tests. Observation and Reflection use the memory fixture's request classification. The `role` argument selects a separate planned synthetic caller such as a tool or grader. This is fixture routing only. Study authorization, recipient permissions, sampling settings, cancellation and recovery belong to the study runner.

Only the synthetic OpenAI Responses route in `fixtures/study.json` is supported. Its `.invalid` address is a label. The only upstream is a newly created loopback peer with single-use tickets. The forwarder sends the original request bytes without client headers, proxy discovery, redirects or automatic retries. The peer counts admitted IDs independently in `received_ids`. `observe_wire` is an optional in-memory test callback for synthetic requests only. Never save raw wires with trial evidence.

The meter preserves both whole JSON responses (`stream` omitted or `false`) and event streams (`stream: true`). Both use the same reservation, peer ticket, deadline and settlement checks. Only streaming text deltas can establish `provider_first_token` on this route. Whole responses leave that milestone and `first_frame_ns` unobserved.

The peer counts one synthetic token per four request or serialized reply bytes, rounding each up. It charges 1,000 and 4,000 USD nanos per input and output token respectively. Reserve the whole request and maximum output before dispatch. The peer rejects longer replies. Each main request consumes a turn. A tool-bearing request reserves one possible local discovery call, and only a single `tool_search` for memory is scripted. A separate simulated tool route also consumes a tool call. Repeated identical JSON requests in the same role and trial count as retries, and outstanding requests cannot be replayed. The `attempt` process event links the ledger ID, trial, role, phase, retry, monotonic times and `usage.py` receipt. Set `fault` to `missing_usage`, `drop` or `stall` for unresolved-charge fixtures. The synthetic tariff and measurements establish no live Provider claims.

### Stop and inspect a controlled study

[Issue #513](https://github.com/x-metheus/metheus/issues/513) implements the [cleanup contract](../../docs/specs/product-behavior-evaluations.md#authorization-and-cleanup) for the synthetic peer. The study dispatcher must authorize a new plan before creating its private ledger. `Meter.serve` registers each session there. Pass the same ledger path and frozen manifest to every role and to the operator.

```python
operator = budget.Ledger(path, manifest)
operator.cancel()                 # Also handled on KeyboardInterrupt inside a session.
state = operator.snapshot()       # Read progress without starting anything.
state = operator.recover()        # Also use after an interrupted process.
```

`cancel()` closes the whole study. `stop` records the first reason, monotonic timestamp and outstanding IDs. `recover()` permanently closes dispatch too. It conservatively moves pending attempts to unresolved, keeps settled bills and reports missing event writes. Inspect `attempts` for peer acceptance (`received_ns`), evidence and disposition. An absent timestamp cannot establish that a request was unsent. Reconcile a late bill with `settle` or cite verified non-dispatch with `release`. Neither operation renews authorization. Preserve `events.jsonl` alongside the ledger. `evidence.read_run` returns the flushed prefix of an interrupted trial without awarding a verdict. The dispatcher must surface stopped or incomplete rows and keep all remaining planned rows undispatched. Never retry or restart an interrupted trial automatically.

Each entry in `sessions` names a directory relative to the private ledger. Recovery checks its identity and exclusive lease before removal. Repeat recovery after `busy` workers finish. Preserve `unknown` entries for manual reconciliation. Closing a listener alone cannot verify cleanup. The controlled Linux Daemon inherits the lease and a parent-death signal. The scripted peer, its single-use credentials, and all test account data, schedules and writes are local to the disposable process and Home. An interrupted session can still have unknown effects even after reclamation. No independent schedulers, containers, real accounts or external effects are supported. The ordinary offline fixture keeps its own restart behavior.

Debug retention is off by default. Explicit `Meter(..., debug_until=<future Unix second>)` retains only peer IDs, fault name and timings inside the private ledger. Snapshot and recovery remove expired diagnostics on access. There is no background janitor. Retention never preserves credentials, the Home or running work.

## Register an independent group

1. Use the existing Core IDs. For each new ID add `catalog/<id>/revisions.json` and four versioned files following [the Conversation example](catalog/conversation.feeling/revisions.json). Hash exact file bytes with SHA-256. Legacy pins in `catalog/manifest.json` still load first. A null `user_memory` means no seed. `conditional_replies` may be empty. Script schema 2 adds `provider_replies` for simple text fixtures. Keep complex branches in reviewed Python.
2. Add `cases_<group>.py` following [cases_conversation.py](cases_conversation.py). Declare `CASES` mapping each ID to supported revision numbers, `UNMEASURED` and optionally `INPUTS` with absolute paths to additional files under `tools/` to hash. Discovery imports local modules during validation. Keep imports free of dispatch and optional dependencies.
3. `execute(packet, daemon, record, trial)` collects allowlisted evidence through `record(channel, kind, **fields)` and updates `trial` counts, task state and stop details. Use channels `process`, `reply`, `effects` and `cleanup`. Include `verified` in each cleanup observation. `offline.session` provides isolated HTTP helpers and accepts a scripted `(request, kind)` callback returning a delta and finish reason. Additional capabilities need their own preflight and cleanup evidence. Record a safe reason and raise `runner.Unavailable` for missing prerequisites.
4. `checks(packet, trial, events)` replays saved observations only. Yield `runner.finding(rule, passed, events, observed, rationale)` with exact pinned rule text. Omitted hard checks remain unresolved. Add `test_<group>.py` and exercise the public CLI. Run `python3 -B -m unittest discover -s tools/product-eval`. The Conversation tests accept `METHEUS_EVAL_DAEMON` to select an existing build.
