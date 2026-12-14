"""Opt-in boundary for reviewed local Core executors. No Shell or external network."""

from importlib import import_module
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import threading

import catalog
from runner import Unavailable
from workload import HERE, MEMORY


SUPPORTED = {"controlled-mcp", "workspace"}
_active = frozenset()


def require(capability, record):
    """Fail closed if a shared fixture is called outside its declared worker."""
    if capability not in _active:
        record("process", "unavailable", capability=capability)
        raise Unavailable


def dispatch(capabilities, module, packet, daemon, record, trial):
    def refuse(reason):
        record("process", "unavailable", capability=reason)
        record("cleanup", "no_dispatch", verified=True)
        raise Unavailable

    if not capabilities or not SUPPORTED.issuperset(capabilities):
        refuse("unsupported")
    if sys.platform != "linux" or not os.access("/usr/bin/bwrap", os.X_OK):
        refuse("bubblewrap")

    if not os.access("/usr/bin/python3", os.X_OK) or not Path("/etc/ssl/certs/ca-certificates.crt").is_file():
        refuse("system-runtime")
    try:
        host_network = os.readlink("/proc/self/ns/net")
    except OSError:
        refuse("private-loopback")

    # Keep the Provider and peer inside the same private network as the Daemon.
    # No host directories writable or inherited. Mount only system libraries,
    # the interpreter, the selected executable and the reviewed fixture files.
    command = ["/usr/bin/bwrap", "--unshare-all", "--die-with-parent", "--new-session",
               "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp", "--chdir", "/tmp"]
    # The Daemon initializes its HTTP client with system trust roots at startup.
    for path in ("/lib", "/lib64", "/usr/lib", "/usr/lib64", "/etc/ssl/certs/ca-certificates.crt"):
        if Path(path).exists():
            command.extend(["--ro-bind", path, path])
    sources = ("confined.py", "runner.py", "offline.py", "recovery.py", "workload.py", "catalog.py", "evidence.py")
    files = [HERE / name for name in sources]
    files.extend([MEMORY / "evaluate.py", Path(module.__file__), *getattr(module, "INPUTS", ())])
    for path in files:
        command.extend(["--ro-bind", path, Path("/tools") / path.resolve().relative_to(HERE.parent)])
    command.extend(["--ro-bind", daemon, "/daemon", "--ro-bind", "/usr/bin/python3", "/python",
                    "/python", "-B", "-S", "/tools/product-eval/confined.py", module.__name__])
    env = {"HOME": "/tmp", "PATH": "/usr/bin", "LANG": "C.UTF-8"}
    try:
        process = subprocess.Popen(command, stdout=subprocess.PIPE, stdin=subprocess.PIPE,
                                   stderr=subprocess.DEVNULL, env=env, text=True)
    except OSError:
        refuse("bubblewrap")
    ready = finished = False
    timer = threading.Timer(120, process.kill)
    with process:
        timer.start()
        try:
            try:
                payload = [vars(packet), trial, host_network, list(capabilities)]
                print(json.dumps(payload), file=process.stdin)
                process.stdin.close()
            except BrokenPipeError:
                pass
            for line in process.stdout:
                message = json.loads(line)
                if "ready" in message:
                    ready = True
                    record("process", "confined", network="private-loopback", capabilities=list(capabilities))
                elif "event" in message:
                    record(*message["event"], **message["fields"])
                elif "trial" in message:
                    trial.update(message["trial"])
                    finished = True
            process.wait()
        finally:
            timer.cancel()
            if process.poll() is None:
                process.kill()
                process.wait(timeout=5)
            # Namespace teardown also removes the private tmpfs and any remaining descendants.
            record("cleanup", "sandbox", verified=process.returncode is not None and (finished or not ready))
    if not ready:
        refuse("private-loopback")
    if process.returncode == 2:
        raise Unavailable
    if process.returncode or not finished:
        raise RuntimeError("confined executor failed")


def _worker():
    global _active
    packet, trial, host_network, capabilities = json.load(sys.stdin)
    isolated = os.readlink("/proc/self/ns/net") != host_network and socket.if_nameindex() == [(1, "lo")]
    if sys.version_info < (3, 11) or not isolated:
        return 2
    _active = frozenset(capabilities)
    print(json.dumps({"ready": True}), flush=True)
    module = import_module(sys.argv[1])
    lock = threading.Lock()

    def record(channel, kind, **fields):
        with lock:
            print(json.dumps({"event": [channel, kind], "fields": fields}, allow_nan=False), flush=True)
            # Collectors also consume their observations in the worker. The parent stamps seq and time.
            return {**fields, "channel": channel, "kind": kind}

    try:
        module.execute(catalog.Case(**packet), Path("/daemon"), record, trial)
    except Unavailable:
        return 2
    except Exception as error:
        record("process", "executor_error", error=type(error).__name__)
        return 1
    finally:
        print(json.dumps({"trial": trial}), flush=True)
    return 0


if __name__ == "__main__":
    sys.modules["confined"] = sys.modules[__name__]
    sys.exit(_worker())
