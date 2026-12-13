"""Start the standalone Agent Daemon with native HTTPS and an optional executor."""

import os
from pathlib import Path
import signal
import socket
import subprocess
import sys
import tomllib


HOME = Path.home() / ".metheus"


def start_executor():
    # Only the daemon can connect. Pass a listening descriptor, never its home,
    # environment or operator token, to the ordinary desktop user.
    os.setgroups([])
    os.setgid(12000)
    with socket.socket(socket.AF_UNIX) as listener:
        os.seteuid(12000)
        path = Path("/home/daemon/bot-computer.sock")
        path.unlink(missing_ok=True)
        listener.bind(str(path))
        listener.listen()
        os.seteuid(0)
        desktop = "/home/desktop"
        settings = ("METHEUS_BOT_SCREEN_IDLE_SECONDS", "METHEUS_BOT_SCREEN_LIMIT")
        worker = subprocess.Popen(
            [sys.executable, "-I", str(Path(__file__).with_name("screens.py")), str(listener.fileno()),
             '--shutdown-on-eof'],
            user=12001, group=12001, extra_groups=[], pass_fds=(listener.fileno(),),
            stdin=subprocess.PIPE, stdout=subprocess.DEVNULL,
            env={"HOME": desktop, "USER": "desktop", "LOGNAME": "desktop", "LANG": "C.UTF-8",
                 "PATH": "/usr/local/bin:/usr/bin:/bin", "SHELL": "/bin/bash",
                 "UV_PYTHON_INSTALL_DIR": "/opt/desktop/python",
                 **{key: os.environ[key] for key in settings if key in os.environ}},
        )
    os.setuid(12000)
    return worker


def serve():
    os.umask(0o077)
    worker = start_executor() if os.getuid() == 0 else None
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
    daemon = subprocess.Popen([
        "metheus-agent-daemon", "--https-listen", "0.0.0.0:8443",
        "--tls-cert", "/home/daemon/tls/server.pem", "--no-self-update",
    ])
    try:
        while True:
            pid, status = os.wait()
            # Losing graphical execution must not take chat or pairing down.
            if worker and pid == worker.pid:
                worker.returncode = os.waitstatus_to_exitcode(status)
                print("Bot Computer unavailable", file=sys.stderr)
            # PID 1 may also reap orphaned descendants.
            if pid == daemon.pid:
                daemon.returncode = os.waitstatus_to_exitcode(status)
                sys.exit(f"Agent Daemon exited unexpectedly ({daemon.returncode})")
    finally:
        # PID 1 no longer has permission to signal the desktop UID. EOF on
        # this inherited pipe requests a clean profile flush before shutdown.
        if worker and worker.stdin:
            worker.stdin.close()
        if daemon.poll() is None:
            daemon.terminate()
            daemon.wait()
        if worker and worker.returncode is None:
            try:
                worker.wait(timeout=6)
            except subprocess.TimeoutExpired:
                print('Bot Computer shutdown incomplete', file=sys.stderr)


if __name__ == "__main__":
    serve()
