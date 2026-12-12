"""Synthetic offline checks for the matched reply evaluation."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import trials


class ReplyTrials(unittest.TestCase):
    def setUp(self):
        self.before = trials.prepare("fixture", "snapshot-1", "a" * 64)

    def test_offline_cli_prepares_and_checks_redacted_json(self):
        def invoke(*args):
            return subprocess.run([sys.executable, "-B", trials.__file__, *args],
                                  text=True, capture_output=True)

        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "before.json"
            plan = invoke("prepare", "fixture", "snapshot-1", "a" * 64)
            self.assertEqual(plan.returncode, 0, plan.stderr)
            data = json.loads(plan.stdout)
            for row in data["trials"]:
                row["status"] = "failed"
            path.write_text(json.dumps(data))
            self.assertEqual(json.loads(invoke("report", path).stdout), trials.report(data))
            after = json.loads(invoke("candidate", path, "b" * 40).stdout)
            self.assertIsNone(after["trials"][0]["status"])
            data["trials"][0]["final_route"] = "private-value"
            path.write_text(json.dumps(data))
            rejected = invoke("report", path)
            self.assertNotEqual(rejected.returncode, 0)
            self.assertEqual(rejected.stdout, "")
            self.assertNotIn("private-value", rejected.stderr)

    def test_candidate_requires_a_complete_pinned_baseline_and_starts_unscored(self):
        revision = "b" * 40
        with self.assertRaises(ValueError):
            trials.candidate(self.before, revision)
        for row in self.before["trials"]:
            row["status"] = "completed"
        after = trials.candidate(self.before, revision)
        self.assertEqual(after["revision"], revision)
        self.assertIsNone(after["trials"][0]["status"])
        self.assertEqual(self.before["trials"][0]["status"], "completed")
        for invalid in (self.before["revision"], "HEAD"):
            with self.assertRaises(ValueError):
                trials.candidate(self.before, invalid)
        for key in ("revision", "scenarios_sha256", "routing_sha256", "settings_sha256"):
            with self.subTest(key=key), self.assertRaises(ValueError):
                trials.candidate({**self.before, key: "bad"}, revision)
        self.before["trials"][1] = self.before["trials"][0]
        with self.assertRaises(ValueError):
            trials.candidate(self.before, revision)

    def test_rejects_unredacted_fields_invalid_measurements_and_scored_faults(self):
        for row in self.before["trials"]:
            row["status"] = "completed"
        for field, value in (("prompt", "private"), ("final_route", "private"), ("requests", -1),
                             ("requests", True), ("repeat", 1.0), ("quiet", 1), ("cost_nusd", 0.5)):
            first, *others = self.before["trials"]
            with self.subTest(field=field), self.assertRaises(ValueError):
                trials.report({**self.before, "trials": [{**first, field: value}, *others]})
        for case in ("quiet-after-retry", "invalid-table"):
            row = next(row for row in self.before["trials"] if row["case"] == case)
            row["first_valid"] = False
            with self.assertRaises(ValueError):
                trials.report(self.before)
            row["first_valid"] = None
        with self.assertRaises(ValueError):
            trials.report({**self.before, "provider": "private prompt"})
        with self.assertRaises(ValueError):
            trials.report({**self.before, "headers": {}})

    def test_unavailable_baseline_trials_cannot_trigger_unmatched_candidate_work(self):
        for row in self.before["trials"]:
            row["status"] = "unavailable"
        with self.assertRaises(ValueError):
            trials.candidate(self.before, "b" * 40)
        self.before["trials"][1].update(status="failed", requests=1)
        after = trials.candidate(self.before, "b" * 40)
        self.assertEqual(after["trials"][0]["status"], "unavailable")
        self.assertIsNone(after["trials"][1]["status"])
        after["trials"][1].update(status="completed")
        after["trials"][0].update(status="completed")
        with self.assertRaises(ValueError):
            trials.report(self.before, after)

    def test_comparison_requires_frozen_settings_and_baseline_and_excludes_unpaired_trials(self):
        for row in self.before["trials"]:
            row.update(status="completed", cost_nusd=5)
        after = trials.candidate(self.before, "b" * 40)
        for row in after["trials"]:
            row.update(status="completed", cost_nusd=4)
        after["trials"][0].update(status="unavailable", cost_nusd=None)
        comparison = trials.report(self.before, after)
        self.assertEqual(comparison["candidate"]["revision"], "b" * 40)
        self.assertEqual(comparison["unpaired"], [{"case": "ordinary-code", "repeat": 1,
                                                   "baseline": "completed", "candidate": "unavailable"}])
        for arm, total in (("baseline", 325), ("candidate", 260)):
            self.assertEqual(sum(g["cost_nusd"]["sum"] for g in comparison[arm]["groups"]), total)
        for field, value in (("settings_sha256", "f" * 64), ("model", "snapshot-2"),
                             ("provider", "other"), ("trials", after["trials"][1:])):
            with self.subTest(field=field), self.assertRaises(ValueError):
                trials.report(self.before, {**after, field: value})
        self.before["trials"][2]["cost_nusd"] = 6
        with self.assertRaises(ValueError):
            trials.report(self.before, after)

    def test_report_keeps_routes_cost_and_observations_in_their_own_groups(self):
        for row in self.before["trials"]:
            row["status"] = "completed"
            if row["case"] == "channels":
                row.update(first_route="question", final_route="ordinary", routing="accepted",
                           cached_input_tokens=0, uncached_input_tokens=10, requests=3,
                           schema_calls=1, example_calls=1, lookup_tokens=4,
                           usable_ms=10 * row["repeat"], action="success")
                if row["repeat"] == 1:
                    row.update(cost_nusd=40, first_valid=False, corrections=1, fallback=True)
            elif row["case"] == "quiet-run":
                row.update(final_route="silent", cached_input_tokens=5, quiet=True)
            elif row["case"] == "gap":
                row.update(routing="missing", status="failed")
        groups = trials.report(self.before)["baseline"]["groups"]
        chat, = [g for g in groups if g["cache"] == "miss"]
        self.assertEqual((chat["mode"], chat["choices"]), ("chat", "multiple"))
        self.assertEqual(chat["first_route"], {"question": 3})
        self.assertEqual(chat["final_route"], {"ordinary": 3})
        self.assertEqual(chat["action"], {"success": 3})
        self.assertEqual(chat["first_valid"], {"no": 1, "unknown": 2})
        self.assertEqual(chat["extra_round_trips"]["sum"], 6)
        self.assertEqual(chat["lookup_tokens"]["sum"], 12)
        self.assertEqual(chat["cost_nusd"], {"sum": 40, "unknown": 2})
        self.assertEqual(chat["output_tokens"], {"sum": None, "unknown": 3})
        self.assertEqual(chat["usable_ms"], {"p50": 20, "p95": 30, "unknown": 0})
        scheduled, = [g for g in groups if g["cache"] == "hit"]
        self.assertEqual(scheduled["mode"], "scheduled")
        self.assertEqual(scheduled["quiet"], {"yes": 3})
        extra, = [g for g in groups if g["workload"] == "additional"]
        self.assertEqual(extra["routing"], {"missing": 3, "unknown": 21})
        self.assertEqual(extra["status"]["failed"], 3)
        self.assertEqual({g["fault"] for g in groups}, {"none", "invalid-table", "server-error"})

    def test_plan_repeats_the_two_workloads_without_prompt_or_scoring_material(self):
        self.assertEqual(self.before["revision"], "9dcb80b762467bb927aaa493520beda6353cbad3")
        self.assertEqual(self.before, trials.prepare("fixture", "snapshot-1", "a" * 64))
        rows = self.before["trials"]
        self.assertEqual(len(rows), 3 * (14 + 8))
        self.assertEqual([row["repeat"] for row in rows if row["case"] == "stale"], [1, 2, 3])
        for row in rows:
            self.assertIsNone(row["status"])
            self.assertFalse({"prompt", "steps", "reply", "accept"} & row.keys())
        with self.assertRaises(ValueError):
            trials.prepare("fixture", "snapshot-1", "a" * 64, repeats=2)
