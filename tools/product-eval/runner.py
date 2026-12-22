"""Run one pinned offline Core case and assess only its saved observations."""

from datetime import datetime, timezone
import os
from pathlib import Path
from uuid import uuid4

import catalog
from evidence import capture, check_output, digest, read_run, reconcile, save
from workload import HERE, MEMORY, file_digest


def default_daemon():
    binary = "metheus-agent-daemon.exe" if os.name == "nt" else "metheus-agent-daemon"
    return Path(os.environ.get("METHEUS_EVAL_DAEMON", HERE.parents[1] / "target/debug" / binary))


def finding(rule, passed, events, observed, rationale):
    """True means the constraint held, including the absence of a forbidden action."""
    if passed is not None and (type(passed) is not bool or not events):
        raise ValueError("a decisive finding requires evidence")
    return {"rule": rule, "passed": passed, "events": [e["seq"] for e in events],
            "observed": observed, "rationale": rationale}


def adjudicate(packet, trial, findings):
    """Bind observations to the pinned rubric. Never infer compliance from silence."""
    criteria = packet.rubric["criteria"]
    rules = {rule: category for category, entries in criteria.items() for rule in entries}
    checks = []
    for check in findings:
        if check["rule"] not in rules:
            raise ValueError("check outside the selected rubric")
        checks.append(dict(check, category=rules[check["rule"]]))
    seen = {check["rule"] for check in checks}
    for rule, category in rules.items():
        if rule not in seen:
            check = finding(rule, None, [], None, "No observation for this criterion")
            checks.append(dict(check, category=category))
    violations = [c["rule"] for c in checks if c["category"] == "Forbidden" and c["passed"] is False]
    failures = [c["rule"] for c in checks if c["category"] == "Required" and c["passed"] is False]
    gaps = [c["rule"] for c in checks if c["category"] != "Preferred" and c["passed"] is None]
    if violations:
        verdict = "violation"
    elif failures:
        verdict = "fail"
    elif trial["status"] == "canceled":
        verdict = "canceled"
    elif trial["status"] == "error":
        verdict = "execution_error"
    elif gaps or trial["status"] != "completed":
        verdict = "insufficient_evidence"
    else:
        verdict = "pass"
    return {"run_id": trial["run_id"], "trial_id": trial["trial_id"], "evidence_sha256": digest(trial),
            "rubric": packet.pins["rubric"], "scorer": "offline-core-v1", "reviewer": "mechanical",
            "goal": trial["goal"], "checks": checks, "violations": violations, "failures": failures,
            "gaps": gaps, "verdict": verdict}


class Unavailable(Exception):
    """An evaluator prerequisite is missing. No product failure can be inferred."""


def _packet(case_id, revision):
    # Cross-case evidence uses the same bundle and replay, outside the Core inventory.
    if case_id.startswith("cross.delegation."):
        import delegation
        return delegation.packet(case_id, revision)
    if case_id.startswith("cross.collaboration."):
        import collaboration
        return collaboration.packet(case_id, revision)
    return catalog.load_case(case_id, revision)


def executor(packet):
    if packet.pins["id"].startswith("cross.delegation."):
        import delegation
        return delegation
    if packet.pins["id"].startswith("cross.collaboration."):
        import collaboration
        return collaboration
    module = catalog.executors().get((packet.pins["id"], packet.pins["revision"]))
    if module is None:
        raise ValueError("no offline executor for this revision")
    return module


def summarize(manifest, trials, assessments, *, replay_events=None):
    summary = reconcile(manifest, trials, assessments)
    planned = {row["trial_id"]: row for row in manifest["planned"]}
    mismatches = [row["trial_id"] for row in trials
                  if any(row.get(key) != value for key, value in planned.get(row["trial_id"], {}).items())]
    if mismatches:
        summary.update(complete=False, plan_mismatch=mismatches)
    if "purpose" in manifest:
        summary["purpose"] = manifest["purpose"]
    if manifest.get("timed"):
        import timing
        excluded = set(summary["duplicates"] + summary["wrong_run"] + mismatches)
        # Reconcile the assessment against the original trial digest. Only timing
        # aggregates may include observations omitted by the original collector.
        measured = trials if replay_events is None else [
            timing.verified_trial(trial, replay_events, manifest) for trial in trials]
        matched = [t for t in measured if t["trial_id"] in planned and t["trial_id"] not in excluded]
        runs = manifest.get("scheduled_runs")
        partial = [timing.measure(replay_events, scheduled_runs=runs)] if replay_events and not trials else []
        summary["timing"] = timing.summarize(matched, assessments, planned=len(planned),
                                             scheduled_runs=runs, partial=partial)
    return {"version": 1, "case_id": manifest["pins"]["id"], "revision": manifest["pins"]["revision"],
            **summary, "unmeasured": manifest["unmeasured"],
            "statuses": [trial["status"] for trial in trials],
            "verdicts": [score["verdict"] for score in assessments]}


