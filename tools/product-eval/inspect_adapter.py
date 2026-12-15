"""Run the pinned offline Inspect diagnostic or replay its evidence without Inspect."""

import argparse
from collections import Counter
import contextlib
import json
import os
from pathlib import Path
import sys
import tempfile

from evidence import check_output, digest, read_run, reconcile, save
import plan
import workload

HERE = Path(__file__).resolve().parent
PROFILE = HERE / "fixtures" / "inspect.json"
VERSION = "0.3.297"


def evaluate(study, logs, dispatch, assess):
    """Map frozen rows to native samples. The caller owns admission and evidence."""
    import anyio
    import inspect_ai
    from inspect_ai.dataset import MemoryDataset, Sample
    from inspect_ai.scorer import Score, scorer
    from inspect_ai.solver import solver

    if inspect_ai.__version__ != VERSION:
        raise ValueError("expected Inspect AI 0.3.297")
    rows = {row["trial_id"]: row for row in study["planned"]}
    samples = [Sample(id=key, input="Offline diagnostic") for key in rows]

    @solver
    def metheus():
        async def solve(state, generate):
            await anyio.to_thread.run_sync(dispatch, rows[state.sample_id])
            return state
        return solve

    @scorer(metrics=[])
    def mechanical():
        async def score(state, target):
            assessment = assess(rows[state.sample_id])
            if assessment is None:
                return None  # No product judgment for an unavailable or undispatched row.
            verdict = assessment["verdict"]
            return Score(value=int(verdict == "pass"), answer=verdict,
                         metadata={"assessment_sha256": digest(assessment)})
        return score

    task = inspect_ai.Task(name="metheus", dataset=MemoryDataset(samples), solver=metheus(), scorer=mechanical(),
                           metadata={"study_sha256": digest(study)})
    inspect_ai.eval(task, model="mockllm/model", max_samples=1, epochs=1, retry_on_error=0, fail_on_error=False,
                    log_dir=str(logs), log_format="json", display="none", log_samples=True, log_buffer=1)


def _read_trial(study, row, out):
    manifest, trials, saved, events = read_run(out / row["trial_id"])
    trial, = trials
    if (manifest["study_sha256"] != digest(study) or manifest["planned"] != [row]
            or manifest["run_id"] != study["run_id"] or manifest["wire_limit"] != row["wire_limit"]
            or any(manifest["inputs"][k] != v for k, v in study["cases"]["small-text"]["pins"].items())
            or trial["run_id"] != study["run_id"] or any(trial[k] != v for k, v in row.items())):
        raise ValueError("wrong trial")
    assessment = workload.assess(manifest, trial, events)
    return manifest, trial, assessment, saved, events


def reconcile_log(study, log, trials, assessments, *, legacy=None):
    """Keep findings from the trial bundles even when Inspect reports partial work."""
    summary = reconcile(study, trials, assessments)
    planned = [row["trial_id"] for row in study["planned"]]
    judged = {a["trial_id"]: a for a in assessments}
    # Native scores identify the exact original assessment, even after compatible replay.
    judged.update(legacy or {})
    gaps = {}
    status = log.get("status")
    if status not in ("success", "started", "cancelled", "error"):
        status = "unknown"
    if status != "success":
        gaps[status] = []
    if log.get("error") is not None:
        gaps["error"] = []
    if log.get("invalidated"):
        gaps["invalidated"] = []
    spec = log.get("eval") or {}
    if (log.get("version") != 2 or spec.get("model") != "mockllm/model"
            or spec.get("packages", {}).get("inspect_ai") != VERSION
            or spec.get("metadata", {}).get("study_sha256") != digest(study)
            or spec.get("dataset", {}).get("sample_ids") != planned):
        gaps["wrong_study"] = []
    results = log.get("results") or {}
    if any(results.get(k) != len(planned) for k in ("completed_samples", "total_samples")):
        gaps["counts"] = []
    seen = Counter()
    for sample in log.get("samples") or []:
        key = sample.get("id")
        if key not in planned:
            # Unexpected IDs, exception text and limit reasons may contain private data.
            gaps["unexpected"] = gaps.get("unexpected", 0) + 1
            continue
        seen[key] += 1
        if sample.get("epoch") != 1:
            gaps.setdefault("epoch", []).append(key)
        if sample.get("error") is not None or sample.get("error_retries"):
            gaps.setdefault("error", []).append(key)
        if sample.get("invalidation") is not None:
            gaps.setdefault("invalidated", []).append(key)
        if sample.get("limit") is not None:
            kind = sample["limit"].get("type")
            reason = {"time": "timeout", "working": "timeout", "operator": "cancelled"}.get(kind, "limit")
            gaps.setdefault(reason, []).append(key)
        score = (sample.get("scores") or {}).get("mechanical") or {}
        assessment = judged.get(key)
        if (not assessment or score.get("answer") != assessment["verdict"]
                or score.get("value") != int(assessment["verdict"] == "pass")
                or (score.get("metadata") or {}).get("assessment_sha256") != digest(assessment)):
            gaps.setdefault("score", []).append(key)
    for key in planned:
        if seen[key] != 1:
            gaps.setdefault("missing" if seen[key] == 0 else "duplicate", []).append(key)
    summary.update(framework=status, inspect_gaps=gaps, complete=summary["complete"] and not gaps,
                   stability="insufficient evidence")
    return summary


