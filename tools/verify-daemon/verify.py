"""Run the local Daemon checks, keeping separate evidence for each run."""

import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from collections import deque
from datetime import datetime, timezone

ROOT = Path(__file__).resolve().parents[2]
RESULT = re.compile(r"^test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;")


def checks():
    yield "format", ["cargo", "fmt", "--all", "--", "--check"]
    yield "diff", ["git", "diff", "--check", "HEAD"]
    for task in (
        "check-invariants",
        "test-rig-acl",
        "test-daemon-fast",
        "test-daemon-unit",
        "test-daemon-default",
        "test-daemon-recovery",
        "check-daemon-clippy",
    ):
        yield task, ["mise", "run", "--raw", task]
    yield "docs", [
        "cargo", "doc", "--locked", "--no-deps",
        "-p", "metheus-agent", "-p", "metheus-agent-daemon", "-p", "metheus-daemon-core",
    ]


def test_counts(lines):
    # Each Cargo invocation can report several binaries and doctest suites.
    counts = {"passed": 0, "failed": 0, "ignored": 0}
    for line in lines:
        if match := RESULT.match(line):
            for key, value in zip(counts, match.groups()):
                counts[key] += int(value)
    return counts


def run_check(name, command, directory):
    if name == "test-daemon-recovery" and os.name != "posix":
        return {"status": "skipped", "reason": "Unix-only backup fixture"}
    log = directory / f"{name}.log"
    env = dict(os.environ, CARGO_TERM_COLOR="never", NO_COLOR="1")
    if name == "docs":
        env["RUSTDOCFLAGS"] = "-D warnings"
    with log.open("w", encoding="utf-8") as output:
        try:
            code = subprocess.run(
                command, cwd=ROOT, env=env, stdout=output, stderr=subprocess.STDOUT,
            ).returncode
        except OSError as error:
            print(error, file=output)
            code = 1
    result = {"status": "failed" if code else "passed", "exit_code": code, "log": log.name}
    if name.startswith("test-daemon-"):
        with log.open(encoding="utf-8", errors="replace") as lines:
            counts = test_counts(lines)
        result.update(counts)
        if not code and not counts["passed"]:
            result.update(status="failed", reason="No passing Cargo tests found in the log")
    return result


def verify(directory, revision, dirty):
    summary = {"revision": revision, "dirty": dirty, "status": "running", "checks": {}}
    report = directory / "summary.json"
    print(f"Daemon verification report: {report}", flush=True)
    for name, command in checks():
        print(f"Running {name}", flush=True)
        result = run_check(name, command, directory)
        summary["checks"][name] = result
        print(name, json.dumps(result), flush=True)
        if result["status"] == "failed":
            summary["status"] = "failed"
            with (directory / result["log"]).open(encoding="utf-8", errors="replace") as log:
                sys.stderr.writelines(deque(log, maxlen=25))
        report.write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
        if summary["status"] == "failed":
            return 1
    summary["status"] = "passed"
    report.write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    return 0


def main():
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    dirty = bool(subprocess.check_output(["git", "status", "--porcelain"], cwd=ROOT))
    root = ROOT / "target" / "verify-daemon" / revision
    root.mkdir(parents=True, exist_ok=True)
    prefix = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ-")
    directory = Path(tempfile.mkdtemp(prefix=prefix, dir=root))
    return verify(directory, revision, dirty)


if __name__ == "__main__":
    sys.exit(main())
