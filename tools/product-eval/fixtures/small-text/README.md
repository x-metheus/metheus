# Offline small-text runner fixture

These synthetic snapshots exercise the single-commit memory workload outside Core. `pass` and `fail` came from real loopback Daemon runs with fixed fixture IDs substituted before hashing. `missing` retains a plan with no observed trial. No model inference or semantic grading took place.

Run from the repository root with Python 3.11 or later. Choose a fresh directory outside the checkout for each new run. The output directory is private and files are created once, owner-read-only on POSIX.

```sh
python3 -B tools/product-eval/workload.py replay tools/product-eval/fixtures/small-text/pass
cargo build --locked --offline -p metheus-agent-daemon
python3 -B tools/product-eval/workload.py run --daemon target/debug/metheus-agent-daemon --out "$HOME/small-text-run"
python3 -B tools/product-eval/workload.py replay "$HOME/small-text-run"
```

Use `--wire-limit 1` with a new output directory to reproduce `fail`. This checks the estimated JSON wire size of each measured request. The model limits stay fixed. Exit 0 means complete and passing, 1 means complete with a decisive failure and 2 means incomplete or invalid. Inspect `complete`, `failed`, `failed_checks` and `missing` independently.

| Directory | Trial ID | Expected outcome | Exit |
| --- | --- | --- | --- |
| `pass` | `small-text-pass-1` | Mechanical pass, empty semantic judgments | 0 |
| `fail` | `small-text-fail-1` | 20 failed wire checks | 1 |
| `missing` | `small-text-missing-1` | No trial or assessment | 2 |

`evidence.read_run(directory)` returns the manifest, trials, assessments and ordered events. Check `evidence.reconcile(manifest, trials, assessments)` even after successful process exit. `workload.assess(manifest, trial, events)` recomputes checks offline. The memory assertions are recorded as an issue count. Both completed fixtures were rescored with `offline-mechanical-v2` on their original observations. All checks and verdicts are unchanged. `workload.replay(directory)` requires an exact assessment digest match, including the scorer version.

`manifest.json` pins the planned row, settings, UTC origin and SHA-256 of each input file. `events.jsonl` orders observations by capture sequence with monotonic offsets in nanoseconds. Turn and history text are represented by digests. `report.json` links the trial to those two sources, effects to history event numbers and the assessment to the trial. Record digests use `evidence.digest` on decoded JSON values, with the event stream treated as an ordered list. These links detect drift. They do not authenticate a bundle from an untrusted source.
