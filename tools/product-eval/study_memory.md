# Comparing memory policies on a synthetic notebook

[Issue #518](https://github.com/x-metheus/metheus/issues/518) exercises the [context and memory experiments](../../docs/specs/product-behavior-evaluations.md#context-and-memory-experiments) with a real Linux Agent Daemon and a loopback scripted Responses peer. Production settings and the Core inventory are unchanged. Both profiles are opt-in. The ordinary Conversation example and comprehensive support matrix retain their existing behavior.

## Preview and run

From the checkout root, choose `example_profile()` for the paired batch comparison or `matrix_profile()` for one diagnostic with the additional controls. The example below creates only a preview. Use a new directory each time.

```sh
work=$(mktemp -d)
PYTHONPATH=tools/product-eval python3 -B - "$work" <<'PY'
from pathlib import Path
import sys
import evidence, plan, study_memory
profile = study_memory.example_profile()
manifest = plan.prepare(profile)
evidence.save(Path(sys.argv[1], 'profile.json'), profile)
evidence.save(Path(sys.argv[1], 'plan.json'), manifest)
print(evidence.digest(manifest))
PY
```

Use the separate approval, binary pin, expiry and activation steps in [Controlled product studies](study.md#preview-and-activate). For #526, pass the frozen `manifest` to `study.run(manifest, approved=approved_profile, request_sha256=request_digest, daemon=daemon, daemon_sha256=approved_binary_digest, expires_at=expiry, out=private_run)` with the independently supplied activation values. Each new run needs a fresh ID. No live model, user simulator, grader, tool action, real account or other treatment is enabled. The only destinations are three explicitly authorized logical recipients on the same synthetic peer. Main can receive synthetic messages and memory and write to the disposable Home. Observation can receive synthetic messages and memory. Reflection can receive synthetic memory. Both workers have empty effect lists. Each actual HTTP request needs its own reservation, including identical requests in fresh histories, which conservatively count against the retry limit. A restart stays inside a single active Home lease. Crash recovery never resumes a trial.

## What runs

- **Paired comparison** uses `compression.smaller-context`, English, three repeats and two arms. The 50 commits per row include a separate private Bot in each of five fresh histories. The sole declared difference is `memory_policy.batch_tokens` at 500 versus 600. Raw, retained tail and Reflection are pinned at 1,450, 400 and 12,000. The [existing five probes and rubric](compression.md) check forced Reflection, actual injection, corrected and obsolete values, cross-Bot leakage and source coverage. Switching scripted metadata on turn 9 changes derived capacity from 149,999 to 4,725, output reserve from 4,096 to 2,500 and effective Reflection from 12,000 to 2,362 in **both** arms. This original pressure fixture cannot isolate context size. The chosen batch difference need not change which source fits.
- **Diagnostic matrix** runs the same five probes at batch 500, then adds 19 independent histories for 155 total commits. Seven [boundary controls](activation.md#policy-boundary) exercise defaults and fixed settings at derived inputs 149,999, 150,000 and 150,001 plus the raw-only interaction at 150,000. The remaining controls use the same nine-turn notebook or a truncated prefix with one terminal question. `large`, `small`, `down` and `up` hold raw, batch, tail and Reflection at 1,450 / 500 / 400 / 1,400. All restart after turn 4 and use turn 9 as the comparison checkpoint. `raw`, `batch`, `tail` and `reflection` each change one value against `large` to 1,500, 600, 450 and 12,000 respectively. The smaller metadata fixture also changes the output reserve. These are scripted metadata changes only.
- **Probe timing** uses four more independent prefixes within those 19 controls. Raw is 1,800, batch 500, tail 400 and Reflection 12,000. The questions on turns 2, 3, 4 and 5 check the request before preparation, after staging but before inclusion, at first actual inclusion and after restart. The comparison joins staged text digests and source ranges to the actual system sections. The older station should remain available before replacement. The scripted Reflector drops it once the correction is available. The script checks that a never-stated driver and a private marker remain absent. Relevance, interpretation and abstention by a live model are unmeasured.

Unreviewed languages, cases and threshold combinations in a switch profile remain unavailable with reasons. Malformed pins, unapproved recipients and mixed treatments fail admission. The matrix is a fixed diagnostic, separate from paired results. It does not create additional Core cases or grade the supplemental controls as extra model wins.

## Evidence and limits

Read `summary.json` under `rows[].memory` or `study_report.read(private_run)["source_summary"]`. `scenarios` identifies measured policies, capacities, waits, lost and duplicate source markers, unexpected drift, fact counts and links to sequence numbers in each trial’s `events.jsonl`. Missing scenarios or incomplete simulated billing leave the run incomplete. A failed diagnostic check fails the study independently of the pinned Core verdict. `study.json` retains the original judgments. For each `memory_request`, join `attempt_id` to `attempt` for simulated reported usage and billing. Wire and log estimates have separate labels. The metered model identity is `synthetic` and the wire aliases `scripted-model` and `scripted-small` select only fixture limits. `provider_finish` measures the peer, while internal worker times, exact wait duration, activation trigger and direct policy input remain unknown. Derived input differs from the logged remaining history budget.

These measurements support no causal or deployment recommendation. A default change requires repeated comparable live evidence, agreed quality and latency limits, meaningful benefit on the target objective, all-role costs, independent validation and explicit owner approval. No such work is authorized here.

```sh
# Set METHEUS_EVAL_DAEMON to the trusted local fixture executable to include the product trials.
python3 -BS -m unittest discover -s tools/product-eval -p test_study_memory.py
```
