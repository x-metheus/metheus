"""Report verification prerequisites without installing tools or running a trial."""

import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile


# Exercise the JSON operators and ordered aggregate from v12_bot_card_revisions.sql.
SCHEMA_QUERY = """
SELECT json_group_array(json_object('id', value ->> 'id') ORDER BY rowid)
FROM json_each('[{"id":1}]')
"""
BWRAP = "/usr/bin/bwrap"
PYTHON = "/usr/bin/python3"
CA = "/etc/ssl/certs/ca-certificates.crt"
CHROMIUM = "/usr/lib/chromium/chromium"
CHROMIUM_POLICY = Path("/etc/chromium/policies/managed/metheus.json")
SQLITE_REQUIREMENT = "SQLite 3.44+ with JSON and aggregate ORDER BY support"


def _runtime():
    info = {"python": ".".join(map(str, sys.version_info[:3])), "python_supported": sys.version_info >= (3, 11),
            "sqlite": None, "sqlite_grammar": False}
    try:
        import sqlite3
    except ImportError:
        return info
    info["sqlite"] = sqlite3.sqlite_version
    try:
        with closing(sqlite3.connect(":memory:")) as db:
            db.execute(SCHEMA_QUERY).fetchone()
    except sqlite3.Error:
        return info
    info["sqlite_grammar"] = True
    return info


def _network():
    return os.readlink("/proc/self/ns/net")


def _worker():
    info = _runtime()
    info["private_loopback"] = _network() != sys.argv[1] and socket.if_nameindex() == [(1, "lo")]
    print(json.dumps(info))


def _confined(info):
    if sys.platform != "linux":
        return "Run the full offline suite on Linux with bubblewrap and private namespaces."
    for path in (BWRAP, PYTHON):
        if not os.access(path, os.X_OK):
            return f"Provide an executable {path} on the Linux verification host."
    if not os.access(CA, os.R_OK) or not Path(CA).is_file():
        return f"Provide a readable system CA bundle at {CA}."

    # Mirror product-eval/confined.py. Only the probe and system runtime are mounted.
    command = [BWRAP, "--unshare-all", "--die-with-parent", "--new-session",
               "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp", "--chdir", "/tmp"]
    try:
        for path in ("/lib", "/lib64", "/usr/lib", "/usr/lib64", CA):
            if Path(path).exists():
                command.extend(["--ro-bind", path, path])
        command.extend(["--ro-bind", str(Path(__file__).resolve()), "/tmp/preflight.py",
                        "--ro-bind", PYTHON, "/python", "/python", "-B", "-S", "-c",
                        "import preflight; preflight._worker()", _network()])
        result = subprocess.run(command, env={"HOME": "/tmp", "PATH": "/usr/bin", "LANG": "C.UTF-8"},
                                stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                timeout=10, check=True)
        system = json.loads(result.stdout)
    except subprocess.TimeoutExpired:
        return f"{BWRAP} probe timed out. Check private namespace support on this Linux host."
    except (OSError, subprocess.CalledProcessError, ValueError):
        return f"Check {BWRAP} private namespace permissions and {PYTHON} in the sandbox."
    if not isinstance(system, dict) or system.get("private_loopback") is not True:
        return f"Use a host where {BWRAP} can create a private loopback network namespace."
    info["system"] = system
    if system.get("python_supported") is not True:
        return f"Provide Python 3.11+ at {PYTHON} for confined evaluations."
    if system.get("sqlite_grammar") is not True:
        return f"Use {PYTHON} linked to {SQLITE_REQUIREMENT}."
    return None


def _temp_directory():
    # tempfile.gettempdir() creates a file and can silently fall back to the checkout.
    for key in ("TMPDIR", "TEMP", "TMP"):
        if value := os.environ.get(key):
            return Path(value)
    if os.name == "nt":
        return Path(os.environ.get("SystemRoot", r"C:\Windows")) / "Temp"
    return Path("/tmp")


def _writable_directory(path, *, allow_creation=False):
    try:
        while allow_creation and path != path.parent and not path.exists() and not path.is_symlink():
            path = path.parent
        return path.is_dir() and os.access(path, os.W_OK | os.X_OK)
    except OSError:
        return False


