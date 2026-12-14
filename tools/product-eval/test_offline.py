"""Exercise ordinary disposable sessions without starting a real Daemon."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest


@unittest.skipUnless(sys.platform == "linux", "Linux process and lease checks")
class OfflineLifetime(unittest.TestCase):
    def test_stopping_only_the_runner_reaps_the_child_and_its_home(self):
        self.stop_runner('''from offline import session
import sys
with session(sys.argv[1], lambda *a, **kw: None, None):
    raise AssertionError("synthetic child never announces readiness")
''')

    def test_killing_small_text_runner_during_startup_reclaims_the_exact_home(self):
        self.stop_runner('''import sys, workload
from pathlib import Path
workload.run(Path(sys.argv[1]), Path(sys.argv[1]).parent / "run")
''', kill=True)

    def stop_runner(self, script, *, kill=False):
        import fcntl
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            binary = root / "synthetic"
            binary.write_text(f'''#!{sys.executable}
import fcntl, os, pathlib, time
root = pathlib.Path(__file__).parent
with (root / "lease").open("w") as lock:
    fcntl.flock(lock, fcntl.LOCK_EX)
    (root / "started").write_text(os.environ["HOME"])
    time.sleep(6)
''')
            binary.chmod(0o700)
            with subprocess.Popen([sys.executable, "-B", "-c", script, binary], cwd=Path(__file__).parent,
                                  env=dict(os.environ, TMPDIR=directory)) as process:
                try:
                    for _ in range(200):
                        if (root / "started").exists() and (root / "started").stat().st_size:
                            break
                        time.sleep(0.01)
                finally:
                    if kill:
                        process.kill()
                    else:
                        process.terminate()
                    process.wait(timeout=3)
            home = Path((root / "started").read_text())
            self.assertEqual(home.parent, root)
            for _ in range(200):
                if not home.exists():
                    break
                time.sleep(0.01)
            with (root / "lease").open() as lock:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            self.assertFalse(home.exists())