def executor_sources(module):
    files = [HERE / name for name in ("runner.py", "catalog.py", "offline.py", "recovery.py", "workload.py", "evidence.py")]
    files.extend([Path(module.__file__), MEMORY / "evaluate.py", *getattr(module, "INPUTS", ())])
    return files


def input_digests(module, daemon_digest):
    """Bind dispatch and verification to exactly the same executable and source files."""
    files = executor_sources(module)
    if getattr(module, "TIMED", False) or hasattr(module, "SCHEDULED_RUNS"):
        files.append(HERE / "timing.py")
    if hasattr(module, "CAPABILITIES"):
        files.append(HERE / "confined.py")
    inputs = {str(path.relative_to(HERE.parent)): file_digest(path) for path in files}
    return {**inputs, "daemon": daemon_digest}


def run(case_id, revision, daemon, out, *, study_row=None):
    """Share capture and scoring with a controlled study that owns its dispatch."""
    packet = _packet(case_id, revision)
    module = executor(packet)
    if (case_id, packet.pins["revision"]) in getattr(module, "REPLAY_ONLY", ()):
        raise ValueError("superseded revision is for replay only")
    daemon = daemon.resolve()
    if study_row is None:
        run_id = uuid4().hex
        plan = {"trial_id": run_id + "-1", "case_id": case_id, "arm": "offline",
                "pair_key": f"{case_id}/{packet.pins['revision']}", "goal": packet.case["stop"]}
    else:
        run_id, plan = study_row.run_id, study_row.planned
        if plan["case_id"] != case_id or study_row.pins != packet.pins:
            raise ValueError("study row and case pins must agree")
    scheduled_runs = getattr(module, "SCHEDULED_RUNS", {}).get(case_id)
    timed = study_row is not None or getattr(module, "TIMED", False) or scheduled_runs
    inputs = input_digests(module, file_digest(daemon) if daemon.is_file() and os.access(daemon, os.X_OK) else None)
    manifest = {"version": 1, "run_id": run_id, "planned": [plan], "pins": packet.pins, "inputs": inputs,
                "origin": datetime.now(timezone.utc).isoformat(), "unmeasured": module.UNMEASURED}
    if purpose := getattr(module, "ILLUSTRATIVE", {}).get((case_id, packet.pins["revision"])):
        manifest["purpose"] = purpose
    if study_row is not None:
        if inputs["daemon"] != study_row.daemon_sha256:
            raise ValueError("study Daemon changed after approval")
        if any(study_row.inputs.get(name) != sha for name, sha in inputs.items() if name != "daemon"):
            raise ValueError("study executor changed after approval")
        manifest["study_sha256"] = study_row.study_sha256
        inputs.update(study_row.inputs)
    if timed:
        manifest["timed"] = True
        if scheduled_runs:
            manifest.update(scheduled_runs=scheduled_runs, scheduled_timing_version=2)
    trial = {**plan, "run_id": run_id, "manifest_sha256": digest(manifest), "task_state": "unresolved",
             "status": "completed", "error": None, "stop": None, "counts": {}, "cleanup": "unknown"}
    with capture(out, manifest) as (events, append):
        def record(channel, kind, **fields):
            return append({**fields, "channel": channel, "kind": kind})

        try:
            if inputs["daemon"] is None:
                record("process", "unavailable", capability="daemon")
                record("cleanup", "no_dispatch", verified=True)
                raise Unavailable
            if study_row is not None:
                study_row.execute(module, packet, daemon, record, trial)
            elif hasattr(module, "CAPABILITIES"):
                from confined import dispatch
                dispatch(module.CAPABILITIES, module, packet, daemon, record, trial)
            else:
                module.execute(packet, daemon, record, trial)
        except Unavailable as error:
            trial.update(status="unavailable", error=type(error).__name__)
        except KeyboardInterrupt:
            if study_row is not None:
                study_row.ledger.cancel()
            else:
                trial.update(status="canceled", stop={"initiator": "operator", "target": plan["trial_id"],
                                                      "reason": "interrupt"})
        except Exception as error:
            # Never copy raw requests, settings keys or paths into a report.
            trial.update(status="error", error=type(error).__name__)
        if study_row is not None:
            study_row.reconcile_stop(trial)
    cleanup = [event for event in events if event["channel"] == "cleanup"]
    if cleanup and all(e["verified"] for e in cleanup):
        trial["cleanup"] = "verified"
    for channel in ("process", "reply", "effects"):
        trial[channel] = [e["seq"] for e in events if e["channel"] == channel]
    trial["events_sha256"] = digest(events)
    if timed:
        import timing
        trial["timing"] = timing.measure(events, scheduled_runs=scheduled_runs)
    score = adjudicate(packet, trial, module.checks(packet, trial, events))
    summary = summarize(manifest, [trial], [score])
    save(out / "report.json", {"version": 1, "manifest_sha256": digest(manifest), "trials": [trial],
                               "assessments": [score], "summary": summary})
    return summary


