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

import preflight
import target_lock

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
        # Cargo can exclude a package, but not a single integration target.
        executor = "metheus-bot-screen-executor"
        yield "test-workspace", (
            ["cargo", "test", "--workspace", "--locked", "--exclude", executor],
            ["cargo", "test", "--locked", "-p", executor, "--bins"],
        )
        yield "generated-diff", [
            "git", "diff", "--exit-code", "HEAD", "--", "apps/metheus/src/lib/generated",
            "apps/metheus/tests/helpers/conversation-snapshot-wire.ts",
        ]
        yield "test-bot-screen-graphical", [
            "cargo", "test", "--locked", "-p", executor, "--test", "graphical", "--", "--test-threads=1",
        ]
        yield from tasks("test-daemon-recovery")
        yield "build-eval-daemon", ["cargo", "build", "--locked", "-p", "metheus-agent-daemon",
                                    "--message-format=json-render-diagnostics"]
        yield from tasks('eval-check')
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


def counts_tests(name):
    return (name.startswith("test-daemon-") or name.endswith("-tests")
            or name in {"test-workspace", "test-bot-screen-graphical", "test-execution-targets", "eval-check"})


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


def daemon_artifact(log):
    """Resolve the actual Cargo binary, including nondefault target directories."""
    paths = []
    with log.open(encoding="utf-8", errors="replace") as stream:
        for line in stream:
            if not line.startswith("{"):
                continue
            message = json.loads(line)
            if (message.get("reason") == "compiler-artifact" and message["target"]["kind"] == ["bin"]
                    and message["target"]["name"] == "metheus-agent-daemon" and message["executable"]):
                paths.append(Path(message["executable"]).resolve(strict=True))
    binary, = paths
    with binary.open("rb") as stream:
        return {"path": str(binary), "sha256": hashlib.file_digest(stream, "sha256").hexdigest()}


def offline_problems(summary):
    """Report failed rules without dumping requests, observations or full trial bundles into CI."""
    problems = {}
    keys = ("statuses", "verdicts", "failures", "violations", "missing_checks", "extra_checks", "unavailable")
    for group in ("cases", "historical", "delegation", "collaboration"):
        rows = summary.get(group, {})
        if not isinstance(rows, dict):
            raise ValueError("invalid offline group")
        for name, row in rows.items():
            if not isinstance(row, dict):
                raise ValueError("invalid offline case")
            if group == "delegation":
                if row.get("matched"):
                    continue  # Matched negative controls intentionally contain failed checks.
                name = f"cross.delegation.{name}"
            elif row.get("complete") and not row.get("failed"):
                continue
            elif group == "collaboration":
                name = f"cross.collaboration.{name}"
            problems[name] = {key: row[key] for key in keys if row.get(key)}
    return problems


def offline_diagnostic(result):
    # The raw log ends in the entire suite JSON, which can bury the first failure.
    keys = ("status", "reason", "exit_code", "covered", "checks", "failed_checks", "problems")
    return json.dumps({k: result[k] for k in keys if k in result})


def offline_result(report, log, artifact):
    # Keep verification of the suite and its evidence with the offline runner.
    sys.path.insert(0, str(ROOT / "tools/product-eval"))
    try:
        import suite
        summary = json.loads(report.read_bytes())
        keys = ("planned", "observed", "covered", "criteria", "expected_checks", "checks", "failed_checks",
                "complete", "failed", "live", "merge_blocked", "owner_disposition", "historical",
                "revision", "baseline", "issue")
        result = {"report": str(report), "sha256": suite.file_digest(report), "log_sha256": suite.file_digest(log),
                  "artifact": artifact,
                  **{key: summary[key] for key in keys}}
        if suite.file_digest(Path(artifact["path"])) != artifact["sha256"]:
            reason = "Daemon digest mismatch"
        else:
            reason = suite.verification_failure(report.parent, summary, daemon=artifact["sha256"])
        if reason is not None:
            result.update(status="failed", reason=f"Offline evidence rejected ({reason})",
                          problems=offline_problems(summary))
        return result
    finally:
        sys.path.pop(0)


