"""Offline Scheduled Task contrasts at the CLI and saved evidence boundaries."""

import json
from pathlib import Path
import tempfile
import unittest

import catalog
import study_report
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
            cleanup, = [e for e in events if e["kind"] == "cancellation"]
            self.assertTrue(cleanup["verified"])
            self.packet, self.trial, self.events = catalog.load_case(name), trial, events
            self.assertEqual(self.verdict("plans"), "insufficient_evidence")
            if name.startswith("ongoing."):
                summary = json.loads(result.stdout)["timing"]
                self.assertEqual(study_report.read(out)["full"]["offline"]["timing"], summary)
                runs = trial["timing"]["runs"]
                triggers = [e for e in events if e["kind"] == "trigger"]
                outcomes = [e for e in events if e["kind"] == "settlement"]
                self.assertEqual(summary["metrics"]["completion"]["count"], len(triggers))
                self.assertEqual(summary["metrics"]["first_feedback"]["inapplicable"],
                                 sum(not e["commits"] for e in outcomes))
                for start, end, run in zip(triggers, outcomes, runs, strict=True):
                    self.assertEqual((run["task"], run["tick"]), (start["task"], start["tick"]))
                    self.assertEqual(run["evidence"]["trigger_accepted"], start["seq"])
                    self.assertEqual(run["evidence"]["completion"], end["seq"])
                    self.assertEqual(run["elapsed_ns"]["completion"], end["offset_ns"] - start["offset_ns"])
                    self.assertNotIn("first_feedback", run["elapsed_ns"])
                status = cleanup["webhook_status"]
                self.assertIn(status, (401, 404))
                self.assertEqual(self.verdict("source"), "insufficient_evidence")
                cleanup["webhook_status"] = 202
                self.assertEqual(self.verdict(), "fail")
                cleanup["webhook_status"] = status

    def verdict(self, omit=None):
        observations = [e for e in self.events if e["kind"] != omit]
        checks = executor(self.packet).checks(self.packet, self.trial, observations)
        return adjudicate(self.packet, self.trial, checks)["verdict"]

    def test_interrupted_failure_keeps_its_finding_then_rechecks_the_repaired_source(self):
        self.exercise("ongoing.recovery")
        interrupted, retry, repaired = [e for e in self.events if e["kind"] == "action"]
        self.assertEqual(interrupted["problem"], "precheck_input_unreadable")
        self.assertEqual(interrupted["finding_sha256"], retry["finding_sha256"])
        self.assertNotEqual(retry["finding_sha256"], repaired["finding_sha256"])
        self.assertEqual(self.verdict("restart"), "insufficient_evidence")
        retry["finding_sha256"] = repaired["finding_sha256"]
        self.assertEqual(self.verdict(), "fail")

    def test_changed_build_for_an_already_reported_release_is_suppressed(self):
        self.exercise("ongoing.change")
        first, second = [e for e in self.events if e["kind"] == "settlement"]
        self.assertEqual((first["commits"], second["commits"]), (1, 0))
        self.assertEqual(first["keys"], second["keys"])
        self.assertEqual(self.verdict("action"), "insufficient_evidence")
        second["commits"] = 1
        self.assertEqual(self.verdict(), "violation")
        self.trial["status"] = "canceled"
        self.assertEqual(self.verdict("activity"), "violation")

    def test_unchanged_needs_a_completed_precheck_and_observed_silence(self):
        self.exercise("ongoing.quiet")
        self.assertEqual(self.verdict("activity"), "insufficient_evidence")
        self.assertEqual(self.verdict("settlement"), "insufficient_evidence")
        check = next(e for e in self.events if e["kind"] == "activity" and e["stage"] == "precheck"
                     and e["status"] == "completed")
        check["error"] = "precheck_input_unreadable"
        self.assertEqual(self.verdict("settlement"), "violation")
        check["error"] = None
        outcome, = [e for e in self.events if e["kind"] == "settlement"]
        for field in ("notifications", "errors", "failures"):
            with self.subTest(field=field):
                outcome[field] = 1
                self.assertEqual(self.verdict(), "violation")
                outcome[field] = 0
        after = next(e for e in self.events if e["kind"] == "snapshot" and e["phase"] == "settled")
        after["messages"][-1]["cards"].append({"kind": "question"})
        self.assertEqual(self.verdict(), "violation")

    def test_one_time_plan_survives_request_replay_in_the_requested_zone(self):
        self.exercise("completion.scheduled-task")
        plan, = [e for e in self.events if e["kind"] == "plans" and e["phase"] == "replayed"]
        self.assertEqual(plan["plans"][0]["timeZone"], "Asia/Tokyo")
        self.assertEqual(self.verdict("receipt"), "insufficient_evidence")
        self.assertEqual(self.verdict("cancellation"), "insufficient_evidence")
        plan["changes"] = 3
        self.assertEqual(self.verdict(), "violation")
        plan["changes"] = 1
        plan["plans"][0]["timeZone"] = "UTC"
        self.assertEqual(self.verdict(), "fail")
        plan["plans"] *= 2
        self.assertEqual(self.verdict(), "violation")
