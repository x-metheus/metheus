"""Keep cooperating verification commands from replacing one another's Cargo binaries."""

from contextlib import contextmanager
import json
import os
from pathlib import Path
import subprocess
import sys
from uuid import uuid4

ROOT = Path(__file__).resolve().parents[2]
TOKEN = "METHEUS_VERIFICATION_OWNER"


def cargo_target():
    if target := os.environ.get('CARGO_TARGET_DIR'):
        return (ROOT / target).resolve()
    metadata = subprocess.check_output(
        ["cargo", "metadata", "--locked", "--offline", "--no-deps", "--format-version", "1"], cwd=ROOT
    )
    return Path(json.loads(metadata)["target_directory"]).resolve()


def acquire(stream):
    if os.name == "nt":
        import msvcrt
        msvcrt.locking(stream.fileno(), msvcrt.LK_NBLCK, 1)
    else:
        import fcntl
        fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)


@contextmanager
def hold(task, target=None):
    target = target or cargo_target()
    target.mkdir(parents=True, exist_ok=True)
    previous = os.environ.get(TOKEN)
    # Keep the inode across runs. Closing the descriptor releases the OS lock even on a crash.
    with (target / '.metheus-verification.lock').open('a+b') as stream:
        stream.seek(0)
        try:
            acquire(stream)
        except (BlockingIOError, PermissionError):
            # Windows locks byte zero. The readable owner record starts after it.
            stream.seek(1)
            try:
                owner = json.load(stream)
            except ValueError:
                owner = {}
            if previous and previous == owner.get('token'):
                yield  # A mise stage launched by the owning verifier.
                return
            print(f"Cargo target {target} busy: {owner.get('task', 'verification')} "
                  f"(pid {owner.get('pid', '?')}, checkout {owner.get('checkout', '?')})", file=sys.stderr)
            sys.exit(2)
        token = uuid4().hex
        stream.truncate(0)
        stream.write(b' ' + json.dumps(dict(task=task, pid=os.getpid(), checkout=str(ROOT), token=token)).encode())
        stream.flush()
        os.environ[TOKEN] = token
        try:
            yield
        finally:
            if previous is None:
                os.environ.pop(TOKEN, None)
            else:
                os.environ[TOKEN] = previous


def guard_daemon(binary):
    # Standalone evaluation may select another worktree's executable, even with a
    # CARGO_TARGET_DIR override. Cargo places the binary in a profile subdirectory.
    profile = binary.resolve().parent
    configured = cargo_target()
    # Cargo inserts a target triple between the target root and profile for --target.
    # Its cache marker also identifies a build from a different checkout or lane.
    # A nested Cargo target has its own marker. Prefer it to the enclosing target.
    for root in (profile.parent, profile.parent.parent):
        if root == configured or (root / 'CACHEDIR.TAG').is_file() or (root / '.metheus-verification.lock').is_file():
            return hold('eval-offline', root)
    cargo_profile = profile.name in ('debug', 'release', 'dev-debug')
    return hold('eval-offline', profile.parent if cargo_profile else configured)


if __name__ == '__main__':
    name, *command = sys.argv[1:]
    if name == 'eval-offline':
        sys.path.insert(0, str(ROOT / 'tools/product-eval'))
        import suite
        sys.exit(suite.main(command, guard=guard_daemon))
    if command[0].endswith('.py'):
        command = [sys.executable, '-B', *command]
    with hold(name):
        sys.exit(subprocess.call(command))
