"""Version 1 trial records. Completeness is independent of product verdicts."""

from collections import Counter
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import threading
import time


def private_output(path):
    """Create once. The creator's open descriptor is the only writer."""
    return open(path, "x", encoding="utf-8", opener=lambda name, flags: os.open(name, flags, 0o400))


def save(path, document):
    with private_output(path) as output:
        print(json.dumps(document, allow_nan=False), file=output)


def check_output(directory):
    if directory.resolve().is_relative_to(Path(__file__).resolve().parents[2]):
        raise ValueError("use a fresh private output directory outside the repository")


@contextmanager
def capture(directory, manifest):
    """Pin a single-trial plan before dispatch. Flush each event in capture order."""
    check_output(directory)
    directory.mkdir(mode=0o700)
    save(directory / "manifest.json", manifest)
    events = []
    lock = threading.Lock()
    start = time.monotonic_ns()
    with private_output(directory / "events.jsonl") as stream:
        def append(observation):
            with lock:
                event = {**observation, "seq": len(events) + 1, "offset_ns": time.monotonic_ns() - start}
                stream.write(json.dumps(event, allow_nan=False) + "\n")
                stream.flush()
                events.append(event)
                return event

        yield events, append


def digest(value):
    """SHA-256 of a canonical JSON value, independent of file formatting."""
    data = json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False)
    return hashlib.sha256(data.encode()).hexdigest()


def read_run(directory):
    """Read a single-trial bundle without executing any product or scorer code."""
    manifest = json.loads((directory / "manifest.json").read_bytes())
    if type(manifest["version"]) is not int or manifest["version"] != 1:
        raise ValueError("unsupported manifest version")
    report_path = directory / "report.json"
    if not report_path.exists():
        # Interrupted after pinning. Only complete, flushed lines are observable.
        # Keep a torn final write on disk and never synthesize a trial or verdict.
        path = directory / "events.jsonl"
        events = []
        if path.exists():
            with path.open("rb") as stream:
                for line in stream:
                    if not line.endswith(b"\n"):
                        break
                    event = json.loads(line)
                    if event.get("seq") != len(events) + 1:
                        raise ValueError("invalid partial observation sequence")
                    events.append(event)
        return manifest, [], [], events
    report = json.loads(report_path.read_bytes())
    if (type(report["version"]) is not int or report["version"] != 1
            or report["manifest_sha256"] != digest(manifest)):
        raise ValueError("unsupported report or manifest mismatch")
    events = [json.loads(line) for line in (directory / "events.jsonl").read_bytes().splitlines()]
    for trial in report["trials"]:
        if trial["manifest_sha256"] != report["manifest_sha256"] or trial["events_sha256"] != digest(events):
            raise ValueError("trial source mismatch")
    return manifest, report["trials"], report["assessments"], events


def classify_unavailable(summary, unavailable):
    """Keep known exclusions separate from lost rows without enlarging coverage."""
    if unavailable.keys() - set(summary["missing"]):
        raise ValueError("unavailable trial outside missing rows")
    summary["unavailable"] = unavailable
    for key in ("missing", "missing_assessments"):
        summary[key] = [trial_id for trial_id in summary[key] if trial_id not in unavailable]


def reconcile(manifest, trials, assessments):
    """Reconcile actual trial and assessment IDs against the pinned plan."""
    planned = [row["trial_id"] for row in manifest["planned"]]
    if (type(manifest["version"]) is not int or manifest["version"] != 1
            or not planned or len(set(planned)) != len(planned)):
        raise ValueError("expected a version 1 manifest with distinct planned trials")
    observed = Counter(row["trial_id"] for row in trials)
    judged = Counter(row["trial_id"] for row in assessments)
    scores = {row["trial_id"]: row for row in assessments}
    gaps = {
        "missing": sorted(set(planned) - observed.keys()),
        "missing_assessments": sorted(set(planned) - judged.keys()),
        "unexpected": sorted((observed.keys() | judged.keys()) - set(planned)),
        "duplicates": sorted(key for key, count in (observed | judged).items() if count > 1),
        "wrong_run": sorted({row["trial_id"] for row in [*trials, *assessments]
                             if row["run_id"] != manifest["run_id"]}),
        "unresolved": [],
    }
    for trial in trials:
        score = scores.get(trial["trial_id"], {})
        if (trial["status"] != "completed" or trial["cleanup"] != "verified"
                or score.get("gaps") or score.get("evidence_sha256") != digest(trial)
                or score.get("verdict") not in ("pass", "fail", "violation")):
            gaps["unresolved"].append(trial["trial_id"])
    failed_checks = sum(check["passed"] is False and check.get("category") != "Preferred"
                        for score in assessments for check in score.get("checks", []))
    return {"run_id": manifest["run_id"], "planned": len(planned), "observed": len(trials),
            **gaps, "complete": not any(gaps.values()), "failed_checks": failed_checks,
            "failed": any(row["verdict"] in ("fail", "violation") for row in assessments)}
