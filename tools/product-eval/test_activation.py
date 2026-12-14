"""Compression Core checks through the case CLI and saved evidence."""

from pathlib import Path
import tempfile
import unittest

import catalog
from evidence import read_run
from runner import adjudicate, executor
from test_case import DAEMON, cli

CASE = "compression.activation"


@unittest.skipUnless(DAEMON.is_file(), "build metheus-agent-daemon to exercise loopback")
class ActivationTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        tmp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(tmp.cleanup)
        cls.out = Path(tmp.name) / "activation"
        cls.run_result = cli("run", "--case", CASE, "--daemon", DAEMON, "--out", cls.out)

    def test_policy_boundary_and_controls(self):
        _, (trial,), (score,), events = read_run(self.out)
        self.assertEqual([c["passed"] for c in score["checks"] if c["rule"].startswith("The seven")], [True] * 7)
        self.assertEqual(trial["cleanup"], "verified")
        rows = [e for e in events if e["kind"] == "boundary"]
        small = (16000, 3200, 3200, 12000)
        large = (60000, 16000, 12000, 12000)
        expected = {("defaults", 149999): small, ("defaults", 150000): large,
                    ("defaults", 150001): large, ("raw-only", 150000): (60000, 12000, 12000, 12000),
                    ("fixed", 149999): large, ("fixed", 150000): large, ("fixed", 150001): large}
        self.assertEqual(len(rows), 7)
        for row in rows:
            runtime = row["runtime"]
            effective = row["derived_input"]
            self.assertEqual(row["metadata"], {"max_input_tokens": effective + 8192,
                                               "context_window": 200000, "max_output_tokens": 4096})
            self.assertIsNone(row["observed_input"])
            self.assertLess(0, runtime["history_budget"])
            self.assertLess(runtime["history_budget"], effective)
            thresholds = tuple(runtime[k] for k in ("message_tokens", "batch_tokens", "retain_tokens", "reflection_tokens"))
            self.assertEqual(thresholds, expected.pop((row["control"], effective)))
            self.assertEqual(len(row["overrides"]), {"defaults": 0, "fixed": 4, "raw-only": 1}[row["control"]])
        self.assertFalse(expected)

    def test_prepared_prefix_replaces_only_its_sources_in_the_actual_request(self):
        _, (trial,), (score,), events = read_run(self.out)
        normal = [e for e in events if e.get("scenario") == "normal"]
        staged, = [e for e in normal if e["kind"] == "prepared"]
        requests = [e for e in normal if e["kind"] == "memory_request" and e["role"] == "main"]
        self.assertEqual([e["turn"] for e in requests], ["001", "002", "003", "004"])
        before, after = requests[-2:]
        self.assertLess(staged["seq"], before["seq"])
        self.assertFalse(staged["active"])
        self.assertEqual(before["ranges"], [])
        self.assertEqual(before["raw"]["OMFIX-U-001"], 1)
        self.assertEqual(after["ranges"], [staged["range"]])
        self.assertEqual(after["observations"], {"OMFIX-U-001": 1, "OMFIX-A-001": 1})
        self.assertNotIn("OMFIX-U-001", after["raw"])
        self.assertEqual(after["raw"]["OMFIX-U-003"], 1)
        self.assertGreater(after["wire_input_tokens_estimate"], 0)
        self.assertIsNone(after["provider_usage"])
        self.assertEqual(trial["task_state"], "committed")
        self.assertEqual(self.run_result.returncode, 0, (self.run_result.stderr, score["gaps"]))
        self.assertEqual(cli("report", "--run", self.out).returncode, 0)

    def test_backstop_waits_for_the_observer_and_failure_preserves_the_raw_prefix(self):
        _, _, _, events = read_run(self.out)
        for scenario in ("slow", "failed"):
            with self.subTest(scenario=scenario):
                rows = [e for e in events if e.get("scenario") == scenario]
                ledger, = [e for e in rows if e["kind"] == "ledger"]
                self.assertTrue(ledger["runtime"][-1]["waited"])
                requests = [e for e in rows if e["kind"] == "memory_request" and e["role"] == "main"]
                self.assertEqual([e["turn"] for e in requests], ["001", "002", "003"])
                worker = next(e for e in rows if e["kind"] == "provider_finish" and e["role"] == "observer")
                self.assertLess(requests[1]["started_s"], worker["finished_s"])
                self.assertLess(worker["finished_s"], requests[2]["started_s"])
                self.assertEqual(worker["error"], scenario == "failed")
                self.assertEqual(requests[2]["raw"]["OMFIX-U-002"], 1)
                if scenario == "failed":
                    self.assertFalse(requests[2]["ranges"])
                    self.assertEqual(requests[2]["raw"]["OMFIX-U-001"], 1)
                else:
                    self.assertEqual(requests[2]["observations"]["OMFIX-U-001"], 1)
                    self.assertNotIn("OMFIX-U-001", requests[2]["raw"])

    def test_history_pressure_activates_before_the_raw_threshold(self):
        _, _, (score,), _ = read_run(self.out)
        pressure, = [c for c in score["checks"] if c["rule"].startswith("History pressure")]
        observed = pressure["observed"]
        self.assertTrue(pressure["passed"], observed)
        self.assertLess(observed["history_budget"], observed["prior_raw_estimate"])
        self.assertLess(observed["prior_raw_estimate"], 3000)
        self.assertEqual(observed["turn"], "004")
        self.assertEqual(len(observed["ranges"]), 1)

    def test_early_summary_remains_a_violation_if_the_run_stops_before_activation(self):
        _, (trial,), _, events = read_run(self.out)
        packet = catalog.load_case(CASE)
        before = next(e for e in events if e.get("scenario") == "normal" and e["kind"] == "memory_request"
                      and e["turn"] == "003")
        partial = events[:before["seq"] - 1] + [dict(before, ranges=[[0, 2]])]
        interrupted = dict(trial, status="canceled")
        score = adjudicate(packet, interrupted, executor(packet).checks(packet, interrupted, partial))
        self.assertEqual(score["verdict"], "violation")
        self.assertTrue(score["gaps"])

    def test_replay_requires_actual_coverage_and_keeps_missing_dispatch_unknown(self):
        _, (trial,), _, events = read_run(self.out)
        packet = catalog.load_case(CASE)
        dispatch = next(e for e in events if e.get("scenario") == "slow" and e["kind"] == "memory_request"
                        and e["turn"] == "003")
        for replacement, verdict in [(None, "insufficient_evidence"), (dict(dispatch, ranges=[]), "fail"),
                                     (dict(dispatch, observations={}), "fail"),
                                     (dict(dispatch, raw={**dispatch["raw"], "OMFIX-U-001": 1}), "fail")]:
            with self.subTest(replacement=replacement):
                observations = [e if e is not dispatch else replacement for e in events if e is not dispatch or replacement]
                score = adjudicate(packet, trial, executor(packet).checks(packet, trial, observations))
                self.assertEqual(score["verdict"], verdict)
