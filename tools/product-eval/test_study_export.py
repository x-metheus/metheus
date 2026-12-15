"""Local disclosure checks for the private study report."""

from hashlib import sha256
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import evidence
import plan
import report_fixtures
import study_report
from test_comparison import observations


DATE = "2026-01-17"


class StudyExport(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.run = Path(directory.name) / "run"
        self.run.mkdir()
        self.out = self.run.parent / "aggregate.json"

    def test_one_case_repeated_across_languages_yields_no_eligible_export_or_prompt(self):
        profile = json.loads((Path(__file__).parent / "fixtures/study.json").read_bytes())
        manifest = plan.prepare(profile)
        study_report.save_inputs(self.run, manifest, *observations(manifest), synthetic=True)
        self.assertIsNone(study_report.preview_export(self.run, measured_on=DATE))
        self.assertIsNone(study_report.export(self.run, self.out, measured_on=DATE, review=self.fail))
        result = subprocess.run([sys.executable, "-BS", study_report.__file__, "--run", self.run,
                                 "--export", "--measured-on", DATE, "--out", self.out],
                                input=b"approve\n", capture_output=True, timeout=10, env={})
        self.assertEqual(result.returncode, 2)
        self.assertEqual(result.stdout, b"")
        self.assertNotIn(b"Type", result.stderr)
        self.assertFalse(self.out.exists())

    def test_core_study_omits_an_arm_with_only_two_decisive_cases_and_all_private_labels(self):
        profile = json.loads((Path(__file__).parent / "fixtures/study.json").read_bytes())
        profile["arms"][0]["id"] = "private-arm"
        profile["question"] = "Private Conversation text"
        manifest = plan.prepare(profile, group="memory")
        trials, scores = observations(manifest)
        for trial, score in zip(trials, scores, strict=True):
            if trial["arm"] == "B" and trial["case_id"] == "memory.irrelevant":
                score["verdict"] = "insufficient_evidence"
        study_report.save_inputs(self.run, manifest, trials, scores, synthetic=True)
        payload = study_report.preview_export(self.run, measured_on=DATE)
        self.assertEqual(json.loads(payload)["arms"], [
            {"label": "Arm 1", "cases_with_decisions": 3, "planned": 27, "decisive": 27, "passes": 27},
        ])
        for text in (b"private", b"Conversation", b"memory", b".invalid", b"synthetic-", b"roles.main"):
            self.assertNotIn(text, payload)

    def test_historical_report_is_readable_but_not_admitted_as_current_for_disclosure(self):
        profile = json.loads((Path(__file__).parent / "fixtures/study.json").read_bytes())
        manifest = plan.prepare(profile, group="memory")
        study_report.save_inputs(self.run, manifest, *observations(manifest), synthetic=True)
        with patch.object(plan.catalog, "inventory", return_value=[]):
            report = study_report.read(self.run)
            self.assertTrue(report["drift"])
            self.assertEqual(report["full"]["A"]["passes"], 27)
            self.assertIsNone(study_report.preview_export(self.run, measured_on=DATE))

    def test_explicit_review_creates_exactly_the_bytes_shown_once_outside_the_run(self):
        study_report.save_inputs(self.run, *report_fixtures.population(gap=False))
        before = (self.run / "study.json").read_bytes()
        preview = study_report.preview_export(self.run, measured_on=DATE)
        shown = []

        def approve(payload):
            self.assertFalse(self.out.exists())
            shown.append(payload)
            return True

        result = study_report.export(self.run, self.out, measured_on=DATE, review=approve)
        self.assertEqual(result, self.out)
        self.assertEqual(shown, [preview])
        self.assertEqual(self.out.read_bytes(), preview)
        if os.name == "posix":
            self.assertEqual(self.out.stat().st_mode & 0o777, 0o400)
        with self.assertRaises(FileExistsError):
            study_report.export(self.run, self.out, measured_on=DATE, review=lambda _: True)
        with self.assertRaises(ValueError):
            study_report.export(self.run, self.run / "summary.json", measured_on=DATE, review=lambda _: True)
        self.assertEqual((self.run / "study.json").read_bytes(), before)
        self.assertEqual(list(self.run.iterdir()), [self.run / "study.json"])

    def test_cli_previews_then_requires_separate_payload_specific_approval(self):
        study_report.save_inputs(self.run, *report_fixtures.population())
        guard = ("import sys, runpy\n"
                 "def offline(event, args):\n"
                 "    if event.startswith(('socket.', 'subprocess.', 'os.system')): raise AssertionError(event)\n"
                 "sys.addaudithook(offline)\n"
                 f"sys.path.insert(0, {str(Path(study_report.__file__).parent)!r})\n"
                 "runpy.run_module('study_report', run_name='__main__')")
        command = [sys.executable, "-BS", "-c", guard, "--run", self.run, "--measured-on", DATE]

        def invoke(*args, answer=b""):
            return subprocess.run([*command, *args], input=answer, capture_output=True, timeout=10, env={})

        result = invoke("--preview-export")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, study_report.preview_export(self.run, measured_on=DATE))
        self.assertFalse((self.run / "review").exists())
        args = ("--export", "--out", self.out)
        for answer in (b"", b"no\n", b"approve\n", b"approve wrong\n"):
            canceled = invoke(*args, answer=answer)
            self.assertNotEqual(canceled.returncode, 0)
            self.assertEqual(canceled.stdout, result.stdout)
            self.assertFalse(self.out.exists())
        approval = b"approve " + sha256(result.stdout).hexdigest().encode()
        self.assertIn(approval, canceled.stderr)
        approved = invoke(*args, answer=approval + b"\n")
        self.assertEqual(approved.returncode, 0, approved.stderr)
        self.assertEqual(approved.stdout, result.stdout)
        self.assertEqual(self.out.read_bytes(), result.stdout)

    def test_cli_cannot_add_private_text_or_replace_aggregate_fields(self):
        study_report.save_inputs(self.run, *report_fixtures.population())
        command = [sys.executable, "-BS", study_report.__file__, "--run", self.run, "--preview-export"]
        for args in (("--measured-on", DATE, "--export-raw", "private-text"),
                     ("--measured-on", DATE, "--label", "private-text"),
                     ("--measured-on", DATE + "private-text"), ("--measured-on", "2026-02-30"),
                     ("--measured-on", DATE, "--out", self.out), ()):
            with self.subTest(args=args):
                result = subprocess.run([*command, *args], capture_output=True, timeout=10, env={})
                self.assertEqual(result.returncode, 2)
                self.assertEqual(result.stdout, b"")
                self.assertNotIn(b"private-text", result.stderr)
                self.assertFalse(self.out.exists())

    def test_changed_payload_invalidates_approval_and_cancellation_does_not_write(self):
        study_report.save_inputs(self.run, *report_fixtures.population(gap=False))
        for answer in (None, False, "approve", b"private Conversation", {"approved": True}):
            with self.subTest(answer=answer):
                self.assertIsNone(study_report.export(self.run, self.out, measured_on=DATE, review=lambda _: answer))
                self.assertFalse(self.out.exists())

        def late_interruption(payload):
            self.assertNotIn(b"Incomplete", payload)
            evidence.save(self.run / "interrupted.json", {"reason": "private text"})
            return True

        with self.assertRaisesRegex(ValueError, "changed"):
            study_report.export(self.run, self.out, measured_on=DATE, review=late_interruption)
        self.assertFalse(self.out.exists())
        self.assertIn(b"Incomplete", study_report.preview_export(self.run, measured_on=DATE))

    def test_unknown_or_mixed_replay_cannot_contribute_even_when_marked_synthetic(self):
        manifest, trials, scores = report_fixtures.population()
        manifest["cases"] = {"summary-activation": {"suite": "Holdout"}}
        for trial, score in zip(trials, scores, strict=True):
            trial["manifest_sha256"] = evidence.digest(manifest)
            score["evidence_sha256"] = evidence.digest(trial)
        study_report.save_inputs(self.run, manifest, trials, scores)
        self.assertTrue(study_report.read(self.run)["full"])
        self.assertIsNone(study_report.preview_export(self.run, measured_on=DATE))

    def test_preview_only_contains_anonymous_full_arm_counts_and_fixed_qualifications(self):
        manifest, trials, scores = report_fixtures.population()
        events = [{"seq": 1, "text": "private Conversation", "token": "secret"}]
        trials[0]["events_sha256"] = evidence.digest(events)
        scores[0].update(evidence_sha256=evidence.digest(trials[0]), rationale="raw example")
        study_report.save_inputs(self.run, manifest, trials, scores, events={"A-0-0": events},
                                 observations={"A": {"main": {"snapshot": "/private/model"}}},
                                 current={"A": {"main": "https://private.invalid"}})
        payload = study_report.preview_export(self.run, measured_on=DATE)
        self.assertIs(type(payload), bytes)
        self.assertEqual(json.loads(payload), {
            "version": 1, "measured_on": DATE, "synthetic": True,
            "method": "Full arms, one vote per decisive trial. Repeats count separately.",
            "limitations": ["Descriptive only. No claim beyond the tested cases and snapshots.",
                            "Small arms and all breakdowns withheld. Costs omitted.",
                            "Incomplete evidence or execution."],
            "arms": [
                {"label": "Arm 1", "cases_with_decisions": 4, "planned": 12, "decisive": 12, "passes": 9},
                {"label": "Arm 2", "cases_with_decisions": 4, "planned": 12, "decisive": 11, "passes": 9},
            ],
        })
        self.assertEqual(list(self.run.iterdir()), [self.run / "study.json"])
        self.assertFalse(self.out.exists())
