"""Run the private HTTPS frontend for one standalone Agent Daemon."""

import os
from pathlib import Path
import secrets
import signal
import subprocess
import sys
import tomllib


HOME = Path.home() / ".metheus"


def serve():
    os.umask(0o077)
    with (HOME / "config.toml").open("rb") as file:
        config = tomllib.load(file)
    if config.get("self_update") is not False or config.get("listen_port", 8765) != 8765:
        sys.exit("The image requires self_update = false and loopback port 8765")
    if "vault_key_file" in config:
        sys.exit("Use the separate /home/daemon/.config/metheus volume for the Vault key")

    def stop(*_):
        sys.exit(0)

    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    proof = {"METHEUS_DESKTOP_HTTPS_INGRESS_TOKEN": secrets.token_hex(32)}
    daemon = subprocess.Popen(
        ["metheus-agent-daemon"], stdout=subprocess.PIPE, env=os.environ | proof
    )
    proxy = None
    try:
        # A failed lock or bind must never forward traffic to someone else's listener.
        if daemon.stdout.readline().strip() != b"LISTENING http://127.0.0.1:8765":
            sys.exit("Agent Daemon did not start on loopback")
        proxy = subprocess.Popen(
            ["/usr/sbin/haproxy", "-db", "-f", "/etc/metheus/haproxy.cfg"], env=proof
        )
        children = {daemon.pid: daemon, proxy.pid: proxy}
        while True:
            pid, status = os.wait()
            # PID 1 may also reap orphaned descendants.
            if child := children.get(pid):
                child.returncode = os.waitstatus_to_exitcode(status)
                sys.exit(f"{child.args[0]} exited unexpectedly ({child.returncode})")
    finally:
        if proxy is not None and proxy.poll() is None:
            proxy.terminate()
            proxy.wait()
        if daemon.poll() is None:
            daemon.terminate()
            daemon.wait()


if __name__ == "__main__":
    serve()
