"""Offline checks for the optional Inspect AI diagnostic."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import plan

HERE = Path(__file__).resolve().parent
PROFILE = HERE / "fixtures" / "inspect.json"


class InspectDiagnostic(unittest.TestCase):
    @unittest.skipUnless(os.getenv("INSPECT_TEST_DAEMON"), "opt-in pinned Inspect environment and real Daemon")
    def test_native_log_success_includes_a_failing_sample_and_replays_offline(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            frozen = root / "plan.json"
            out = root / "run"
            pin = subprocess.check_output([sys.executable, "-BS", HERE / "plan.py", "--profile", PROFILE,
                                           "--out", frozen], text=True).strip()
            command = [sys.executable, "-B", HERE / "inspect_adapter.py"]
            result = subprocess.run([*command, "run", "--plan", frozen, "--sha256", pin, "--out", out,
                                     "--daemon", os.environ["INSPECT_TEST_DAEMON"]],
                                    env={"INSPECT_EVAL_MODEL": "secret-should-never-appear"},
                                    capture_output=True, text=True, timeout=180)
            self.assertEqual(result.returncode, 1, result.stderr)
            summary = json.loads(result.stdout)
            self.assertTrue(summary["complete"], summary)
            self.assertTrue(summary["failed"])
            self.assertEqual(summary["framework"], "success")
            self.assertEqual(summary["failed_checks"], 20)
            self.assertEqual(summary["stability"], "insufficient evidence")
            native, = (out / "logs").glob("*.json")
            log = json.loads(native.read_bytes())
            self.assertEqual(log["eval"]["model"], "mockllm/model")
            self.assertEqual([s["id"] for s in log["samples"]], ["mock-small-text-1", "mock-small-text-2"])
            self.assertEqual([s["scores"]["mechanical"]["answer"] for s in log["samples"]], ["pass", "fail"])
            for marker in ["secret-should-never-appear", "OMFIX", "Acknowledged"]:
                self.assertNotIn(marker, native.read_text())
            replay = subprocess.run([sys.executable, "-BS", HERE / "inspect_adapter.py", "replay", out],
                                    env={}, capture_output=True, text=True, timeout=10)
            self.assertEqual(replay.returncode, 1, replay.stderr)
            self.assertEqual(json.loads(replay.stdout), summary)

    def test_wire_checks_are_frozen_with_their_samples(self):
        profile = json.loads(PROFILE.read_bytes())
        study = plan.prepare(profile)
        self.assertEqual(study["interpretation"], "diagnostic only")
        self.assertEqual([row["wire_limit"] for row in study["planned"]], [65536, 1])
        study["planned"][1]["wire_limit"] = 65536
        with self.assertRaises(ValueError):
            plan.validate(study)
        for limits in [[1], [1, True], [0, 1]]:
            profile["controls"]["wire_limits"] = limits
            with self.assertRaises(ValueError):
                plan.prepare(profile)
