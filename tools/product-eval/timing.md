# Offline task timing

Run a [Clarification or Progress case](multi_turn.md) with `case.py run`. Inspect `trials[0].timing` in the private `report.json`. `case.py report` checks the sample against the captured events and rebuilds `summary.timing`. These six synthetic cases use a controlled HTTP client and a scripted loopback Provider. No account, live model or desktop is required.

## Reading the evidence

One trial covers one task, including retries, reconnects and clarification turns. The clock starts at the first submission. `origin_ns` is its monotonic offset in `events.jsonl`. `elapsed_ns` gives durations in nanoseconds. `evidence` links milestones to event sequence numbers. `spans` retain individual start and end offsets relative to submission and their sequence numbers. An open span lacks an end.

| Metric | Observation |
| --- | --- |
| `dispatch` | The collector is about to send the HTTP request. |
| `provider_first_token` | The local Provider wrote the first nonempty main response delta, including tool arguments. This is a synthetic streaming boundary. Token generation inside a model is unobserved. |
| `daemon_status` | The observer received evidence of a nonempty Daemon Activity Status. In these cases the observation is on the SSE stream. The internal publication instant is unknown. |
| `first_feedback`, `feedback_*` | The controlled client consumed a nonempty status, provisional fragment, interim text, terminal text, question or card. A card can have empty message text. Clears, request receipts and server-only events supply no client evidence. |
| `interim_commit`, `terminal_commit` | First observed commit of each kind. A terminal question may still require another turn. |
| `useful_content` | First received commit with a case-specific result marker in the text or static card. A provisional fragment can disappear. The marker cannot establish perceived usefulness. |
| `completion` | Time through independent verification of settled work, ordered commits and Timeline messages, with no pending question. The rubric judges correctness separately. An explicit `quiet_settled` observation also measures completion. Silence alone establishes nothing. |
| `background_drain` | Additional time from verification through a bounded check of scripted Provider requests already in flight. The limit is one second. Later requests, unobserved Daemon workers and fixture teardown are outside this measure. |
| `human_wait`, `simulator_wait`, `non_wait_wall` | Union of recorded waits by kind and completion minus the union of waits. The simulator waits from the pending answer branch to matching submission. Without observed waits the adjustment stays unknown. |
| `work`, `parallel_work` | Time covered by at least one or at least two observed work spans, including overlap with waits and drain. The loopback cases observe Provider work. Adding these spans would double count time. |

Client observations measure receipt at the collector. They cannot establish application of the update by a UI, display, reading or perceived latency. A reconnect may delay receipt. A Daemon and a client may observe the same status at different times. Never subtract across observers.

## Reuse

Use `timing.measure(events, observer="collector")` on an isolated task in capture order. The existing `evidence.capture` monotonic offsets default to this observer. For a separate controlled observer, supply its own `observer`, `seq` and `offset_ns` on every record including `submit` or `trigger_accepted`. On a Trigger, `intended_ns` on that clock enables signed `schedule_lateness`. Missing origins yield no durations. The three [Ongoing cases](scheduled.md) also exercise Trigger and quiet settlement replay. Human wait has synthetic coverage only.

For Ongoing, `trials[0].timing.runs` contains a sample per observed HTTP 202 response, keyed by task and tick. Each interval runs from the collector's observation of acceptance to its matching idle settlement, including recovery time. The report aggregates planned Triggers and keeps judgments at trial level. Each Run includes feedback received on that Bot’s stream between acceptance and settlement or the next Trigger. Only background commits count. A committed scripted finding or failure report marks useful content. A restart keeps the same interval. An interruption retains earlier observations.

New manifests pin `scheduled_timing_version` to 2. For earlier recordings, replay verifies the saved acceptance and settlement timing first, then derives additional milestones from the captured stream for the summary. Original trial and assessment digests remain unchanged. A missing useful-content observation stays unknown. Quiet completion requires observed settlement without commits, notification events, errors or failures. Its client feedback metrics are inapplicable. An expired stream read, recovery handshake, reconnect or settlement readback records `wait_timeout` for that Bot, task and tick. Only a Run with observed acceptance contributes timing. A disconnected stream alone does not establish a timeout. A Run without settlement or a scoped timeout is censored. A malformed commit ends partial replay before that event, preserving earlier settlements. These intervals include collection and transport delays. No intended clock deadline, native client display, OS notification delivery or internal dispatch latency is measured.

[Conversation](multi_turn.md) adds `client_feedback` only at receipt. Pass `useful(message)` over projected message facts to identify useful commits. Record `outcome_verified` only after the case verifies its goal state. Use `span_start` with `role` (`human`, `simulator` or a work role) and `span_end` with `start` pointing to its sequence number. Preserve `wait_timeout` and `wait_interrupted` when a channel ends early. A bounded `drain_finished` includes `limit_ns`.

For a reconciled arm or slice call `timing.summarize(trials, assessments, planned=planned_count)`. Each trial carries its `timing` sample. A legacy `latency_ms` alone supplies no evidence for any milestone. Read `metrics.first_feedback` and `metrics.completion` independently. Each metric reports `count`, `missing`, `inapplicable` and nearest-rank `p50_ms` and `p95_ms` over observed values only. Empty percentiles are null. Quiet settlements without client feedback are inapplicable for those metrics. Unexpected feedback stays visible. `observed` counts captured origins. `failures` counts failed or violating assessments. `timeouts` and `censored` count affected trials separately, with timeout taking precedence. An observed endpoint survives a later interruption.

For an unfinalized trial, `case.py report` and private study review replay milestones from the validated event prefix. An observed origin with no same-clock completion counts as censored unless a timeout was recorded. A verified completion before the interruption contributes its duration. Neither case creates a finished trial or a judgment. Finalized samples still have to match the saved events.
