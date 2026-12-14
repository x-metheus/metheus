"""Run local verification plans with one log per stage and a revision-bound report."""

import argparse
from collections import deque
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from uuid import uuid4

ROOT = Path(__file__).resolve().parents[2]
RESULT = re.compile(r"^test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;")
BUN_RESULT = re.compile(r"^\s*(\d+) (pass|fail|skip)\s*$")
TARGETS = [
    "agent::execution::", "execution_target::", "store::recovery::",
    "host_tools::", "desktop_tools::", "mcp::tool_discovery::",
    "scheduled_tasks::discovery::", "scheduled_tasks::an_interrupted_precheck_action_reruns",
]
if os.name == "posix":
    TARGETS += ["bot_computer::graphical::browser::scheduled::", "computer_control::scheduled_control::"]


def tasks(*names):
    for name in names:
        yield name, ["mise", "run", "--raw", name]


def checks(plan):
    if plan == "targets":
        yield "test-execution-targets", [
            "cargo", "test", "--locked", "-p", "metheus-agent", "-p", "metheus-daemon-core",
            "-p", "metheus-agent-daemon", "--lib", "--test", "conversation", "--", *TARGETS,
        ]
        return
    if plan == "pr":
        packages = {"desktop": "apps/metheus", "release": "tools/release"}
        for name, path in packages.items():
            if not (ROOT / path / "node_modules").is_dir():
                yield f"{name}-install", ["bun", f"--cwd={path}", "install", "--frozen-lockfile"]
        yield from tasks("test-rig-acl", "check-invariants", "check-rust")
        yield "test-workspace", ["cargo", "test", "--workspace", "--locked"]
        yield "generated-diff", [
            "git", "diff", "--exit-code", "HEAD", "--", "apps/metheus/src/lib/generated",
            "apps/metheus/tests/helpers/conversation-snapshot-wire.ts",
        ]
        yield from tasks("test-daemon-recovery", "eval-check")
        yield "build-eval-daemon", ["cargo", "build", "--locked", "-p", "metheus-agent-daemon"]
        yield "eval-offline", [sys.executable, "-B", "tools/product-eval/suite.py", "--require-clean"]
        for name, path in packages.items():
            yield f"{name}-typecheck", ["bun", f"--cwd={path}", "run", "typecheck"]
            yield f"{name}-tests", ["bun", "test", f"--cwd={path}"]
        return
    yield "format", ["cargo", "fmt", "--all", "--", "--check"]
    yield "diff", ["git", "diff", "--check", "HEAD"]
    yield from tasks(
        "check-invariants", "test-rig-acl", "test-daemon-fast", "test-daemon-unit",
        "test-daemon-default", "test-daemon-recovery", "check-daemon-clippy",
    )
    yield "docs", [
        "cargo", "doc", "--locked", "--no-deps",
        "-p", "metheus-agent", "-p", "metheus-agent-daemon", "-p", "metheus-daemon-core",
    ]


def test_counts(lines, name):
    if name == "eval-check":
        total = skipped = failed = 0
        success = False
        for line in lines:
            if match := re.match(r"Ran (\d+) tests? in ", line):
                total = int(match[1])
                success = False
            elif line.startswith(("OK", "FAILED")):
                success = line.startswith("OK")
                counts = dict(re.findall(r"(\w+)=(\d+)", line))
                skipped = int(counts.get("skipped", 0))
                failed = int(counts.get("errors", 0)) + int(counts.get("failures", 0))
        result = {"passed": max(0, total - skipped - failed), "failed": failed, "skipped": skipped}
        if not success:
            result["reason"] = "Missing successful unittest result"
        return result
    if name.endswith("-tests"):
        counts = {"passed": 0, "failed": 0, "skipped": 0}
        for line in lines:
            if match := BUN_RESULT.match(line):
                key = {"pass": "passed", "fail": "failed", "skip": "skipped"}[match[2]]
                counts[key] += int(match[1])
        return counts

    # A launcher test can print a nested libtest summary. Only the last result
    # per Cargo binary or doctest suite belongs to the outer test harness.
    suites = {}
    header = None
    missing = set(TARGETS) if name == "test-execution-targets" else set()
    for number, line in enumerate(lines, 1):
        if line.startswith(("     Running ", "   Doc-tests ")):
            header = number
        elif match := RESULT.match(line):
            suites[header or number] = match.groups()
        elif missing and line.startswith("test ") and line.rstrip().endswith(" ... ok"):
            missing = {group for group in missing if group not in line}
    counts = {"passed": 0, "failed": 0, "ignored": 0}
    for result in suites.values():
        for key, value in zip(counts, result):
            counts[key] += int(value)
    if missing:
        counts["reason"] = "No passing tests for " + ", ".join(sorted(missing))
    return counts


def log_counts(log, name):
    with log.open(encoding="utf-8", errors="replace") as lines:
        result = test_counts(lines, name)
    if name == "eval-check":
        result["log_sha256"] = hashlib.sha256(log.read_bytes()).hexdigest()
    return result


def offline_result(report, log):
    # Keep verification of the suite and its evidence with the offline runner.
    sys.path.insert(0, str(ROOT / "tools/product-eval"))
    try:
        import suite
        summary = json.loads(report.read_bytes())
        keys = ("planned", "observed", "covered", "criteria", "expected_checks", "checks", "failed_checks",
                "complete", "failed", "live",
                "revision", "baseline", "issue")
        result = {"report": str(report), "sha256": suite.file_digest(report), "log_sha256": suite.file_digest(log),
                  **{key: summary[key] for key in keys}}
        if not suite.verified(report.parent, summary):
            result.update(status="failed", reason="Incomplete, failed or stale offline evidence")
        return result
    finally:
        sys.path.pop(0)


