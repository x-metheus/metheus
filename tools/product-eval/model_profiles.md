# Private model history

[Issue #522](https://github.com/x-metheus/metheus/issues/522) implements the [profile and coverage rules](../../docs/specs/product-behavior-evaluations.md#study-report-and-model-profiles). Read saved [study reports](study_report.md) offline with Python 3.11+. The tool never resolves aliases, runs studies or shares results. An observation describes a full arm under the recorded conditions. A role lookup does not attribute all task outcomes to that role.

## Record and look up the synthetic prototype

Continue in the shell used for [the synthetic report](study_report.md#reproduce-the-prototype). Use its private `$run` directory, including `review/report.json`. Record only owner-authorized, sanitized evidence. Everything below stays private, including Holdout IDs, input digests, paths and trend files. Use owner-only permissions and remove history, source reports and derived files when retention ends.

```sh
python3 -BS - "$run" <<'PY'
from pathlib import Path
import sys
sys.path.insert(0, 'tools/product-eval')
import evidence, report_fixtures

run = Path(sys.argv[1])
identity = dict(provider='openai', snapshot='a17', deployment='local', role='main')
cells = [dict(case_id=case, language=lang, suite='Core', group='memory',
              case_version='v1', fixture='s1') for case, lang, *_ in report_fixtures.CASES]
metadata = dict(version=1, measured_on='2026-01-01', role='main', baseline='prototype-v1',
                protocol='scripted-v1', confidence='synthetic-small-sample', product_revision='ff67f057',
                settings='default-v1', budgets={'output_tokens': 256}, capabilities=['memory'], cells=cells)
evidence.save(run / 'metadata.json', metadata)
evidence.save(run / 'identity.json', identity)
PY
profile=tools/product-eval/model_profiles.py
first=$(python3 -BS "$profile" record --history "$run/history" --report "$run/review/report.json" \
  --arm A --metadata "$run/metadata.json")
python3 -BS "$profile" lookup --history "$run/history" --identity "$run/identity.json" --out "$run/lookup.json"
```

The lookup returns every exact match in measurement order. A has 9/12 passes and `318000000` USD nanos. Its matched subset and B's missing judgment have no effect. Each entry separates `observation` from `source`, which gives the canonical report digest and zero-based comparison indices. Follow the run, arm and cell trial IDs into the retained report. Keep both files. The filename digest detects changes when the name is trusted and does not authenticate a writer. Record creates a new file and refuses replacement. Query commands print only a new output path. Exit 2 means invalid input or output.

## Supply the metadata

- Record actual `provider`, `snapshot` and `deployment` under `observations[arm][role]` when building the report. Use a non-secret deployment label. For a composition use a single versioned role label with a resolved composition identity. Only supply a verified immutable snapshot. Omit unresolved observations or mark them `ambiguous: true`. A planned alias, an array of possibilities or an unresolved label cannot establish identity. Optional `current[arm][role]` records the snapshot resolved at report time. A mismatch marks that alias unmeasured without changing history.
- For saved reports lacking identity fields, such as the [controlled study writer](study.md), supplement the metadata with `actual=identity`, `arm='A'` and `report_sha256=evidence.digest(report)` in Python. Use the four-field `identity` shape above with independently verified actual values. For simulated results, identify the scripted peer and its version. A planned model name is insufficient. The digest binds the supplement to that exact saved report. The supplement must agree with the observed identity and the selected arm’s request receipts. A single-role observation must match the measured role. A versioned composition can describe several roles together.
- For a saved `plan.prepare` report, supply `version` 1, `role`, ISO `measured_on`, the frozen Core `baseline` label, `protocol` identifying sampling and evidence rules, and a `confidence` limitation label. Optional `valid_through` is an inclusive study-specific date. Saved pins, arm product revision, settings digest, controls, limits and capabilities come from that report. Supply effective `budgets` (nonnegative integers), `capabilities` or an additional versioned `settings` label if actual conditions differed. Never include credentials, endpoints, prompts or raw settings. The tool expects trusted saved reports. Its input checks cannot recognize every secret or verify a supplied snapshot.
- For v1 replay reports without a plan, supply the additional fields in the example. Pin every case and language, including expected missing cells. Use suite `Core`, `Extended` or `Holdout`. Each `case_version` must also pin the user and fault scripts. Each `fixture` must pin relevant state. For planned studies `cells` can add missing scope or set `weight` (positive integer, default 1) and `state` (`active`, `quarantined` or `retired`) by case and language. List omitted frozen cells explicitly if absent from both plans. A tool cannot infer that shared omission. Rubric and scorer versions come from the saved assessments. Missing or invalid versions prevent historical reuse for the affected cells. The history retains standalone results and excludes incomplete or mixed evidence from compatible deltas.

## Compare or check history

```sh
python3 -BS "$profile" compare --before "$first" --after "${second:?second observation path}" --out "$run/trend.json"
python3 -BS "$profile" check --entry "$first" --current "${current:?verified input signature JSON}" \
  --as-of 2026-02-01 --out "$run/status.json"
```

Read `core`, `intersection` and `full` separately. Core requires a common baseline and complete compatible frozen cells. The intersection recomputes rates on the shared versioned cells. Within each cell decisive repeats contribute equally. Each cell weight is divided by the number of retained languages for its case, then normalized across all retained cells. Both sides use those displayed weights. `delta_pp` is null when withheld. Review `excluded`, `changed`, `added`, `removed`, `regressions` and each dated suite's missing cells, quarantines and retirements. This descriptive overlap can be selective. It does not create pairs. In the synthetic drift test, adding 20/50 Extended to 30/36 Core changes the pooled rate from 83.3% to 58.1% through coverage. Core stays at 30/36 with one regression offset by one gain.

The `check` input is a verified current signature. Compare every field with independently confirmed conditions. Missing or changed inputs prevent reuse. A stale or incompatible result needs a separately requested fresh study for a current claim. Even `reused history` only supports a dated historical citation. No current availability or billing follows. The CLI reports eligibility inside the file, independently of command success.

## Python integration

`model_profiles.observe(report, arm, metadata)` returns one v1 entry. Use `store(history_path, entry)`, `read(entry_path)` and `lookup(history_path, **identity)` with `Path` objects. `compare(before, after)` accepts two entries. `signature(entry)` gives the required fields and scope digest without scores. `reuse(entry, current_signature, as_of='2026-02-01')` returns status and reasons. For the drift fixture change `snapshot` in the signature from `a17` to `a18` or `None`. Neither inherits a17's scores. Copying old inputs does not verify current conditions.

For complete pricing evidence, pass the saved report to [accounting.reprice](accounting.md), save the new report separately, and index it with the same measurement metadata. `source.repriced_from_sha256` identifies the original report. `observation.repricing` marks affected arms with tariff version, date, digest and estimated call count. A tariff estimate is separate from the original bill.

Run `python3 -BS -m unittest discover -s tools/product-eval -p test_model_profiles.py` for the deterministic examples. They measure no live model quality.
