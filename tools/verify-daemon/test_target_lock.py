import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import target_lock


class TargetLockTest(unittest.TestCase):
    def test_conflict_identifies_owner_but_nested_stages_and_other_targets_can_run(self):
        with tempfile.TemporaryDirectory() as root:
            target = Path(root) / 'target'
            command = [sys.executable, '-B', str(Path(target_lock.__file__)), 'recovery',
                       sys.executable, '-c', 'print("started")']
            env = dict(os.environ, CARGO_TARGET_DIR=str(target))
            env.pop(target_lock.TOKEN, None)

            def run(**changes):
                return subprocess.run(command, env={**env, **changes}, capture_output=True, text=True)

            with target_lock.hold('pr', target):
                refused = run()
                self.assertEqual(refused.returncode, 2)
                self.assertNotIn('started', refused.stdout)
                for key in ('pr', str(os.getpid()), str(target_lock.ROOT), str(target)):
                    self.assertIn(key, refused.stderr)
                self.assertEqual(run(**{target_lock.TOKEN: os.environ[target_lock.TOKEN]}).returncode, 0)
                self.assertEqual(run(CARGO_TARGET_DIR=str(target.parent / 'other')).returncode, 0)
            self.assertEqual(run().stdout.strip(), 'started')

    def test_exception_releases_lock_and_restores_outer_environment(self):
        with tempfile.TemporaryDirectory() as root:
            before = os.environ.get(target_lock.TOKEN)
            with self.assertRaises(KeyboardInterrupt), target_lock.hold('failed', Path(root)):
                raise KeyboardInterrupt
            self.assertEqual(os.environ.get(target_lock.TOKEN), before)
            with target_lock.hold('next', Path(root)):
                self.assertNotEqual(os.environ[target_lock.TOKEN], before)