def run_check(name, command, directory):
    if name == "test-daemon-recovery" and os.name != "posix":
        return {"status": "skipped", "reason": "Unix-only backup fixture"}
    log = directory / f"{name}.log"
    env = dict(os.environ, CARGO_TERM_COLOR="never", NO_COLOR="1")
    if name == "eval-offline":
        out = Path(tempfile.gettempdir()) / f"metheus-offline-{uuid4().hex}"
        command = [*command, "--out", str(out)]
    if name == "docs":
        env["RUSTDOCFLAGS"] = "-D warnings"
    if name == "test-workspace":
        # The workspace already includes both snapshot generators.
        env.update(UPDATE_TAURI_BINDINGS="1", UPDATE_DAEMON_API="1")
    with log.open("w", encoding="utf-8") as output:
        try:
            code = subprocess.run(
                command, cwd=ROOT, env=env, stdout=output, stderr=subprocess.STDOUT,
            ).returncode
        except OSError as error:
            print(error, file=output)
            code = 1
    result = {"status": "failed" if code else "passed", "exit_code": code, "log": log.name}
    if name == "eval-offline":
        try:
            result.update(offline_result(out / "summary.json", log))
        except (OSError, ValueError, KeyError, TypeError, subprocess.CalledProcessError):
            result.update(status="failed", reason="Missing or invalid offline evidence")
    if (name.startswith("test-daemon-") or name.endswith("-tests")
            or name in {"test-workspace", "test-execution-targets", "eval-check"}):
        result.update(log_counts(log, name))
        if not result["passed"]:
            result.setdefault("reason", "No passing tests found in the log")
        if result.get("reason") or result["failed"]:
            result["status"] = "failed"
    return result


def checkout():
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    dirty = bool(subprocess.check_output(["git", "status", "--porcelain"], cwd=ROOT))
    return revision, dirty


def resume_checks(report, revision, dirty):
    previous = json.loads(report.read_text(encoding="utf-8"))
    if (dirty or previous.get("plan") != "pr" or previous.get("status") not in {"passed", "failed"}
            or previous.get("revision") != revision or previous.get("end_revision") != revision
            or previous.get("dirty") is not False or previous.get("end_dirty") is not False):
        raise ValueError("Resume requires a completed PR run on the same clean commit")
    passed = {}
    for name, result in previous["checks"].items():
        if result["status"] == "passed" and not name.endswith("-install"):
            log = report.parent / result["log"]
            if not log.is_file():
                continue
            if name == "eval-check":
                counts = log_counts(log, name)
                if (result.get("exit_code") != 0 or counts.get("reason") or not counts["passed"] or counts["failed"]
                        or any(result.get(key) != value for key, value in counts.items())):
                    continue
            if name == "eval-offline":
                try:
                    proof = offline_result(Path(result["report"]), log)
                except (OSError, ValueError, KeyError, TypeError, subprocess.CalledProcessError):
                    continue
                if (result.get("exit_code") != 0 or proof["revision"] != revision
                        or any(result.get(k) != v for k, v in proof.items())):
                    continue
            passed[name] = dict(result, log=str(log), reused=True)
    if "eval-offline" not in passed:
        passed.pop("build-eval-daemon", None)
    return passed


def verify(directory, revision, dirty, plan="daemon", passed=None):
    summary = {"plan": plan, "revision": revision, "dirty": dirty, "status": "running", "checks": {}}
    report = directory / "summary.json"
    print(f"Verification report: {report}", flush=True)
    for name, command in checks(plan):
        result = (passed or {}).get(name)
        if result is None:
            print(f"Running {name}", flush=True)
            result = run_check(name, command, directory)
        summary["checks"][name] = result
        print(name, json.dumps(result), flush=True)
        if result["status"] == "failed":
            summary["status"] = "failed"
            with (directory / result["log"]).open(encoding="utf-8", errors="replace") as log:
                sys.stderr.writelines(deque(log, maxlen=25))
            break
        report.write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    else:
        summary["status"] = "passed"
    end_revision, end_dirty = checkout()
    summary.update(end_revision=end_revision, end_dirty=end_dirty)
    if (revision, dirty) != (end_revision, end_dirty) and summary["status"] == "passed":
        summary["status"] = "stale"
        print("Checkout changed during verification", file=sys.stderr)
    report.write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    return int(summary["status"] != "passed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("plan", choices=("daemon", "pr", "targets"), nargs="?", default="daemon")
    parser.add_argument("--resume", action="store_true", help="Reuse passing PR stages on the same clean commit")
    args = parser.parse_args()
    revision, dirty = checkout()
    root = ROOT / "target" / f"verify-{args.plan}" / revision
    passed = {}
    if args.resume:
        report = max(root.glob("*/summary.json"), default=None)
        if args.plan != "pr" or report is None:
            parser.error("No PR verification to resume for this commit")
        try:
            passed = resume_checks(report, revision, dirty)
        except (OSError, ValueError) as error:
            parser.error(str(error))
    root.mkdir(parents=True, exist_ok=True)
    prefix = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%S.%fZ-")
    directory = Path(tempfile.mkdtemp(prefix=prefix, dir=root))
    return verify(directory, revision, dirty, args.plan, passed)


if __name__ == "__main__":
    sys.exit(main())
