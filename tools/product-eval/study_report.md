# Private study review

[Issue #521](https://github.com/x-metheus/metheus/issues/521) implements the [local study report](../../docs/specs/product-behavior-evaluations.md#study-report-and-model-profiles). Use Python 3.11+ and saved evidence only. No server, Inspect installation, Daemon, model or grader service is required.

```sh
mise run eval-report -- --run "${PRIVATE_RUN:?}"
```

Open `review/index.html` locally. The command prints the path to `review/report.json`. Both files include **private evidence** and must remain under the owner's control. No public view, export or upload is provided. Output is create-once outside the repository. To repeat a review, pass `--out` with a fresh directory name under a private parent. Use restrictive filesystem permissions on platforms without POSIX modes.

Exit 0 means complete with no decisive failure, 1 means complete with a failure and 2 means incomplete or invalid. A nonzero exit can still yield a useful report. Check both `complete` and `failed`. These concern trial and assessment reconciliation plus saved run status. Independently inspect `study.total_nanos`, `cost.missing_trials`, cache coverage and timing counts. A missing bill or unobserved milestone does not erase a quality judgment.

## Reproduce the prototype

Run from the repository root. This creates a private directory for local review. Remove it when finished. The default example has an unresolved outcome and returns 2.

```sh
run=$(mktemp -d)
python3 -BS - "$run" <<'PY'
from pathlib import Path
import sys
sys.path.insert(0, 'tools/product-eval')
import report_fixtures, study_report, usage_fixtures

calls = usage_fixtures.report_a() + usage_fixtures.report_b()
observed = {"A": {"main": {"provider": "openai", "snapshot": "a17", "deployment": "local"}}}
study_report.save_inputs(Path(sys.argv[1]), *report_fixtures.population(gap=True), calls, observations=observed)
PY
mise run eval-report -- --run "$run"
```

- A has 9/12 passes at $0.318. The matched subset has 8/11 at $0.290. There are three gains, two losses and six ties. Use `gap=False` in a new run to restore the missing outcome. A's standalone results stay fixed.
- Set `calls[25].update(usage=None, bill=None)` before saving to lose the second B receipt. Inspect `B-0-0` for the surviving request. B has 19/23 hits, 23/24 coverage, $0.265 known and unknown complete cost. These examples omit setup and grading. To include the prototype overhead add two fixed bills as in `test_study_report.py`.
- Add `observed['B'] = {'main': {'snapshot': 'b17'}}` before saving and pass `current={'B': {'main': 'b18'}}` to `save_inputs`. The observation stays historical and b18 is unmeasured. The CLI rejects `--export-raw`. This illustration performs no alias lookup, freshness evaluation or disclosure review.

## Integration

`study_report.build(manifest, trials, assessments, receipts=(), **options)` returns a private v1 JSON-compatible report. `study_report.save_inputs(run, ...)` takes the same arguments after an existing directory `Path` and creates one digest-pinned `study.json`. Persist only sanitized, authorized records. `study_report.read(run)` builds the report from saved inputs. `study_report.write(report, out)` creates the local review. A digest detects changed inputs when the pin is trusted. It does not authenticate the writer.

- Pass the frozen `plan.prepare` manifest or v1 replay manifest, plus the original trial and assessment lists. Each trial pins `manifest_sha256`. For separate child bundles, pass `trial_manifests={trial_id: child_manifest}`. Each child pins `study_sha256`, run ID and its one planned row. Use `events={trial_id: [event, ...]}` with the trial's `events_sha256`. Missing linked events prevent a pass. A flushed stream without a final trial stays unjudged. Use `summary=` for native status, `interrupted=True` for a partial study and `synthetic=True` for simulated observations. An adjacent `summary.json` or `interrupted.json` is also checked.
- Use [accounting](accounting.md) options including `ledger`, `allocations`, `currency`, `links`, `k` and `seed`. Keep an inventory entry for each missing receipt. `links=[]` retains standalone arms only. Never sum views. Shared calls may appear in several slices. Role summaries describe request cost and cache evidence, not causal attribution of task quality. `full[arm]` and `comparisons[i].matched[arm]` contain [timing](timing.md), cache, costs and language slices. Legacy latency alone establishes no client milestone.
- Look up `counterexample`, `pairs[].trial_ids` or `omitted[].trial_ids` in `samples`. Each entry retains the planned row, trial, assessment and events when supplied. Follow `assessment.checks[].events` to event sequence numbers and `tasks[id].request_ids` to `requests`. A synthetic verdict with no checks has no rule-level evidence. The report highlights a candidate violation first, then a paired loss or other candidate failure, breaking equal priorities in recorded order. It always abstains from broad superiority. Intervals describe variation across tested cases only.
- For downstream profiles keep `full` independent of comparison links. `manifest.profile` records planned settings. `observations[arm][role]` holds supplied observation metadata, separate from optional `current[arm][role]` snapshot labels. Do not infer actual identity from a planned alias. Save the report before changing pinned inputs. Rebuilding a plan-backed study requires current matching pins. [Private model history](model_profiles.md) and approved aggregate disclosure are separate steps. Treat the entire JSON and HTML as private.

`--run` also accepts one `case.py` or `workload.py` bundle and the [Inspect diagnostic](inspect.md) directory. The latter replays its offline mechanical integrity checks and keeps the original judgments alongside the native log reconciliation. A suite directory containing independent single-case runs is not a paired study. Review each case directory separately.
