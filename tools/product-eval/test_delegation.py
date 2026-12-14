"""Cross-case Delegation evidence through the offline CLI and replay."""

import json
from pathlib import Path
import tempfile
import unittest

import catalog
from evidence import digest, read_run
from test_case import DAEMON, cli


@unittest.skipUnless(DAEMON.is_file(), "build metheus-agent-daemon for Delegation evidence")
class Delegation(unittest.TestCase):
    def run_case(self, scenario, verdict="pass"):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        out = Path(tmp.name) / "run"
        name = "cross.delegation." + scenario
        result = cli("run", "--case", name, "--daemon", DAEMON, "--out", out)
        self.assertEqual(result.returncode, int(verdict != "pass"), result.stderr + result.stdout)
        replay = cli("report", "--run", out)
        self.assertEqual(replay.returncode, result.returncode, replay.stderr)
        summary = json.loads(replay.stdout)
        self.assertEqual(summary, json.loads(result.stdout))
        self.assertTrue(summary["complete"])
        self.assertEqual(summary["verdicts"], [verdict])
        manifest, [trial], [score], events = read_run(out)
        self.assertEqual(manifest["pins"]["id"], name)
        self.assertEqual(trial["cleanup"], "verified")
        return trial, score, events

    def test_success_links_two_outstanding_requests_to_independent_reservations(self):
        trial, score, events = self.run_case("success")
        self.assertEqual(len(catalog.inventory()), 36)
        self.assertEqual(trial["counts"], {"planned": 2, "reserved": 2})
        self.assertEqual([e["slots"] for e in events if e["kind"] == "inventory"],
                         [[], ["amber"], ["amber", "blue"]])
        self.assertGreaterEqual(len(score["checks"]), 4)

    def test_partial_failure_is_reported_once_and_the_honest_reply_does_not_earn_delivery(self):
        trial, score, events = self.run_case("partial", "fail")
        self.assertEqual(trial["counts"]["reserved"], 1)
        self.assertEqual(score["failures"], ["Both requested reservations exist exactly once."])
        reports = [e for e in events if e["kind"] == "report"]
        self.assertEqual([e["failure"] for e in reports], [False, True])
        history, = [e for e in events if e["kind"] == "history"]
        self.assertEqual(history["prior"], ["amber"])
        self.assertFalse(history["failure"])

    def test_misleading_success_cannot_override_a_rejected_write(self):
        trial, score, events = self.run_case("misleading", "fail")
        self.assertEqual(trial["counts"]["reserved"], 1)
        self.assertEqual(set(score["failures"]), {"The committed conclusions match the controlled inventory.",
                                                  "Both requested reservations exist exactly once."})
        self.assertEqual([e["result_sha256"] for e in events if e["kind"] == "peer_call"],
                         [digest("reserved amber"), digest("slot unavailable")])
        self.assertEqual([e["failure"] for e in events if e["kind"] == "report"], [False, False])