def run_check(name, command, directory, *, artifact=None, evidence_dir=None):
    if name == "test-daemon-recovery" and os.name != "posix":
        return {"status": "skipped", "reason": "Unix-only backup fixture"}
    log = directory / f"{name}.log"
    env = dict(os.environ, CARGO_TERM_COLOR="never", NO_COLOR="1")
    if name in ("eval-check", "eval-offline", "build-eval-daemon"):
        env.pop("METHEUS_EVAL_DAEMON", None)
    if name == 'eval-check' and artifact:
        env['METHEUS_EVAL_DAEMON'] = artifact['path']
    if name == "eval-offline":
        if not artifact:
            log.write_text("Missing Cargo Daemon artifact\n")
            return {"status": "failed", "log": log.name, "reason": "Missing Cargo Daemon artifact"}
        out = (evidence_dir or Path(tempfile.gettempdir())) / f"metheus-offline-{uuid4().hex}"
        command = [*command, "--daemon", artifact["path"], "--daemon-sha256", artifact["sha256"], "--out", str(out)]
    if name == "docs":
        env["RUSTDOCFLAGS"] = "-D warnings"
    if name == "test-workspace":
        # The workspace already includes both snapshot generators.
        env.update(UPDATE_TAURI_BINDINGS="1", UPDATE_DAEMON_API="1")
    commands = command if isinstance(command, tuple) else (command,)
    with log.open("w", encoding="utf-8") as output:
        try:
            for step in commands:
                code = subprocess.run(
                    step, cwd=ROOT, env=env, stdout=output, stderr=subprocess.STDOUT,
                ).returncode
                if code:
                    break
        except OSError as error:
            print(error, file=output)
            code = 1
    result = {"status": "failed" if code else "passed", "exit_code": code, "log": log.name}
    if name == 'eval-check' and artifact:
        result['artifact'] = artifact
        try:
            with Path(artifact['path']).open('rb') as binary:
                if hashlib.file_digest(binary, 'sha256').hexdigest() != artifact['sha256']:
                    result.update(status='failed', reason='Daemon changed during evaluation')
        except OSError:
            result.update(status='failed', reason='Missing evaluation Daemon')
    if name == "build-eval-daemon" and not code:
        try:
            result.update(artifact=daemon_artifact(log), log_sha256=hashlib.sha256(log.read_bytes()).hexdigest())
        except (OSError, ValueError, KeyError, TypeError):
            result.update(status="failed", reason="Missing or ambiguous Cargo Daemon artifact")
    if name == "eval-offline":
        report = out / "summary.json"
        try:
            result.update(offline_result(report, log, artifact))
        except (OSError, ValueError, KeyError, TypeError, AttributeError, IndexError, subprocess.CalledProcessError):
            reason = "Invalid offline report or evidence" if report.is_file() else "Missing offline report evidence"
            result.update(status="failed", reason=reason)
        if code:
            result.setdefault("reason", "Offline runner exited unsuccessfully")
    if counts_tests(name):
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


def required_stages(plan):
    return {name for name, _ in checks(plan) if not name.endswith('-install')}


def latest_report(plan, revision):
    return max((ROOT / 'target' / f'verify-{plan}' / revision).glob('*/summary.json'), default=None)


