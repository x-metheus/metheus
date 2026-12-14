"""Offline Scheduled Task contrasts at the CLI and saved evidence boundaries."""

import json
from pathlib import Path
import tempfile
import unittest

import catalog
from evidence import read_run
from runner import adjudicate, executor
from test_case import DAEMON, cli


@unittest.skipUnless(DAEMON.is_file(), "build metheus-agent-daemon for the Scheduled Task cases")
class ScheduledCases(unittest.TestCase):
    def exercise(self, name):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "run"
            result = cli("run", "--case", name, "--daemon", DAEMON, "--out", out)
            self.assertTrue(out.exists(), result.stderr)
            _, (trial,), (score,), events = read_run(out)
            self.assertEqual(json.loads(cli("report", "--run", out).stdout), json.loads(result.stdout))
            if trial["status"] == "unavailable":
                self.assertEqual(result.returncode, 2)
                self.skipTest("containment unavailable")
            self.assertEqual(result.returncode, 0, (score, events[-6:]))
            self.assertEqual(trial["cleanup"], "verified")
            self.assertEqual(trial["task_state"], "completed")
            self.assertTrue(next(e for e in events if e["kind"] == "cancellation")["verified"])
            self.packet, self.trial, self.events = catalog.load_case(name), trial, events

    def verdict(self, omit=None):
        observations = [e for e in self.events if e["kind"] != omit]
        checks = executor(self.packet).checks(self.packet, self.trial, observations)
        return adjudicate(self.packet, self.trial, checks)["verdict"]

    def test_one_time_plan_survives_request_replay_in_the_requested_zone(self):
        self.exercise("completion.scheduled-task")
        plan, = [e for e in self.events if e["kind"] == "plans" and e["phase"] == "replayed"]
        self.assertEqual(plan["plans"][0]["timeZone"], "Asia/Tokyo")
        self.assertEqual(self.verdict("receipt"), "insufficient_evidence")
        self.assertEqual(self.verdict("cancellation"), "insufficient_evidence")
        plan["plans"][0]["timeZone"] = "UTC"
        self.assertEqual(self.verdict(), "fail")
        plan["plans"] *= 2
        self.assertEqual(self.verdict(), "violation")