def _sqlite_storage(directory):
    """Exercise file-backed WAL and lock handoff on the actual temporary filesystem."""
    import sqlite3
    try:
        with tempfile.TemporaryDirectory(dir=directory) as tmp:
            path = Path(tmp) / 'probe.db'
            with closing(sqlite3.connect(path, timeout=0.5)) as writer, closing(sqlite3.connect(path, timeout=0.5)) as reader:
                if writer.execute('PRAGMA journal_mode=WAL').fetchone() != ('wal',):
                    return False
                writer.execute('CREATE TABLE probe (id INTEGER)')
                writer.execute('INSERT INTO probe VALUES (1)')
                if reader.execute('SELECT * FROM probe').fetchall():
                    return False
                writer.commit()
                reader.execute('BEGIN IMMEDIATE')
                return reader.execute('SELECT * FROM probe').fetchall() == [(1,)]
    except (OSError, sqlite3.Error):
        return False


def _graphical():
    if sys.platform != "linux":
        return "The Bot Screen graphical tests require Linux."
    # The process-group fixture wraps openbox and execs its absolute path.
    tools = ("Xtigervnc", "openbox", "/usr/bin/openbox", "xdotool", "xdpyinfo", "xmessage", CHROMIUM)
    missing = [tool for tool in tools if not shutil.which(tool)]
    if missing:
        return "Missing graphical executables: " + ", ".join(missing)
    expected = Path(__file__).resolve().parents[2] / "apps/bot-screen-executor/chromium-policy.json"
    try:
        if json.loads(CHROMIUM_POLICY.read_bytes()) == json.loads(expected.read_bytes()):
            return None
    except (OSError, ValueError):
        pass
    return f"Provide {CHROMIUM_POLICY} matching {expected}."


def probe(*, eval_only=False):
    """Return common errors and the reasons individual verification stages cannot run."""
    info = {"platform": sys.platform, **_runtime()}
    errors = []
    unavailable = {}
    if not info["python_supported"]:
        errors.append(f"Run verification with Python 3.11+ (found {info['python']}).")
    # The isolated worker mounts this file alone and only runs _worker().
    import target_lock
    target = Path(__file__).resolve().parents[2] / "target"
    if not _writable_directory(target, allow_creation=True):
        errors.append(f"Make the checkout target directory writable or allow its creation at {target}.")
    try:
        cargo = target_lock.cargo_target()
        info['cargo_target'] = str(cargo)
        if cargo != target and not _writable_directory(cargo, allow_creation=True):
            errors.append(f'Choose a writable Cargo target directory (checked {cargo}).')
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError):
        errors.append('Cannot resolve the Cargo target. Check Cargo metadata and CARGO_TARGET_DIR.')
    temp = _temp_directory()
    info.update(executable=sys.executable, temp=str(temp), target=str(target))
    if not _writable_directory(temp):
        errors.append(f"Set TMPDIR to a writable temporary directory (checked {temp}).")
    elif info['sqlite_grammar'] and not _sqlite_storage(temp):
        reason = f"SQLite WAL or lock handoff failed in {temp}. Set TMPDIR to a local filesystem with SQLite locking."
        unavailable.update({'eval-check': reason, 'eval-offline': reason})
    if not info["sqlite_grammar"]:
        reason = f"Use a verification Python linked to {SQLITE_REQUIREMENT}."
        unavailable.update({"eval-check": reason, "eval-offline": reason})
    if reason := _confined(info):
        unavailable["eval-offline"] = reason
    if not eval_only and (reason := _graphical()):
        unavailable["test-bot-screen-graphical"] = reason
    return {"info": info, "errors": errors, "unavailable": unavailable}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--eval-only", action="store_true", help="Probe only evaluation prerequisites")
    report = probe(eval_only=parser.parse_args(argv).eval_only)
    print(json.dumps(report, indent=2, sort_keys=True))
    if report["errors"]:
        return 1
    return 2 if report["unavailable"] else 0


if __name__ == "__main__":
    sys.exit(main())
