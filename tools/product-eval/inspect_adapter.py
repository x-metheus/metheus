"""Run the pinned offline Inspect diagnostic or replay its evidence without Inspect."""

import argparse
import json
import os
from pathlib import Path
import sys
import tempfile

from evidence import digest, private_output, read_run, reconcile
import plan
import workload

HERE = Path(__file__).resolve().parent
PROFILE = HERE / "fixtures" / "inspect.json"


def evaluate(study, logs, dispatch, assess):
    """Map frozen rows to native samples. The caller owns admission and evidence."""
    import anyio
    import inspect_ai
    from inspect_ai.dataset import MemoryDataset, Sample
    from inspect_ai.scorer import Score, scorer
    from inspect_ai.solver import solver

    if inspect_ai.__version__ != "0.3.297":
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
            or any(trial[k] != v for k, v in row.items())):
        raise ValueError("wrong trial")
    assessment = workload.assess(manifest, trial, events)
    if saved != [assessment]:
        raise ValueError("assessment mismatch")
    return trial, assessment


def replay(out):
    """Recompute mechanical assessments and compare with native Inspect JSON."""
    study = json.loads((out / "plan.json").read_bytes())
    native, = (out / "logs").glob("*.json")
    log = json.loads(native.read_bytes())
    trials, assessments = [], []
    for row in study["planned"]:
        trial, assessment = _read_trial(study, row, out)
        trials.append(trial)
        assessments.append(assessment)
    summary = reconcile(study, trials, assessments)
    summary.update(framework=log["status"], stability="insufficient evidence")
    return summary


def run(study, daemon, out):
    if study["profile"] != json.loads(PROFILE.read_bytes()) or out.is_relative_to(HERE.parents[1]):
        raise ValueError("expected the mock diagnostic and fresh private output outside the repository")
    out.mkdir(mode=0o700)
    with private_output(out / "plan.json") as stream:
        print(json.dumps(study), file=stream)

    def dispatch(row):
        key = row["trial_id"]
        workload.run(daemon, out / key, study=study, trial_id=key)

    def assess(row):
        return _read_trial(study, row, out)[1]

    evaluate(study, out / "logs", dispatch, assess)
    return replay(out)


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
        # The optional framework discovers user settings and ancestor .env files on import.
        with tempfile.TemporaryDirectory() as home:
            os.environ.clear()
            os.environ.update(HOME=home, PATH=os.defpath)
            Path(home, ".env").touch()
            with contextlib.chdir(home):
                summary = run(study, daemon, out)
    else:
        summary = replay(args.out)
    print(json.dumps(summary))
    return 2 if not summary["complete"] else int(summary["failed"])


if __name__ == "__main__":
    import contextlib
    try:
        sys.exit(main())
    except (ImportError, OSError, KeyError, TypeError, ValueError) as exc:
        print(f"Check the pinned Inspect environment, plan and evidence ({type(exc).__name__})", file=sys.stderr)
        sys.exit(2)