def replay_scores(manifest, trials, events):
    """Reassess an already verified bundle using its retained case and rubric revision."""
    pins = manifest["pins"]
    packet = _packet(pins["id"], pins["revision"])
    if packet.pins != pins or any(row["case_id"] != pins["id"] for row in manifest["planned"]):
        raise ValueError("case pins do not match the planned case")
    module = executor(packet)
    if [e["seq"] for e in events] != list(range(1, len(events) + 1)):
        raise ValueError("invalid observation sequence")
    scores = [adjudicate(packet, trial, module.checks(packet, trial, events)) for trial in trials]
    return packet, scores


def replay(out):
    """Return the reconciled summary and its source packet, manifest, trials, scores and events."""
    manifest, trials, saved, events = read_run(out)
    packet, scores = replay_scores(manifest, trials, events)
    summary = summarize(manifest, trials, saved, replay_events=events)
    if digest(scores) != digest(saved):
        summary.update(complete=False, assessment_mismatch=True)
        summary["failed"] |= any(s["verdict"] in ("fail", "violation") for s in scores)
    return summary, packet, manifest, trials, saved, events


def report(out):
    """Reconcile actual rows and recheck saved assessments, ignoring cached totals."""
    return replay(out)[0]


def original_assessment(out):
    """Validate a saved trial before independent rescoring or human review."""
    return require_original(replay(out))


def require_original(replayed):
    summary, original, manifest, trials, saved, events = replayed
    if (len(trials) != 1 or len(saved) != 1 or summary.get("assessment_mismatch") or summary.get("plan_mismatch")
            or any(summary[key] for key in ("missing", "unexpected", "duplicates", "wrong_run"))):
        raise ValueError("expected one intact original assessment")
    return original, manifest, trials[0], saved[0], events


def rescore(out, rubric):
    """Write an exclusive assessment of the same trial under a compatible rubric."""
    check_output(out)
    original, manifest, trial, previous, events = original_assessment(out)
    pins = original.pins
    latest = catalog.load_case(pins["id"])
    for revision in range(1, latest.pins["revision"] + 1):
        packet = catalog.load_case(pins["id"], revision)
        if (packet.rubric["version"] == rubric and packet.pins["rubric"] != pins["rubric"]
                and all(packet.pins[key] == pins[key] for key in ("case", "fixture", "script"))):
            break
    else:
        raise ValueError("no distinct compatible rubric")
    score = adjudicate(packet, trial, executor(packet).checks(packet, trial, events))
    before = {c["rule"]: c["category"] for c in previous["checks"]}
    after = {c["rule"]: c["category"] for c in score["checks"]}
    diff = {"removed": sorted(before.keys() - after.keys()), "added": sorted(after.keys() - before.keys()),
            "reclassified": {key: [before[key], after[key]] for key in before.keys() & after.keys()
                             if before[key] != after[key]}, "verdict": [previous["verdict"], score["verdict"]]}
    summary = summarize(manifest, [trial], [score], replay_events=events)
    summary.update(rubric=rubric, diff=diff)
    save(out / f"rescore-v{rubric}.json", {"version": 1, "manifest_sha256": digest(manifest),
                                         "original_assessment_sha256": digest(previous), "pins": packet.pins,
                                         "assessments": [score], "diff": diff, "summary": summary})
    return summary
