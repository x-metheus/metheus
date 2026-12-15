"""Repeat a test in fresh processes, keeping every attempt under target/test-stress."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time

from verify import RESULT


ENVIRONMENT = ("RUST_BACKTRACE", "RUST_TEST_THREADS", "RUST_TEST_NOCAPTURE", "CARGO_BUILD_JOBS", "CI")


def private_log(path):
    return open(path, "x", encoding="utf-8", opener=lambda name, flags: os.open(name, flags, 0o600))


def cargo_test(args, env, directory):
    command = ["cargo", "test", "--locked", "--no-run", "--message-format=json-render-diagnostics",
               "-p", args.package]
    if args.lib:
        command.append("--lib")
    elif args.test:
        command.extend(["--test", args.test])
    else:
        command.extend(["--bin", args.bin])
    if args.features:
        command.extend(["--features", args.features])
    if args.no_default_features:
        command.append("--no-default-features")
    log = directory / "build.log"
    with private_log(log) as output:
        subprocess.run(command, env=env, stdout=output, stderr=subprocess.STDOUT, check=True)
    artifacts = []
    with log.open(encoding="utf-8", errors="replace") as output:
        for line in output:
            if line.startswith("{"):
                message = json.loads(line)
                if (message.get("reason") == "compiler-artifact" and message.get("executable")
                        and message["profile"]["test"]):
                    artifacts.append(message)
    if len(artifacts) != 1:
        raise ValueError("expected one Cargo test executable")
    artifact = artifacts[0]
    argv = [artifact["executable"], "--exact", args.exact, "--color", "never"]
    if args.ignored:
        argv.append("--ignored")
    return argv, Path(artifact["manifest_path"]).parent


def attempt(command, env, log, cwd, exact):
    start = time.monotonic()
    result = {"log": log.name, "exit_code": None, "status": "failed"}
    with private_log(log) as output:
        try:
            executable = shutil.which(command[0])
            if not executable:
                raise FileNotFoundError(f"Executable not found: {command[0]}")
            with open(executable, "rb") as binary:
                result["sha256"] = hashlib.file_digest(binary, "sha256").hexdigest()
            result["executable"] = executable
            result["exit_code"] = subprocess.run(
                [executable, *command[1:]], cwd=cwd, env=env, stdout=output, stderr=subprocess.STDOUT,
            ).returncode
            if result["exit_code"] == 0:
                result["status"] = "passed"
        except OSError as error:
            print(error, file=output)
    if exact and result["exit_code"] == 0:
        with log.open(encoding="utf-8", errors="replace") as output:
            counts = [match.groups() for line in output if (match := RESULT.match(line))]
        if counts != [("1", "0", "0")]:
            result.update(status="failed", reason="expected one passing test")
    result["seconds"] = round(time.monotonic() - start, 6)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repeat", required=True, type=int)
    parser.add_argument("-p", "--package")
    target = parser.add_mutually_exclusive_group()
    target.add_argument("--lib", action="store_true")
    target.add_argument("--bin")
    target.add_argument("--test")
    parser.add_argument("--features")
    parser.add_argument("--no-default-features", action="store_true")
    parser.add_argument("--exact", metavar="TEST_NAME")
    parser.add_argument("--ignored", action="store_true")
    parser.add_argument("command", nargs=argparse.REMAINDER, metavar="-- COMMAND ...")
    args = parser.parse_args()
    if args.repeat < 1:
        parser.error("--repeat must be positive")
    if args.command:
        if len(args.command) < 2 or args.command[0] != "--":
            parser.error("expected -- COMMAND ...")
        if any((args.exact, args.package, args.lib, args.bin, args.test, args.features,
                args.no_default_features, args.ignored)):
            parser.error("cannot combine Cargo options with an explicit command")
    elif not (args.package and args.exact and (args.lib or args.bin or args.test)):
        parser.error("provide -p PACKAGE (--lib | --bin BIN | --test TARGET) --exact NAME or -- COMMAND ...")
    root = Path.cwd() / "target/test-stress"
    root.mkdir(parents=True, exist_ok=True)
    directory = Path(tempfile.mkdtemp(dir=root))
    print(directory / "summary.json", flush=True)
    env = os.environ.copy()
    if env.get("RUST_BACKTRACE") != "full":
        env["RUST_BACKTRACE"] = "1"
    report = {"environment": {k: env[k] for k in ENVIRONMENT if k in env}, "runs": []}
    try:
        command, cwd = cargo_test(args, env, directory) if args.exact else (args.command[1:], Path.cwd())
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        report["error"] = f"{error} (see build.log)"
        print(report["error"])
    else:
        report.update(command=command, cwd=str(cwd))
        for index in range(1, args.repeat + 1):
            run = attempt(command, env, directory / f"run-{index}.log", cwd, args.exact)
            report["runs"].append(run)
            print(f"{index}/{args.repeat} {run['status']} ({run['seconds']:.3f}s) {run['log']}",
                  run.get("reason", ""), flush=True)
    failed = "error" in report or any(run["status"] == "failed" for run in report["runs"])
    report["status"] = "failed" if failed else "passed"
    with private_log(directory / "summary.json") as summary:
        json.dump(report, summary, indent=2)
    return int(failed)


if __name__ == "__main__":
    raise SystemExit(main())
