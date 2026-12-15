"""Ownership of the controlled peer's disposable private directory beside the study ledger."""

from contextlib import ExitStack, contextmanager
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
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
    """Record only the confirmed Home effect. Keep uncertain resources actionable."""
    status, reason = _inspect_home(parent, row, reclaim=reclaim)
    if not reclaim:
        return status
    row.update(cleanup=status, effects="home_removed" if status == "reclaimed" else "unknown")
    if reason:
        row.update(reason=reason, next_action="Verify ownership, directory identity, contents and inactivity before removal.")
    else:
        row.pop("reason", None)
        row.pop("next_action", None)
    return status


def _inspect_home(parent, row, *, reclaim):
    name = row["home"]
    if Path(name).name != name or not name.startswith("study-"):
        return "unknown", "invalid Home name"
    home = parent / name
    marker = home / "owner"
    try:
        stat = home.lstat()
        if (stat.st_dev, stat.st_ino) != (row["device"], row["inode"]) or home.is_symlink() or marker.is_symlink():
            return "unknown", "Home identity changed or a link replaced the Home or marker"
        with marker.open("r+b") as lease:
            try:
                _lock(lease)
            except (BlockingIOError, PermissionError):
                return "busy", "could not acquire the exclusive Home lease"
            if lease.read() != name.encode():
                return "unknown", "Home ownership marker changed"
            if not reclaim:
                return "unknown", "reclamation not requested"
            # No other session may create or adopt this directory. Preserve any
            # unexpected occupants, including symlinks, for operator inspection.
            root = home / ".metheus"
            if root.is_symlink() or set(home.iterdir()) - {marker, root}:
                return "unknown", "unexpected Home occupant or linked Daemon directory"
            if root.exists():
                shutil.rmtree(root)
        marker.unlink()
        home.rmdir()
        return "reclaimed", None
    except OSError as error:
        return "unknown", f"Home inspection or removal failed ({type(error).__name__}, errno {error.errno})"


def child_command(command):
    if sys.platform != "linux":
        return command
    return [sys.executable, "-I", "-B", "-S", __file__, str(os.getpid()), *command]


@contextmanager
def _cleanup():
    # A failed stop stays unverified, but must never turn Ctrl-C into a retryable error.
    interrupted = isinstance(sys.exc_info()[1], KeyboardInterrupt)
    try:
        yield
    except Exception:
        if not interrupted:
            raise


@contextmanager
def offline_home(*, vault=False):
    """The supervisor owns one Home across restarts. Its stdin is the runner's lease."""
    mode = "offline-vault" if vault else "offline"
    with subprocess.Popen([sys.executable, "-I", "-B", "-S", "-u", __file__, mode], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, text=True, start_new_session=True) as owner:
        home = Path(json.loads(owner.stdout.readline()))

        @contextmanager
        def start(command, env, observe):
            print(json.dumps([command, env]), file=owner.stdin, flush=True)
            try:
                yield owner  # The fixture reads exactly one readiness line from stdout.
            finally:
                with _cleanup():
                    print("stop", file=owner.stdin, flush=True)
                    if owner.stdout.readline() != "stopped\n":
                        raise RuntimeError("offline Daemon cleanup failed")
                    observe("daemon_stopped", True)

        try:
            yield home, start
        finally:
            with _cleanup():
                owner.stdin.close()
                if owner.wait(timeout=10):
                    raise RuntimeError("offline Home cleanup failed")


@contextmanager
def _owned_home():
    parent = Path(tempfile.gettempdir()).resolve()
    row, lease = claim(parent, "offline")
    try:
        yield str(parent / row["home"])
    finally:
        lease.close()
        if inspect_home(parent, row, reclaim=True) != "reclaimed":
            # The runner may already be dead. Write beside the Home without trusting its contents.
            record = parent / (row["home"] + ".recovery.json")
            row["path"] = str(parent / row["home"])
            with os.fdopen(os.open(record, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600), "w") as stream:
                json.dump(row, stream)
            raise RuntimeError(f"offline Home retained, see private recovery record {record.name}")


def _supervise(*, vault):
    # Only this process ever owns the directory and child handle. EOF also arrives
    # on abrupt runner death, including during startup or between serial starts.
    with _owned_home() as home, ExitStack() as cleanup:
        if vault:
            # The disposable key must stay outside .metheus and off platform keychains.
            fd, path = tempfile.mkstemp(dir=home)
            cleanup.callback(os.unlink, path)
            with os.fdopen(fd, "wb") as key:
                key.write(os.urandom(32))
        print(json.dumps(home), flush=True)
        for request in sys.stdin:
            command, env = json.loads(request)
            if vault:
                env["METHEUS_VAULT_KEY_FILE"] = path
            with subprocess.Popen(child_command(command), env=env, stdin=subprocess.DEVNULL,
                                  stdout=subprocess.PIPE, text=True) as child:
                def announce():
                    try:
                        print(child.stdout.readline().strip(), flush=True)
                    except BrokenPipeError:
                        pass  # The runner already exited.

                reader = threading.Thread(target=announce)
                reader.start()
                try:
                    if not sys.stdin.readline():
                        return
                finally:
                    child.terminate()
                    try:
                        child.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        child.kill()
                        child.wait()
                    reader.join()
            print("stopped", flush=True)


@contextmanager
def daemon_process(ledger, row, lease, command, env, observe):
    """Limit the controlled child to the lifetime of this worker and its authorization."""
    if sys.platform != "linux":
        raise RuntimeError("controlled Daemon requires Linux parent-death signaling")
    with ledger.dispatch():
        child = subprocess.Popen(child_command(command),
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
    if sys.argv[1] in ("offline", "offline-vault"):
        sys.exit(_supervise(vault=sys.argv[1] == "offline-vault"))
    # Run after fork in a fresh interpreter, never in a multithreaded preexec_fn.
    # Check the parent again after prctl to close the fork-to-prctl race.
    import ctypes
    import signal
    PR_SET_PDEATHSIG = 1
    if ctypes.CDLL(None).prctl(PR_SET_PDEATHSIG, signal.SIGKILL, 0, 0, 0) or os.getppid() != int(sys.argv[1]):
        sys.exit(1)
    os.execv(sys.argv[2], sys.argv[2:])
