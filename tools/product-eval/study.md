# Controlled product studies

[Issue #515](https://github.com/x-metheus/metheus/issues/515) implements [study activation and cleanup](../../docs/specs/product-behavior-evaluations.md#authorization-and-cleanup) for the synthetic loopback peer on Linux. All bills are simulated. The real Agent Daemon runs in a fresh private Home for each attempted row. The results measure scripted product behavior only. Live quality, actual prices, model sampling effects and real external services remain unmeasured.

## Preview and activate

Use a trusted local Daemon built from the current checkout. `METHEUS_EVAL_DAEMON` overrides the default `target/debug/metheus-agent-daemon`. Run from the repository root. The example creates a profile for `conversation.casual-chat` at the current Git revision and gives it a fresh run ID. Neither command below invokes a model.

```sh
work=$(mktemp -d)
export METHEUS_EVAL_DAEMON="${METHEUS_EVAL_DAEMON:-$PWD/target/debug/metheus-agent-daemon}"
mise run eval-study -- --example-profile "$work/profile.json"
mise run eval-plan -- --profile "$work/profile.json" --out "$work/plan.json"
sha256sum "$METHEUS_EVAL_DAEMON"
```

Review the plan, effective profile and executable separately. The plan digest covers `runner_inputs`, including the local executors, shared memory fixture, optional Inspect adapter, grading path and synthetic fixtures. A source change requires a fresh preview and request. Offline reports verify frozen inputs and identify historical runner or catalog differences. Recovery closes the recorded ledger without admitting work, including for older plans without source pins. Only proceed with a current explicit request for that exact plan digest, the approved effective profile, the trusted binary digest and a Unix expiry that covers the entire `limits.seconds` window. The operator vouches for the local build and supplies these values. A digest binds bytes and cannot authenticate the operator or attest to build provenance. Keep the checkout and executable unchanged during the run. For another execution, obtain a fresh request and use a new run ID and output directory. No automatic activation or resume is supported.

```sh
mise run eval-study -- --plan "$work/plan.json" --profile "$work/profile.json" \
    --request-sha256 "${REQUEST_SHA256:?}" --daemon-sha256 "${DAEMON_SHA256:?}" \
    --expires-at "${EXPIRES_AT:?}" --out "$work/run"
mise run eval-report -- --run "$work/run"
```

`eval-study` returns 0 for complete success, 1 for complete runs with a decisive failure, and 2 for refusal or incompleteness. Read both `failed` and `complete`. Keep `plan.json`, `activation.json`, `study.db`, each trial bundle, `summary.json`, the [private report inputs](study_report.md) in `study.json` and any framework logs private. Only sanitized observations and content hashes enter the trial bundle. Never publish this directory. Remove it after review and verified cleanup.

To use Inspect, run `tools/product-eval/study.py` with the [pinned optional interpreter](inspect.md) and the same activation arguments plus `--inspect`. Run that command in its own process. Inspect imports in a disposable working directory with a cleared environment. It uses `mockllm/model`, one sample at a time, without generation or framework retries. The scorer reads the original assessment and skips rows without a verdict. Native success cannot replace evidence reconciliation.

## Scope and omissions

The [opt-in request contrasts](contrasts.md) add language and user instruction placement studies for `language.switch`, plus a capability preview for `tools.discover`. The Conversation and L3 defaults below are unchanged.

- The effective profile must match the separately supplied approval exactly, including any selection overrides. For L3 use `level=L3`, the full Core case list from `plan.prepare(profile)["profile"]`, and a comparison with at least two arms and three repeats. A reproducible controlled contrast copies arm A to B, changes B's `main.output_tokens` to 512, declares `differences=["roles.main.output_tokens"]`, and specifies a counterexample. The same dispatcher handles L2 and L3. It preserves frozen order, unavailable reasons, unstarted rows, failures and pending charges. The support matrix currently covers English `conversation.casual-chat` and `conversation.expert-advice` and Chinese `conversation.feeling` with `chat`. Other combinations remain unavailable.
- The sole upstream is the [controlled Responses peer](cases.md#controlled-metering-tests). The `.invalid` URL labels a freshly started loopback service. Only the default synthetic sampling setting is supported. The seed labels the fixture, and the Daemon uses its system clock. The configurable output ceiling is enforced per request. The preview's role examples are estimates. The ledger reserves the exact synthetic input cost and maximum output cost before each send. A request exposing function definitions consumes a conservative tool allowance. The Conversation script only returns text. Host tools, arbitrary network destinations, paid tools, graders, memory workers, delegation and other unbounded paths are refused. The existing memory preview and standalone Inspect component demo do not confer dispatch authority. A component or bare-model plan retains its narrower `scope` and cannot run as product evidence here.
- `controls.user=scripted` is the default. For a synthetic model user, explicitly set `controls.user=model`, copy each arm's main role into `roles.user` with a distinct recipient such as `actor`, and give that recipient the synthetic endpoint and account, `data=["synthetic-intent"]`, `effects=[]`. Only the actor receives private intent. Its metered text must match the reviewed visible branch exactly before submission. The main recipient receives `synthetic-messages` and permits only `test-home-writes`. The report counts the actor as overhead. The mock exercises recipient separation and charging, with no claim about real user simulation quality.

The [opt-in memory studies](study_memory.md) have a separate recipient policy and support matrix. They admit scripted Observation and Reflection only for the reviewed notebook controls.

## Timing the controlled trials

Each measured trial uses the collector's monotonic clock from the first product submission through the observed outcome. The optional simulated user runs before that interval. Conversation ends at durable history readback. A language or placement contrast includes all its turns through the final memory snapshot. A notebook sample spans the first setup message, every history, restart and probe, through final reconciliation and cleanup. Compare these different workloads separately. Dispatch marks the first main request to the controlled peer. The first text delta marks Provider output. Neither establishes client display. Inspect counts and missing milestones alongside full-arm and paired p50 and p95 values.

## Interruption and recovery

Use Ctrl-C or [cancel through the shared ledger](cases.md#stop-and-inspect-a-controlled-study). Missing usage retains the reservation and stops subsequent work even when the committed product result passes. After a crash, use the original checkout and private run directory. Recovery closes dispatch, reconciles the ledger and reads flushed evidence without invoking the Daemon. Busy or uncertain resources need separate investigation. The first saved report remains immutable. Repeat recovery to check outstanding ownership or liabilities.

Each private ledger session identifies its Home by name relative to the ledger, device and inode. Ordinary shutdown and recovery both record the verified Home effect. For a retained Home inspect `cleanup`, `reason` and `next_action` before any manual action. Removing a Home leaves possible charges and other unresolved effects in place.

JSON snapshots are published only after a complete write and never replace prior evidence. Recovery preserves torn files. A missing or torn trial report permits replay of contiguous, newline-terminated events up to the first invalid record. The trial manifest must still match the frozen plan, run, executor and Daemon. A damaged or mismatched manifest leaves an explicit row gap. Receipts must agree with the ledger. Each controlled memory request must identify an attempt the ledger records as received for that trial. A missing or unrelated ID ends the usable stream before that request. Other trials and the ledger’s charges remain available. An unreadable `study.json` leaves a separate digest-pinned `recovered-study.json` for offline review. Check `snapshot_gaps` for damaged or conflicting study and summary files. Recovery remains incomplete in these cases.

A recorded session, attempt or flushed event confirms that a trial started even when its final report is missing. Such trials remain unfinalized and unjudged. The report keeps their known charges. `reconciliation.progress` distinguishes these from undispatched rows and gives the stop reason when available. `missing` and `missing_assessments` still list absent artifacts. A missing report alone proves neither execution nor cancellation.

```sh
mise run eval-study -- --recover "$work/run"
```

## Integration and tests

`study.run` owns the explicit activation and one ledger. `authorize` checks each recipient and arm before creating it. `plan.prepare` freezes capability, executor and language exclusions for the controlled route. Admission and comparison use the same per-trial reasons. Reports for older plans recover executor and language exclusions from their saved activation summaries. Extend `StudyRow.execute` with controlled executors for additional language, tool or memory cases. Every auxiliary model needs its own approved role and recipient. `metering.simulated_text` supports a text-only user or grader on an already admitted meter. For [separately activated grading](grader.md), `study.grader_profile` pins saved synthetic reviews. `study.run` verifies the approved inputs and meters every presentation under one grader study budget. `study_report.save_inputs` receives the frozen plan, single-trial manifests, original assessments, events, settled receipts and ledger snapshot.

```sh
python3 -BS -m unittest discover -s tools/product-eval -p test_study.py
```

Set `METHEUS_EVAL_DAEMON` to exercise real loopback trials. In the optional Inspect environment set `INSPECT_TEST_DAEMON` too and omit `-S`. The comprehensive test reconciles all 216 planned IDs across two arms, one language and three repeats. Only 12 trials have reviewed English Conversation support. No supported script, rubric or Core pin changes in this implementation.
