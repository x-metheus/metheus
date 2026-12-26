# Private study review

[Issue #521](https://github.com/x-metheus/metheus/issues/521) implements the [local study report](../../docs/specs/product-behavior-evaluations.md#study-report-and-model-profiles). Use Python 3.11+ and saved evidence only. No server, Inspect installation, Daemon, model or grader service is required.

```sh
mise run eval-report -- --run "${PRIVATE_RUN:?}"
```

Open `review/index.html` locally. The command prints the path to `review/report.json`. Both files include **private evidence** and must remain under the owner's control. The default command creates no aggregate. Output is create-once outside the repository. To repeat a review, pass `--out` with a fresh directory name under a private parent. Use restrictive filesystem permissions on platforms without POSIX modes.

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
- Add `observed['B'] = {'main': {'snapshot': 'b17'}}` before saving and pass `current={'B': {'main': 'b18'}}` to `save_inputs`. The observation stays historical and b18 is unmeasured. The CLI rejects `--export-raw`. This illustration performs no alias lookup or freshness evaluation.

## Review and save a local aggregate

[Issue #523](https://github.com/x-metheus/metheus/issues/523) covers [aggregate disclosure](../../docs/specs/product-behavior-evaluations.md#study-report-and-model-profiles). Run the following after the prototype above. The date is an example. Supply the actual measurement date from the study record in `YYYY-MM-DD` form. The tool checks the calendar format but cannot verify the date against the trials.

```sh
mise run eval-report -- --run "$run" --preview-export --measured-on 2026-01-17
out=$(mktemp -d)
mise run eval-report -- --run "$run" --export --measured-on 2026-01-17 --out "$out/aggregate.json"
```

`--preview-export` writes only the proposed JSON to standard output. `--export` shows those bytes again and prompts on standard error. Inspect the full preview, including whether the remaining counts or date could identify anyone. To authorize just this local file, enter the displayed `approve …` phrase. Its code comes from the proposed JSON alone. Any other answer or end of input cancels. A changed preview requires fresh review. Use a new file outside the evidence directory and repository under a private local parent. Remove the example directories when finished. No command uploads, serves or publishes the file. Sharing requires separate permission.

Both aggregate modes exit 0 on successful preview or save, even for a partial study. Exit 2 covers cancellation, no eligible arms, changed payload, invalid input or failed output. The ordinary private report keeps its own status codes.

- Eligible sources are current plan-backed public Core studies and the exact synthetic prototype manifest. Unclassified replays and mixed private sources are ineligible. Keep the input pins trusted and mark simulations with `synthetic=True`. In the aggregate, `synthetic: null` means unknown provenance.
- The local disclosure rule requires decisive judgments for at least three distinct cases per arm. Languages and repeats cannot independently qualify a case. Only full-arm planned, decisive, pass and distinct decided-case counts appear. Labels are assigned in eligible arm order. The gap prototype shows 9 passes from 12 decisive trials for Arm 1 and 9 from 11 for Arm 2, with 12 planned per arm. One case with 18 trials produces no preview.
- All examples, case and arm names, breakdowns, matched subsets, costs, private notes and evidence links stay private. The fixed method and limitations describe pooled trial counts. The threshold cannot guarantee anonymity across multiple exports.

For the [scripted study](study.md) walkthrough, an English-only Core matrix currently supports just two distinct cases. Expect an empty preview even when all of those trials finish. A frozen study covering both `en` and `zh` can reach three distinct supported cases per arm. Missing decisions may still prevent disclosure. Never combine separate runs to bypass suppression.

For offline integration, use `study_report.preview_export(run, measured_on="2026-01-17")` on the saved run directory `Path`. It returns immutable JSON bytes or `None`. `study_report.export(run, out, measured_on=..., review=review)` passes the exact proposed bytes to the owner's review callback. Display them unmodified and return `True` only for a new explicit approval. The tool recomputes the preview before writing and rejects a mismatch. It returns the new file `Path` on success or `None` for cancellation or no eligible arms. Neither API accepts a caller-supplied payload or authorizes external sharing.

## Integration

`study_report.build(manifest, trials, assessments, receipts=(), **options)` returns a private v1 JSON-compatible report. `study_report.save_inputs(run, ...)` takes the same arguments after an existing directory `Path` and creates one digest-pinned `study.json`. Persist only sanitized, authorized records. `study_report.read(run)` builds the report from saved inputs. `study_report.write(report, out)` creates the local review. A digest detects changed inputs when the pin is trusted. It does not authenticate the writer.

- Pass the frozen `plan.prepare` manifest with runner source pins, a standalone capture or a synthetic population, plus the original trial and assessment lists. Each trial pins `manifest_sha256`. For separate child bundles, pass `trial_manifests={trial_id: child_manifest}`. Each child pins `study_sha256`, run ID and its one planned row. Use `events={trial_id: [event, ...]}` with the trial's `events_sha256`. Missing linked events prevent a pass. A flushed stream without a final trial stays unjudged. Use `summary=` for native status, `interrupted=True` for a partial study and `synthetic=True` for simulated observations. An adjacent `summary.json` or `interrupted.json` is also checked.
- Use [accounting](accounting.md) options including `ledger`, `allocations`, `currency`, `links`, `k` and `seed`. Keep an inventory entry for each missing receipt. `links=[]` retains standalone arms only. Never sum views. Shared calls may appear in several slices. Role summaries describe request cost and cache evidence, not causal attribution of task quality. `full[arm]` and `comparisons[i].matched[arm]` contain [timing](timing.md), cache, costs and language slices. Only captured client observations establish client milestones.
- Look up `counterexample`, `pairs[].trial_ids` or `omitted[].trial_ids` in `samples`. Each entry retains the planned row, trial, assessment and events when supplied. Follow `assessment.checks[].events` to event sequence numbers and `tasks[id].request_ids` to `requests`. A synthetic verdict with no checks has no rule-level evidence. The report highlights a candidate violation first, then a paired loss or other candidate failure, breaking equal priorities in recorded order. It always abstains from broad superiority. Intervals describe variation across tested cases only.
- For downstream profiles keep `full` independent of comparison links. `manifest.profile` records planned settings. `observations[arm][role]` holds supplied observation metadata, separate from optional `current[arm][role]` snapshot labels. Do not infer actual identity from a planned alias. Save the report before changing pinned inputs. Rebuilding a plan-backed study requires current matching pins. [Private model history](model_profiles.md) and approved aggregate disclosure are separate steps. Treat the entire JSON and HTML as private.

Pairing requires matching nonempty scorer and rubric versions. A structured rubric pin must have a positive integer revision and a SHA-256 digest of 64 lowercase hexadecimal characters. If either side lacks a valid version, `omitted` records why. Standalone observations remain available. With no usable pairs, the report withholds the paired estimate.

`--run` also accepts one `case.py` or `workload.py` bundle. Review each case directory separately. The reader replays the mechanical checks against the retained inputs. A mismatch or unavailable scorer makes the report incomplete and prevents pass credit. Inspect `evidence_gaps` for `assessment_mismatch` or `assessment_unverified`, and `samples[id].saved_assessment` for the original judgment. A confirmed failure survives an interruption. The [Inspect diagnostic](inspect.md) directory also supports offline mechanical replay and native log reconciliation.
