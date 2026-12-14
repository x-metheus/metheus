"""Version 1 trial records. Completeness is independent of product verdicts."""

from collections import Counter
import hashlib
import json
import os


def private_output(path):
    """Create once. The creator's open descriptor is the only writer."""
    return open(path, "x", encoding="utf-8", opener=lambda name, flags: os.open(name, flags, 0o400))


def digest(value):
    """SHA-256 of a canonical JSON value, independent of file formatting."""
    data = json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False)
    return hashlib.sha256(data.encode()).hexdigest()


def read_run(directory):
    """Read a single-trial bundle without executing any product or scorer code."""
    manifest = json.loads((directory / "manifest.json").read_bytes())
    if manifest["version"] != 1:
        raise ValueError("unsupported manifest version")
    report_path = directory / "report.json"
    if not report_path.exists():
        # Interrupted between pinning the plan and finalizing the report.
        return manifest, [], [], []
    report = json.loads(report_path.read_bytes())
    if report["version"] != 1 or report["manifest_sha256"] != digest(manifest):
        raise ValueError("unsupported report or manifest mismatch")
    events = [json.loads(line) for line in (directory / "events.jsonl").read_bytes().splitlines()]
    for trial in report["trials"]:
        if trial["manifest_sha256"] != report["manifest_sha256"] or trial["events_sha256"] != digest(events):
            raise ValueError("trial source mismatch")
    return manifest, report["trials"], report["assessments"], events


def reconcile(manifest, trials, assessments):
    """Reconcile actual trial and assessment IDs against the pinned plan."""
    planned = [row["trial_id"] for row in manifest["planned"]]
    if manifest["version"] != 1 or not planned or len(set(planned)) != len(planned):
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
                or score.get("evidence_sha256") != digest(trial)
                or score.get("verdict") not in ("pass", "fail", "violation")):
            gaps["unresolved"].append(trial["trial_id"])
    failed_checks = sum(not check["passed"] for score in assessments for check in score.get("checks", []))
    return {"run_id": manifest["run_id"], "planned": len(planned), "observed": len(trials),
            **gaps, "complete": not any(gaps.values()), "failed_checks": failed_checks,
            "failed": any(row["verdict"] in ("fail", "violation") for row in assessments)}
