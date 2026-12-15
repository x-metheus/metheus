# Optional Inspect AI diagnostic

Run from the repository root on Linux. This exercise uses the real local Agent Daemon, a fresh Daemon Home per trial and the `small-text` workload with its scripted loopback Responses peer. Inspect AI 0.3.297 uses `mockllm/model` for orchestration. The Solver never calls `generate`. No credentials, external accounts, live inference or Holdout inputs are needed.

## Routine checks

```sh
python3 -BS -m unittest discover -s tools/product-eval -p test_inspect_adapter.py
```

This runs the plan, reconciliation and saved-evidence checks with site packages disabled. The native test is opt-in. Keep Inspect out of routine CI.

## Reproduce the two samples

Use an existing trusted `target/debug/metheus-agent-daemon` built from the pinned product source, or set `daemon` to that executable's absolute path. Use a fresh private directory outside the checkout. The example uses the local uv cache and CPython 3.13. On a machine with no cache, provision the pinned dependencies separately before working offline.

```sh
tools="$PWD/tools/product-eval"
daemon="$PWD/target/debug/metheus-agent-daemon"
work=$(mktemp -d)
uv venv --offline --python 3.13 "$work/venv"
py="$work/venv/bin/python"
uv pip sync --offline --python "$py" "$tools/inspect-requirements.txt"
uv pip check --python "$py"
INSPECT_TEST_DAEMON="$daemon" "$py" -B -m unittest discover -s "$tools" -p test_inspect_adapter.py
```

The opt-in test removes its temporary evidence. To keep a private run for inspection, freeze the two-row diagnostic and pass its printed digest back to the runner. Only the checked-in synthetic profile is accepted. Its fixed IDs identify rows within this fixture. Keep independent runs in separate directories.

```sh
pin=$(python3 -BS "$tools/plan.py" --profile "$tools/fixtures/inspect.json" --out "$work/plan.json")
result=0
"$py" -B "$tools/inspect_adapter.py" run --plan "$work/plan.json" --sha256 "$pin" \
    --daemon "$daemon" --out "$work/run" || result=$?
test "$result" = 1
```

Expect `framework` to be `success`, `complete` and `failed` both true, and `failed_checks` equal to 20. The first sample passes the 65,536-token wire check. The second fails all 20 one-token checks. Only the assertion changes. The advertised model limits stay fixed. One attempt per check provides insufficient evidence of stability. This exercise measures mechanical behavior only.

Exit code 0 means complete with no failures, 1 means complete with a failure, and 2 means incomplete or invalid. Inspect the summary even if the framework succeeds. A partial run can still contain decisive failures.

## Read and replay

`run/summary.json` records the initial reconciliation. `run/logs/` contains the native Inspect JSON. Each `run/mock-small-text-N/` contains the pinned manifest, sanitized events and versioned assessment. Keep all of these private. Use the native Viewer on loopback or create a local bundle without starting a server.

```sh
(cd "$work" && env -i HOME="$work" PATH=/usr/bin "$work/venv/bin/inspect" view bundle \
    --log-dir "$work/run/logs" --output-dir "$work/viewer")
# Interactive alternative
(cd "$work" && env -i HOME="$work" PATH=/usr/bin "$work/venv/bin/inspect" view \
    --host 127.0.0.1 --log-dir "$work/run/logs")
```

For a [private HTML and JSON review](study_report.md), use `mise run eval-report -- --run "$work/run"` with matching study pins. Expect exit 1 for the complete diagnostic with a failing sample.

Replay recomputes the checks from the saved observations and compares the native sample IDs, outcomes and assessment digests. It leaves the originals unchanged. Neither command needs Inspect or a running Daemon. Each deliberately returns 1 for the intact failing example.

```sh
python3 -BS "$tools/inspect_adapter.py" replay "$work/run"
python3 -BS "$tools/workload.py" replay "$work/run/mock-small-text-2"
```

Stop the Viewer before removing the private working directory when finished. Do not publish logs or the Viewer bundle.

## Integration

`inspect_adapter.evaluate(study, logs, dispatch, assess)` takes a validated frozen plan and synchronous callbacks. The Solver calls `dispatch(row)` once per sample. The Scorer calls `assess(row)` to read a saved Metheus assessment. Only the sample ID, generic input, verdict, score and integrity digests are needed by Inspect. `reconcile_log` accepts decoded native JSON, trials and assessments. Any additional caller owns admission, limits, isolation and cleanup before and during dispatch. A frozen plan alone grants no authority to run a model.