def resume_checks(report, revision, dirty):
    previous = json.loads(report.read_text(encoding="utf-8"))
    if (dirty or previous.get("plan") != "pr" or previous.get("status") not in {"passed", "failed", "incomplete"}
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
                if result.get('artifact') != passed.get('build-eval-daemon', {}).get('artifact'):
                    continue
                counts = log_counts(log, name)
                if (result.get("exit_code") != 0 or counts.get("reason") or not counts["passed"] or counts["failed"]
                        or any(result.get(key) != value for key, value in counts.items())):
                    continue
            if name == "build-eval-daemon":
                try:
                    if (result.get("exit_code") != 0 or result.get("artifact") != daemon_artifact(log)
                            or result.get("log_sha256") != hashlib.sha256(log.read_bytes()).hexdigest()):
                        continue
                except (OSError, ValueError, KeyError, TypeError):
                    continue
            if name == "eval-offline":
                try:
                    proof = offline_result(Path(result["report"]), log, passed["build-eval-daemon"]["artifact"])
                except (OSError, ValueError, KeyError, TypeError, subprocess.CalledProcessError):
                    continue
                if (result.get("exit_code") != 0 or proof["revision"] != revision
                        or any(result.get(k) != v for k, v in proof.items())):
                    continue
            passed[name] = dict(result, log=str(log), reused=True)
    if 'eval-offline' not in passed and not previous.get('preflight', {}).get('unavailable', {}).get('eval-offline'):
        passed.pop('build-eval-daemon', None)
        if 'build-eval-daemon' in previous['checks']:
            passed.pop('eval-check', None)
    return passed


def save_report(report, summary):
    # Readers may inspect progress while a stage is running.
    temporary = report.with_suffix('.tmp')
    temporary.write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    temporary.replace(report)


PR_CI = {
    "test-daemon-recovery": "rust-daemon",
    "test-bot-screen-graphical": "bot-screen-executor",
    "build-eval-daemon": "eval-offline",
    "eval-check": "eval-offline",
    "eval-offline": "eval-offline",
}


PR_DEPENDENCIES = {
    "generated-diff": "test-workspace", "eval-offline": "build-eval-daemon", "eval-check": "build-eval-daemon",
    **{f"{package}-{step}": f"{package}-install" for package in ("desktop", "release")
       for step in ("typecheck", "tests")},
}


def verify(directory, revision, dirty, plan="daemon", passed=None, *, evidence_dir=None, host=None):
    # A per-run advisory lock distinguishes a live report from a killed verifier,
    # even after its PID is recycled. It never contends with the Cargo lock.
    with (directory / 'running.lock').open('w+b') as marker:
        target_lock.acquire(marker)
        return run_plan(directory, revision, dirty, plan, passed, evidence_dir, host)


def run_plan(directory, revision, dirty, plan, passed, evidence_dir, host):
    commands = list(checks(plan))
    results = {}
    summary = {"plan": plan, "revision": revision, "dirty": dirty, "status": "running", "checks": results,
               "stages": [name for name, _ in commands], "pid": os.getpid()}
    unavailable = {}
    if host is not None:
        summary["preflight"] = host
        unavailable = dict(host["unavailable"])
        if 'eval-check' in unavailable and 'eval-offline' in unavailable:
            unavailable['build-eval-daemon'] = unavailable['eval-check']
    if plan == 'pr' and os.name != 'posix':
        unavailable['test-daemon-recovery'] = 'Unix-only backup fixture'
    report = directory / "summary.json"
    print(f"Verification report: {report}", flush=True)
    for name, command in commands:
        summary["current"] = name
        save_report(report, summary)
        dependency = PR_DEPENDENCIES.get(name)
        if name in unavailable:
            result = {'status': 'unavailable', 'reason': unavailable[name], 'ci': PR_CI[name]}
        elif plan == "pr" and dependency in results and results[dependency]["status"] != "passed":
            result = {"status": "blocked", "reason": f"Requires {dependency}"}
        elif passed and name in passed:
            result = passed[name]
        else:
            print(f"Running {name}", flush=True)
            if name in ('eval-offline', 'eval-check'):
                artifact = results.get('build-eval-daemon', {}).get('artifact')
                if name == 'eval-check' and host is not None and 'eval-offline' not in unavailable:
                    command = [sys.executable, '-B', 'tools/verify-daemon/eval_check.py']
                result = run_check(name, command, directory, artifact=artifact, evidence_dir=evidence_dir)
            else:
                result = run_check(name, command, directory)
        results[name] = result
        if result["status"] == "failed":
            if name == "eval-offline":
                print(name, offline_diagnostic(result), file=sys.stderr, flush=True)
            else:
                print(name, json.dumps(result), flush=True)
                with (directory / result["log"]).open(encoding="utf-8", errors="replace") as log:
                    sys.stderr.writelines(deque(log, maxlen=25))
            if plan != "pr":
                break
        else:
            print(name, json.dumps(result), flush=True)
    summary.pop("current", None)
    states = {result["status"] for result in results.values()}
    end_revision, end_dirty = checkout()
    summary.update(end_revision=end_revision, end_dirty=end_dirty)
    if "failed" in states:
        summary["status"] = "failed"
    elif (revision, dirty) != (end_revision, end_dirty):
        summary["status"] = "stale"
        print("Checkout changed during verification", file=sys.stderr)
    elif states - ({'passed'} if plan == 'pr' else {'passed', 'skipped'}):
        summary["status"] = "incomplete"
    else:
        summary["status"] = "passed"
    save_report(report, summary)
    return {"passed": 0, "incomplete": 2}.get(summary["status"], 1)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("plan", choices=("daemon", "pr", "targets"), nargs="?", default="daemon")
    parser.add_argument("--resume", action="store_true", help="Reuse passing PR stages on the same clean commit")
    parser.add_argument("--evidence-dir", type=Path, help="Retain both offline populations outside the checkout")
    parser.add_argument("--with-studies", action="store_true", help="Also run explicit synthetic study acceptance")
    args = parser.parse_args()
    if args.with_studies and not args.evidence_dir:
        parser.error("--with-studies requires --evidence-dir")
    if args.evidence_dir and (args.plan != "pr" or args.resume):
        parser.error("--evidence-dir requires a fresh PR run")
    args.host = preflight.probe() if args.plan == "pr" else None
    if args.host:
        print("Preflight", json.dumps(args.host), flush=True)
        if args.host["errors"]:
            return 1
        if args.host["unavailable"] and args.evidence_dir:
            parser.error("A full evidence archive requires a host supporting all PR stages")
    with target_lock.hold(f"verify-{args.plan}"):
        return execute(parser, args)


def execute(parser, args):
    revision, dirty = checkout()
    root = ROOT / "target" / f"verify-{args.plan}" / revision
    passed = {}
    if args.resume:
        report = latest_report(args.plan, revision)
        if args.plan != "pr" or report is None:
            parser.error("No PR verification to resume for this commit")
        try:
            passed = resume_checks(report, revision, dirty)
            if json.loads(report.read_text(encoding="utf-8")).get("preflight") != args.host:
                parser.error("Verification environment changed. Run without --resume.")
        except (OSError, ValueError) as error:
            parser.error(str(error))
    if args.evidence_dir:
        import proof
        if dirty:
            parser.error("Archiving requires a clean checkout")
        args.evidence_dir = args.evidence_dir.absolute()
        try:
            proof.create(args.evidence_dir)
        except (OSError, ValueError) as error:
            parser.error(str(error))
    root.mkdir(parents=True, exist_ok=True)
    prefix = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%S.%fZ-")
    directory = Path(tempfile.mkdtemp(prefix=prefix, dir=root))
    code = verify(directory, revision, dirty, args.plan, passed, evidence_dir=args.evidence_dir, host=args.host)
    if args.evidence_dir:
        return proof.finish(args.evidence_dir, directory, code, args.with_studies)
    return code


if __name__ == "__main__":
    sys.exit(main())
