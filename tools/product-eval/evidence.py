"""Version 1 trial records. Completeness is independent of product verdicts."""

from collections import Counter
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import re
import sys
import threading
import time
from uuid import uuid4


def run_cli(main, subject):
    """Keep malformed private inputs and local paths out of CLI diagnostics."""
    try:
        sys.exit(main())
    except (ValueError, OSError, KeyError, TypeError, AttributeError, IndexError, RecursionError) as error:
        print(f"Invalid {subject} input or output ({type(error).__name__})", file=sys.stderr)
        sys.exit(2)


def private_output(path):
    """Create once. The creator's open descriptor is the only writer."""
    return open(path, "x", encoding="utf-8", opener=lambda name, flags: os.open(name, flags, 0o400))


def save(path, document):
    """Publish a closed snapshot in one no-replace operation on the same filesystem."""
    path = Path(path)
    temporary = path.with_name(f".{uuid4().hex}.tmp")
    output = private_output(temporary)
    try:
        with output:
            print(json.dumps(document, allow_nan=False), file=output)
            output.flush()
            os.fsync(output.fileno())
        if os.name == "nt":
            temporary.rename(path)  # Windows rename refuses an existing destination.
        else:
            os.link(temporary, path)
    finally:
        if os.name == "nt" and temporary.exists():
            temporary.chmod(0o600)
        temporary.unlink(missing_ok=True)


def snapshot_gap(summary, name):
    """A missing match with prior evidence must never promote a successful recovery."""
    summary["complete"] = False
    summary.setdefault("snapshot_gaps", []).append(name)


def publish_summary(directory, summary, *, gaps=()):
    path = directory / "summary.json"
    # A separate snapshot may be damaged even when this summary is intact.
    original = digest(summary)
    for name in gaps:
        snapshot_gap(summary, name)
    if not path.exists():
        save(path, summary)
        return
    try:
        prior = json.loads(path.read_bytes())
        if digest(prior) in (original, digest(summary)):
            return
        if isinstance(prior, dict) and prior.get("failed") is True:
            summary["failed"] = True
    except (OSError, ValueError):
        pass
    snapshot_gap(summary, path.name)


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


# Incomplete streams have no final digest. Check the fields needed by replay
# before accepting a line, so a damaged milestone cannot erase earlier work.
_REPLAY_FIELDS = {
    "committed": {"interim": bool},
    "trigger": {"tick": int, "task": str, "status": int},
    "settlement": {"tick": int, "task": str, "idle": list, "commits": int, "notifications": int,
                   "errors": int, "failures": int},
    "provider_first_token": {"role": str},
    "span_start": {"role": str},
    "span_end": {"start": int},
    "waiting_for_answer": {"card": dict},
    "drain_finished": {"limit_ns": int},
    "memory_request": {"role": str},
}


def _flushed_prefix(path, trial_id):
    """Stop at the first bad line. Never stitch observations across a gap."""
    events, offsets = [], {}
    if not path.exists():
        return events
    with path.open("rb") as stream:
        for line in stream:
            if not line.endswith(b"\n"):
                break
            try:
                event = json.loads(line)
                if (not isinstance(event, dict) or type(event.get("seq")) is not int
                        or event["seq"] != len(events) + 1 or not isinstance(event.get("kind"), str)
                        or event.get("trial_id", trial_id) != trial_id):
                    break
                fields = _REPLAY_FIELDS.get(event["kind"], {})
                if any(type(event.get(key)) is not expected for key, expected in fields.items()):
                    break
                # A worker request can explicitly have no active turn.
                if event["kind"] == "memory_request" and "turn" not in event:
                    break
                if event["kind"] == "snapshot" and event.get("phase") == "trigger" and not event.get("bot"):
                    break
                observer = event.get("observer", "collector")
                if (offset := event.get("offset_ns")) is not None:
                    if type(offset) is not int or offset < offsets.get(observer, 0):
                        break
                    offsets[observer] = offset
                digest(event)  # Reject non-finite numbers before including the event in a snapshot.
            except (TypeError, ValueError):
                break
            events.append(event)
    return events


def read_run(directory):
    """Read a single-trial bundle without executing any product or scorer code."""
    return read_bundle(directory)[:4]


def read_bundle(directory):
    """Read the cached summary only from the same verified report as its rows."""
    manifest = json.loads((directory / "manifest.json").read_bytes())
    if type(manifest["version"]) is not int or manifest["version"] != 1:
        raise ValueError("unsupported manifest version")
    report_path = directory / "report.json"
    try:
        report = json.loads(report_path.read_bytes())
    except (FileNotFoundError, json.JSONDecodeError, UnicodeDecodeError):
        # No final record. Keep the original bytes and never infer a verdict.
        row, = manifest["planned"]
        return manifest, [], [], _flushed_prefix(directory / "events.jsonl", row["trial_id"]), None
    if (type(report["version"]) is not int or report["version"] != 1
            or report["manifest_sha256"] != digest(manifest)):
        raise ValueError("unsupported report or manifest mismatch")
    events = [json.loads(line) for line in (directory / "events.jsonl").read_bytes().splitlines()]
    for trial in report["trials"]:
        if trial["manifest_sha256"] != report["manifest_sha256"] or trial["events_sha256"] != digest(events):
            raise ValueError("trial source mismatch")
    return manifest, report["trials"], report["assessments"], events, report.get("summary")


def classify_unavailable(summary, unavailable):
    """Keep known exclusions separate from lost rows without enlarging coverage."""
    if unavailable.keys() - set(summary["missing"]):
        raise ValueError("unavailable trial outside missing rows")
    summary["unavailable"] = unavailable
    for key in ("missing", "missing_assessments"):
        summary[key] = [trial_id for trial_id in summary[key] if trial_id not in unavailable]


def valid_assessment_version(field, value):
    """Core rubrics use revision and SHA-256 pins. Other versions are named."""
    if field == "rubric" and isinstance(value, dict):
        version, checksum = value.get("version"), value.get("sha256")
        return (type(version) is int and version > 0 and isinstance(checksum, str)
                and re.fullmatch(r"[0-9a-f]{64}", checksum) is not None)
    return isinstance(value, str) and bool(value.strip())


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
