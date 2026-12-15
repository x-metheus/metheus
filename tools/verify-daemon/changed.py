"""Run focused local checks for a Git diff, including untracked files."""

import argparse
import os
from pathlib import Path
import posixpath
import re
import shlex
import subprocess
import sys
import tomllib


DESKTOP = "apps/metheus"
GENERATED = (f"{DESKTOP}/src/lib/generated", f"{DESKTOP}/tests/helpers/conversation-snapshot-wire.ts")
CONTRACTS = (*GENERATED, "crates/protocol/src/", "apps/agent-daemon/src/bindings_tests.rs",
             f"{DESKTOP}/src-tauri/src/bootstrap_tests.rs")
IMPORT = re.compile(r'''["']((?:\.\.?/|@/)[^"'\n]+)["']''')


def changes(base):
    ancestor = subprocess.check_output(["git", "merge-base", "--", base, "HEAD"], text=True).strip()
    diff = ["git", "diff", "--name-only", "--no-renames", "-z"]
    paths = set()
    for command in [diff + [ancestor, "HEAD", "--"], diff + ["--cached", "HEAD", "--"], diff + ["--"],
                    ["git", "ls-files", "-z", "--others", "--exclude-standard"]]:
        paths.update(os.fsdecode(path) for path in subprocess.check_output(command).split(b"\0") if path)
    return paths


def related_tests(package, paths, folder="tests"):
    # Match direct module specifiers, including deleted files no longer on disk.
    modules = set(paths)
    for path in paths:
        stem, extension = posixpath.splitext(path)
        if extension in ('.ts', '.tsx'):
            modules.update((stem, stem + '.js'))
            if posixpath.basename(stem) == 'index':
                modules.add(posixpath.dirname(stem))
    for test in sorted(Path(package, folder).rglob("*.test.ts*")):
        if test.suffix not in (".ts", ".tsx") or not test.is_file():
            continue
        imports = IMPORT.findall(test.read_text(encoding="utf-8"))
        sources = {posixpath.normpath(f"{test.parent.as_posix()}/{name}") if name.startswith(".")
                   else f"{package}/src/{name[2:]}" for name in imports}
        if test.as_posix() in paths or sources & modules:
            yield "./" + test.relative_to(package).as_posix()


def rust_checks(paths):
    if paths & {"Cargo.toml", "Cargo.lock", "rust-toolchain.toml"}:
        yield ["cargo", "check", "--locked", "--workspace"]
    if not any(path.startswith(("crates/", "apps/agent-daemon/", "apps/bot-screen-executor/",
                                "apps/metheus/src-tauri/")) for path in paths):
        return
    with open("Cargo.toml", "rb") as manifest:
        members = tomllib.load(manifest)["workspace"]["members"]
    for member in members:
        files = [path[len(member) + 1:] for path in paths if path.startswith(member + "/")]
        if not files:
            continue
        with Path(member, "Cargo.toml").open("rb") as manifest:
            package = tomllib.load(manifest)["package"]["name"]
        command = ["cargo", "test", "--locked", "-p", package]
        if any(not path.startswith("tests/") for path in files):
            command.append("--lib" if Path(member, "src/lib.rs").exists() else "--bins")
        suites = {path.split("/")[1].removesuffix(".rs") for path in files if path.startswith("tests/")}
        if any(not Path(member, "tests", suite + ".rs").exists() for suite in suites):
            # Shared fixtures can affect any integration test in this package.
            command.append("--tests")
        else:
            for suite in sorted(suites):
                command.extend(["--test", suite])
        if member == "crates/daemon-core" and "takeover" in suites:
            command.extend(["--features", "test-util"])
        yield command


def checks(paths):
    if not paths:
        return
    yield [sys.executable, "-B", "tools/repo-invariants/check.py", "--group", "static"]
    if any(path.startswith("tools/product-eval/") for path in paths):
        yield ["mise", "run", "eval-check"]
    ci = "mise.toml" in paths or any(path.startswith(".github/workflows/") for path in paths)
    for tool in ("memory-eval", "reply-baseline", "verify-daemon", "agent-workflow"):
        if (tool == "verify-daemon" and ci) or any(path.startswith(f"tools/{tool}/") for path in paths):
            yield [sys.executable, "-B", "-m", "unittest", "discover", "-s", "tools/" + tool]
    rust = list(rust_checks(paths))
    yield from rust
    if any(path.startswith(CONTRACTS) for path in paths):
        for package, test in (("metheus", "tauri_bindings_match_the_checked_in_typescript"),
                              ("metheus-agent-daemon", "daemon_api")):
            if not any(package in cmd and ("--bins" in cmd or "--tests" in cmd) for cmd in rust):
                yield ["cargo", "test", "--locked", "-p", package, "--bins", test]
        yield ["git", "diff", "--exit-code", "HEAD", "--", *GENERATED]
    avatar = any(path.startswith(("packages/avatar/", "apps/metheus-avatars/")) for path in paths)
    if avatar:
        yield ["bun", "--cwd=packages/avatar", "run", "build"]
        tests = list(related_tests("packages/avatar", paths, "test"))
        if tests:
            yield ["bun", "test", "--cwd=packages/avatar", *tests, "--timeout", "30000"]
    playground = "apps/avatar-playground/"
    if any(path.startswith(playground) for path in paths):
        # Playwright builds the playground before launching its test server.
        specs = sorted(path.removeprefix(playground) for path in paths
                       if path.startswith(playground) and path.endswith(".spec.ts") and Path(path).is_file())
        yield ["bun", "--cwd=apps/avatar-playground", "run", *(["test", *specs] if specs else ["build"])]
    for package in (DESKTOP, "tools/release"):
        if (avatar and package == DESKTOP) or any(
                path.startswith(f"{package}/") and not path.startswith(f"{DESKTOP}/src-tauri/") for path in paths):
            yield ["bun", f"--cwd={package}", "run", "typecheck"]
            tests = list(related_tests(package, paths))
            if tests:
                yield ["bun", "test", f"--cwd={package}", *tests]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", default="HEAD", help="compare from merge base with HEAD (default HEAD)")
    parser.add_argument("--dry-run", action="store_true", help="only print the selected commands")
    args = parser.parse_args()
    env = os.environ.copy()
    env.pop("UPDATE_TAURI_BINDINGS", None)
    env.pop("UPDATE_DAEMON_API", None)
    try:
        for command in checks(changes(args.base)):
            print(shlex.join(command), flush=True)
            if not args.dry_run:
                subprocess.run(command, env=env, check=True)
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        print(error, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
