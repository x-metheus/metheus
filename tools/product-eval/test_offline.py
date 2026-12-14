"""Exercise ordinary disposable sessions without starting a real Daemon."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest


@unittest.skipUnless(sys.platform == "linux", "Linux process and lease checks")
class OfflineLifetime(unittest.TestCase):
    def test_uncertain_home_has_a_private_recovery_record_even_after_runner_death(self):
        script = '''import os, recovery
with recovery.offline_home() as (home, start):
    (home / "unexpected").write_text("must stay private")
    os._exit(7)
'''
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            # The supervisor inherits stderr, so communicate waits for its cleanup too.
            result = subprocess.run([sys.executable, "-B", "-c", script], cwd=Path(__file__).parent,
                                    env=dict(os.environ, TMPDIR=directory), capture_output=True, timeout=10)
            self.assertEqual(result.returncode, 7)
            home, = [p for p in root.iterdir() if p.is_dir()]
            self.assertEqual((home / "unexpected").read_text(), "must stay private")
            record, = root.glob("*.recovery.json")
            self.assertEqual(record.stat().st_mode & 0o777, 0o600)
            row = json.loads(record.read_bytes())
            self.assertEqual(row["path"], str(home))
            self.assertEqual((row["device"], row["inode"]), (home.stat().st_dev, home.stat().st_ino))
            self.assertIn("unexpected", row["reason"])
            self.assertIn("ownership", row["next_action"])
            self.assertNotIn("must stay private", record.read_text())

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