def read_inputs(out):
    """Retain original trial bundles alongside the native diagnostic replay status."""
    study = json.loads((out / "plan.json").read_bytes())
    # Historical plans need no current checkout pins. Validate IDs before using them as paths.
    if (study["run_id"] != "mock-small-text" or [r["trial_id"] for r in study["planned"]]
            != ["mock-small-text-1", "mock-small-text-2"]):
        raise ValueError("unknown diagnostic")
    trials, assessments, mismatches = [], [], []
    manifests, records, legacy, originals = {}, {}, {}, {}
    for row in study["planned"]:
        try:
            manifest, trial, assessment, saved, events = _read_trial(study, row, out)
        except (OSError, KeyError, TypeError, ValueError):
            continue  # Reconcile the absent or unreadable bundle as missing.
        trials.append(trial)
        assessments.append(assessment)
        manifests[row["trial_id"]] = manifest
        records[row["trial_id"]] = events
        if len(saved) == 1 and saved != [assessment]:
            originals[row["trial_id"]] = saved[0]
        if not workload.compatible(saved, assessment):
            mismatches.append(row["trial_id"])
        elif saved != [assessment]:
            legacy[row["trial_id"]] = saved[0]
    try:
        native, = (out / "logs").glob("*.json")
        log = json.loads(native.read_bytes())
        summary = reconcile_log(study, log, trials, assessments, legacy=legacy)
    except (OSError, AttributeError, KeyError, TypeError, ValueError):
        summary = reconcile_log(study, {}, trials, assessments)
    if (out / "interrupted.json").exists():
        summary.update(complete=False, interrupted=True)
        summary["inspect_gaps"]["cancelled"] = []
    if mismatches:
        summary.update(complete=False, assessment_mismatch=mismatches)
    return dict(manifest=study, trials=trials, assessments=assessments, trial_manifests=manifests,
                events=records, summary=summary, synthetic=True, saved_assessments=originals,
                assessment_gaps={key: "assessment_mismatch" for key in mismatches})


def replay(out):
    """Recompute mechanical assessments and compare with native Inspect JSON."""
    return read_inputs(out)["summary"]


def run(study, daemon, out):
    if digest(study) != digest(plan.prepare(json.loads(PROFILE.read_bytes()))):
        raise ValueError("expected the mock diagnostic")
    check_output(out)
    out.mkdir(mode=0o700)
    save(out / "plan.json", study)

    def dispatch(row):
        key = row["trial_id"]
        workload.run(daemon, out / key, study=study, trial_id=key)

    def assess(row):
        _, _, assessment, saved, _ = _read_trial(study, row, out)
        if saved != [assessment]:
            raise ValueError("assessment mismatch")
        return assessment

    logs = out / "logs"
    logs.mkdir(mode=0o700)
    try:
        evaluate(study, logs, dispatch, assess)
    except KeyboardInterrupt:
        save(out / "interrupted.json", {"status": "cancelled"})
    for native in logs.glob("*.json"):
        native.chmod(0o400)
    summary = replay(out)
    save(out / "summary.json", summary)
    return summary


@contextlib.contextmanager
def isolated_environment():
    """Inspect discovers user settings and ancestor .env files on import."""
    previous = dict(os.environ)
    try:
        with tempfile.TemporaryDirectory() as home, contextlib.chdir(home):
            os.environ.clear()
            os.environ.update(HOME=home, PATH=os.defpath)
            Path(home, ".env").touch()
            yield
    finally:
        os.environ.clear()
        os.environ.update(previous)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    execute = commands.add_parser("run")
    execute.add_argument("--plan", type=Path, required=True)
    execute.add_argument("--sha256", required=True)
    execute.add_argument("--daemon", type=Path, required=True)
    execute.add_argument("--out", type=Path, required=True)
    commands.add_parser("replay").add_argument("out", type=Path)
    args = parser.parse_args()
    if args.command == "run":
        study = plan.load_plan(args.plan, expected_sha256=args.sha256)
        daemon = args.daemon.resolve(strict=True)
        out = args.out.resolve()
        with isolated_environment():
            summary = run(study, daemon, out)
    else:
        summary = replay(args.out)
    print(json.dumps(summary))
    return 2 if not summary["complete"] else int(summary["failed"])


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (ImportError, OSError, KeyError, TypeError, ValueError, RuntimeError) as exc:
        print(f"Check the pinned Inspect environment, plan and evidence ({type(exc).__name__})", file=sys.stderr)
        sys.exit(2)
