"""Ownership of the controlled peer's disposable private directory beside the study ledger."""

from contextlib import contextmanager
import os
from pathlib import Path
import shutil
import subprocess
import sys
import threading
from uuid import uuid4


def _lock(file):
    # A process exit releases the lock. Never infer ownership or liveness from a PID.
    if os.name == "nt":
        import msvcrt
        file.seek(0)
        msvcrt.locking(file.fileno(), msvcrt.LK_NBLCK, 1)
    else:
        import fcntl
        fcntl.flock(file, fcntl.LOCK_EX | fcntl.LOCK_NB)


def claim(parent, trial_id):
    name = "study-" + uuid4().hex
    home = parent / name
    home.mkdir(mode=0o700)
    lease = (home / "owner").open("x+b")
    try:
        lease.write(name.encode())
        lease.flush()
        _lock(lease)
        stat = home.stat()
        row = dict(home=name, device=stat.st_dev, inode=stat.st_ino, trial_id=trial_id,
                   cleanup="active", effects="unknown")
        return row, lease
    except BaseException:
        lease.close()
        raise


def inspect_home(parent, row, *, reclaim=False):
    """Recheck identity and a nonblocking exclusive lease before removing any state."""
    name = row["home"]
    if Path(name).name != name or not name.startswith("study-"):
        return "unknown"
    home = parent / name
    marker = home / "owner"
    try:
        stat = home.lstat()
        if (stat.st_dev, stat.st_ino) != (row["device"], row["inode"]) or home.is_symlink() or marker.is_symlink():
            return "unknown"
        with marker.open("r+b") as lease:
            try:
                _lock(lease)
            except (BlockingIOError, PermissionError):
                return "busy"
            if lease.read() != name.encode() or not reclaim:
                return "unknown"
            # No other session may create or adopt this directory. Preserve any
            # unexpected occupants, including symlinks, for operator inspection.
            root = home / ".metheus"
            if root.is_symlink() or set(home.iterdir()) - {marker, root}:
                return "unknown"
            if root.exists():
                shutil.rmtree(root)
        marker.unlink()
        home.rmdir()
        return "reclaimed"
    except OSError:
        return "unknown"


@contextmanager
def daemon_process(ledger, row, lease, command, env, observe):
    """Limit the controlled child to the lifetime of this worker and its authorization."""
    if sys.platform != "linux":
        raise RuntimeError("controlled Daemon requires Linux parent-death signaling")
    with ledger.dispatch():
        child = subprocess.Popen([sys.executable, "-I", "-B", __file__, str(os.getpid()), *command],
                                 env=env, stdout=subprocess.PIPE, text=True, pass_fds=(lease.fileno(),))
    finished = threading.Event()

    def monitor():
        while not finished.wait(0.025):
            if child.poll() is not None:
                row["daemon"] = "unexpected_exit"
                ledger.cancel("daemon_exit")
                return
            if not ledger.active(row["trial_id"]):
                child.kill()
                return

    watcher = threading.Thread(target=monitor, daemon=True)
    watcher.start()
    try:
        yield child
    except KeyboardInterrupt:
        ledger.cancel()
        raise
    except OSError:
        ledger.cancel("evidence" if child.poll() is None else "daemon_exit")
        raise
    finally:
        finished.set()
        watcher.join(timeout=0.5)
        if child.poll() is not None and ledger.active(row["trial_id"]):
            row["daemon"] = "unexpected_exit"
            ledger.cancel("daemon_exit")
        child.terminate()
        try:
            child.wait(timeout=0.5)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait(timeout=1)
        child.stdout.close()
        row.setdefault("daemon", "stopped")
        observe("daemon_stopped", True)


if __name__ == "__main__":
    # Run after fork in a fresh interpreter, never in a multithreaded preexec_fn.
    # Check the parent again after prctl to close the fork-to-prctl race.
    import ctypes
    import signal
    PR_SET_PDEATHSIG = 1
    if ctypes.CDLL(None).prctl(PR_SET_PDEATHSIG, signal.SIGKILL, 0, 0, 0) or os.getppid() != int(sys.argv[1]):
        sys.exit(1)
    os.execv(sys.argv[2], sys.argv[2:])
