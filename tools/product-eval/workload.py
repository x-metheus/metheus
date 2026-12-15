"""Run or replay the offline small-text fixture, outside the Core suite."""

import argparse
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import sys
from types import SimpleNamespace
from uuid import uuid4

from evidence import capture, check_output, digest, read_run, reconcile, save
from recovery import offline_home

HERE = Path(__file__).resolve().parent
MEMORY = HERE.parent / "memory-eval"
TURNS = [f"{n:03d}" for n in range(1, 21)]
LIMITS = {"context_window": 200000, "max_input_tokens": 158191, "max_output_tokens": 4096}


def file_digest(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def observation(kind, data):
    """Allowlist only mechanical evidence. Never serialize the memory report or conversation."""
    if kind == "request":
        role = data["kind"]
        if role == "main" and data["turn"] is None:
            role = "setup"
        return {"kind": role, "turn": data["turn"], "wire_input_tokens_estimate": data["wire_input_tokens_estimate"],
                "scripted_model": data["model"] == "scripted-model", "foreign": data["foreign"],
                "pairs_ok": data["pairs_ok"]}
    if kind == "turn":
        return {"kind": kind, "turn": data["turn"], "prompt_sha256": digest(data["prompt"]),
                "reply_sha256": digest(data["answer"]), "committed": data["answer"] is not None and not data["error"]}
    if kind == "history":
        return {"kind": kind, "messages": [{"id": message["id"], "role": message["role"],
                                            "text_sha256": digest(message["text"])} for message in data]}
    if kind == "daemon_stopped":
        return {"kind": kind, "verified": data}
    if kind == "cleanup":
        return {"kind": kind, "home_removed": data["home_removed"], "provider_stopped": data["provider_stopped"]}
    raise ValueError("unknown observation")


def assess(manifest, trial, events):
    """Assess the single-commit fixture from saved observations alone."""
    checks = []
    interrupted = trial["status"] in ("error", "canceled")

    def check(rule, passed, refs, observed, *, incomplete=False, **details):
        if interrupted and incomplete:
            passed = None
        checks.append({"rule": rule, "passed": passed, "events": [e["seq"] for e in refs],
                       "observed": observed, **details})

    for kind in ("turn", "main", "setup", "history"):
        rows = [e for e in events if e["kind"] == kind]
        if kind in ("turn", "main"):
            markers = [e["turn"] for e in rows]
            check(kind + "_ids", markers == TURNS, rows, markers,
                  incomplete=len(markers) < len(TURNS) and markers == TURNS[:len(markers)])
        else:
            check(kind + "_count", len(rows) == 1, rows, len(rows), incomplete=not rows)
    messages = []
    for event in events:
        kind = event["kind"]
        if kind == "turn":
            check("commit", event["committed"], [event], event["turn"], incomplete=not event["committed"])
            messages.extend([("user", event["prompt_sha256"]), ("assistant", event["reply_sha256"])])
        elif kind == "history":
            observed = [(m["role"], m["text_sha256"]) for m in event["messages"]]
            ids = [m["id"] for m in event["messages"]]
            matches = len(ids) == 2 * len(TURNS) and observed == messages and ids == sorted(set(ids))
            check("durable_history", matches, [event], len(ids),
                  incomplete=len(ids) < 2 * len(TURNS) and observed == messages and ids == sorted(set(ids)))
        elif kind in ("main", "setup", "observer", "reflector"):
            valid = event["scripted_model"] and event["pairs_ok"] and event["foreign"] == (kind == "setup")
            check("request_isolation", valid, [event], kind)
            if kind == "main":
                size = event["wire_input_tokens_estimate"]
                limit = manifest["wire_limit"]
                check("wire_limit", 0 < size <= limit, [event], size, turn=event["turn"], limit=limit)
    check("memory_assertions", trial["issue_count"] == 0, events, trial["issue_count"],
          incomplete=trial["issue_count"] is None)
    check("offline_only", trial["semantic_judgments"] == [], [], len(trial["semantic_judgments"]))
    verdict = "fail" if any(c["passed"] is False for c in checks) else "pass"
    if interrupted and verdict != "fail":
        verdict = "execution_error" if trial["status"] == "error" else "canceled"
    return {"run_id": manifest["run_id"], "trial_id": trial["trial_id"], "evidence_sha256": digest(trial),
            "rubric": "small-text-v1", "scorer": "offline-mechanical-v2" if interrupted else "offline-mechanical-v1",
            "checks": checks,
            "verdict": verdict}


def compatible(saved, score):
    """Recognize the exact older error record, which marked missing assertions false."""
    if digest(saved) == digest([score]):
        return True
    if score["scorer"] != "offline-mechanical-v2":
        return False
    checks = [dict(c, passed=False) if c["passed"] is None else c for c in score["checks"]]
    legacy = dict(score, scorer="offline-mechanical-v1", verdict="execution_error", checks=checks)
    return digest(saved) == digest([legacy])


def memory_fixture():
    sys.path.insert(0, str(MEMORY))
    try:
        import evaluate
        return evaluate
    finally:
        sys.path.pop(0)


def small_text(fixtures):
    workloads = [row for row in fixtures["workloads"] if row["name"] == "small-text"]
    if (fixtures["version"] != 1 or len(workloads) != 1 or workloads[0]["model"] != "scripted-model"
            or workloads[0].get("tool_steps") or workloads[0].get("switch_model")):
        raise ValueError("expected the offline small-text fixture")
    return workloads[0]


def run(daemon, out, wire_limit=None, *, study=None, trial_id=None):
    """Dispatch one scripted Responses trial through the existing memory workload."""
    out = out.resolve()
    check_output(out)
    evaluate = memory_fixture()
    fixtures = json.loads(evaluate.FIXTURES.read_bytes())
    workload = small_text(fixtures)
    if study is not None:
        row, = [r for r in study["planned"] if r["trial_id"] == trial_id]
        if row["case_id"] != "small-text" or row["unavailable"] or wire_limit is not None:
            raise ValueError("expected a planned small-text wire check")
        wire_limit = row["wire_limit"]
    # Keep the advertised model and legacy memory assertions identical across wire checks.
    if wire_limit is None:
        wire_limit = workload["input_budget"]
    if type(wire_limit) is not int or wire_limit < 1:
        raise ValueError("wire limit must be a positive integer")
    workload["advertised_model_metadata"] = {workload["model"]: LIMITS}
    cfg = SimpleNamespace(mode="offline", daemon=daemon.resolve(strict=True), recall_model=None, prices=None,
                          **dict.fromkeys(evaluate.POLICY))
    if study is None:
        run_id = uuid4().hex
        plan = {"trial_id": run_id + "-1", "case_id": "small-text", "arm": "offline", "pair_key": "small-text/1",
                "goal": "Verify 20 single-commit turns, isolated requests, wire budget and durable history"}
    else:
        run_id, plan = study["run_id"], row
    inputs = {path.name: file_digest(path) for path in (evaluate.FIXTURES, MEMORY / "evaluate.py",
                                                         HERE / "evidence.py", HERE / "workload.py", HERE / "recovery.py")}
    inputs["daemon"] = file_digest(cfg.daemon)
    manifest = {"version": 1, "run_id": run_id, "planned": [plan], "inputs": inputs, "settings": workload,
                "wire_limit": wire_limit, "origin": datetime.now(timezone.utc).isoformat()}
    if study is not None:
        if any(inputs.get(k) != v for k, v in study["cases"]["small-text"]["pins"].items()):
            raise ValueError("small-text input drift")
        manifest["study_sha256"] = digest(study)
    error = None
    result = None
    with capture(out, manifest) as (events, append):
        def observe(kind, data):
            append(observation(kind, data))

        try:
            result = evaluate.run_workload(cfg, workload, fixtures["scenario"], 1, observe=observe,
                                           home_factory=offline_home)
        except Exception as exc:
            # Exception text may include a path, a credential or the raw request.
            error = type(exc).__name__
    cleaned = any(e["kind"] == "daemon_stopped" and e["verified"] for e in events) and any(
        e["kind"] == "cleanup" and e["home_removed"] and e["provider_stopped"] for e in events)
    committed = [e["turn"] for e in events if e["kind"] == "turn" and e["committed"]]
    trial = {**plan, "run_id": run_id, "manifest_sha256": digest(manifest), "events_sha256": digest(events),
             "task_state": "committed" if committed == TURNS else "unresolved",
             "effects": [e["seq"] for e in events if e["kind"] == "history"],
             "status": "error" if error else "completed", "error": error,
             "cleanup": "verified" if cleaned else "unknown", "issue_count": len(result["issues"]) if result else None,
             "semantic_judgments": [{"passed": score["passed"]} for score in result["scores"]] if result else []}
    assessments = [assess(manifest, trial, events)]
    summary = reconcile(manifest, [trial], assessments)
    report = {"version": 1, "manifest_sha256": digest(manifest), "trials": [trial],
              "assessments": assessments, "summary": summary}
    save(out / "report.json", report)
    return report


def replay(out):
    manifest, trials, saved, events = read_run(out)
    scores = [assess(manifest, trial, events) for trial in trials]
    matched = compatible(saved, scores[0]) if len(scores) == 1 else digest(saved) == digest(scores)
    summary = reconcile(manifest, trials, scores if matched else saved)
    if not matched:
        summary["complete"] = False
        summary["assessment_mismatch"] = True
        summary["failed"] |= any(row["verdict"] == "fail" for row in scores)
    return summary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    execute = commands.add_parser("run")
    execute.add_argument("--daemon", type=Path, required=True)
    execute.add_argument("--out", type=Path, required=True)
    execute.add_argument("--wire-limit", type=int, help="maximum estimated input tokens per measured request")
    commands.add_parser("replay").add_argument("out", type=Path)
    args = parser.parse_args()
    summary = run(args.daemon, args.out, args.wire_limit)["summary"] if args.command == "run" else replay(args.out)
    print(json.dumps(summary))
    return 2 if not summary["complete"] else int(summary["failed"])


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (ValueError, OSError, KeyError, TypeError) as exc:
        print(f"Invalid workload input or output ({type(exc).__name__})", file=sys.stderr)
        sys.exit(2)
