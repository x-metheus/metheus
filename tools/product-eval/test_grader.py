"""Explicit synthetic calibration on the same private ballots as local review."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

import budget
import evidence
import metering
import plan
import review
import runner
import study


@unittest.skipUnless(sys.platform == "linux", "controlled peer requires Linux Home leases")
class Calibration(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.root = Path(work.name)
        self.out = self.root / "calibration"
        self.reviews = []

    def example(self, name):
        path = self.root / name
        review.prepare(path, example=name)
        self.reviews.append(path)
        return path

    def vote(self, path, preference, *, swap=False, reviewer="reader-v1", override=None):
        ballot = review.form(path, swap=swap)
        ballot.update(reviewer=reviewer, reason="Private reviewer rationale", preference=preference)
        for side in ballot["sides"].values():
            side.update(reason="Read the whole exchange", references=[side["events"][0]["seq"]])
            side["ratings"] = dict.fromkeys(side["ratings"], "inapplicable")
            side["ratings"].update(expression=2, judgment="unknown")
        return review.submit(path, ballot, override=override)

    def activate(self, profile, **changes):
        manifest = plan.prepare(profile)
        options = dict(approved=profile, request_sha256=evidence.digest(manifest),
                       expires_at=int(time.time()) + 1800, reviews=self.reviews, out=self.out)
        return study.run(manifest, **{**options, **changes})

    def test_only_the_approved_review_and_grader_can_spend(self):
        path = self.example("research")
        self.vote(path, "both poor")
        profile = study.grader_profile(self.reviews)
        manifest = plan.prepare(profile)
        self.assertEqual([r["role"] for r in manifest["estimate"]["roles"]], ["grader"])
        self.assertNotIn("reader-v1", json.dumps(manifest))
        for change in (dict(approved=study.example_profile()), dict(request_sha256=""),
                       dict(expires_at=0), dict(reviews=[]), dict(use_inspect=True)):
            with self.assertRaises(budget.Refused):
                self.activate(profile, **change)
        for field, denied in (("data", []), ("data", ["synthetic-messages"]),
                              ("effects", ["test-home-writes"]), ("endpoint", "https://elsewhere.invalid")):
            changed = study.grader_profile(self.reviews)
            changed["recipients"]["grader"][field] = denied
            with self.assertRaises(budget.Refused):
                self.activate(changed)
        self.vote(path, "both good", override=1)
        with self.assertRaises(budget.Refused):
            self.activate(profile)
        self.assertFalse(self.out.exists())

    def test_unrecognized_content_cannot_be_relabelled_as_synthetic(self):
        path = self.example("query")
        session, _ = review.snapshot(path)
        session["candidates"][0]["events"][0]["text"] = "unapproved input"
        (path / "review.json").unlink()
        evidence.save(path / "review.json", dict(session=session, sha256=evidence.digest(session)))
        with self.assertRaises(budget.Refused):
            self.activate(study.grader_profile(self.reviews))
        self.assertFalse(self.out.exists())

    def test_partial_budget_preserves_a_settled_judgment_and_all_human_findings(self):
        path = self.example("research")
        self.vote(path, "both poor")
        self.vote(path, "both poor", swap=True)
        before = review.report(path)
        profile = study.grader_profile(self.reviews)
        profile["limits"]["requests"] = 1
        observed = []
        send = metering.simulated_text

        def observe(endpoint, *args):
            endpoint.observe_wire = observed.append
            return send(endpoint, *args)

        with patch.object(metering, "simulated_text", observe):
            result = self.activate(profile)
        wire, = observed
        for hidden in ("reader-v1", "Private reviewer rationale", "assessment", "trial_id", "normalized"):
            self.assertNotIn(hidden, json.dumps(wire))
        self.assertIn("青简", wire["input"][0]["content"])
        self.assertFalse(result["complete"])
        self.assertEqual(result["stop"]["reason"], "exhausted")
        self.assertEqual(result["resources"]["requests"], 1)
        row, = result["rows"]
        self.assertEqual(row["objective"], before["objective"])
        self.assertEqual(row["records"], before["records"])
        first, second = row["presentations"]
        self.assertEqual(first["judgment"]["normalized"], "both poor")
        self.assertIsNone(second["judgment"])
        self.assertEqual(second["status"], "unresolved")
        event, = first["attempts"]
        self.assertEqual(event["role"], "grader")
        self.assertEqual(result["settled_nanos"], event["known_nanos"])
        self.assertGreater(result["settled_nanos"], 0)
        self.assertEqual(result["received"], [event["attempt_id"]])
        self.assertEqual(review.report(path), before)
        self.assertEqual(study.recover(self.out), result)

    def test_zero_allowance_and_missing_usage_leave_judgments_unresolved(self):
        path = self.example("research")
        self.vote(path, "both poor")
        for fault, allowance in (("none", 0), ("missing_usage", 500000000), ("drop", 500000000)):
            self.out = self.root / fault
            profile = study.grader_profile(self.reviews)
            profile["controls"]["fault_script"] = fault
            profile["limits"]["spend_nanos"] = allowance
            result = self.activate(profile)
            self.assertFalse(result["complete"])
            self.assertEqual(result["settled_nanos"], 0)
            self.assertEqual(result["reserved_nanos"], result["unresolved_nanos"])
            self.assertEqual(result["unresolved_nanos"] > 0, bool(allowance))
            self.assertEqual(len(result["received"]), int(bool(allowance)))
            self.assertEqual([p["judgment"] for p in result["rows"][0]["presentations"]], [None, None])
            self.assertEqual(result["rows"][0]["objective"], review.report(path)["objective"])

    def test_calibration_by_language_counts_current_same_presentation_votes_only(self):
        zh = self.example("research")
        self.vote(zh, "both good")
        self.vote(zh, "both poor", override=1)
        self.vote(zh, "both good", reviewer="second-v2")
        self.vote(zh, "both poor", swap=True)
        en = self.example("reminders")
        self.vote(en, "A better")
        self.vote(en, "B better", swap=True)
        mixed = self.example("query")
        self.vote(mixed, "unable to judge")
        before = review.report(zh)
        result = self.activate(study.grader_profile(self.reviews))
        self.assertTrue(result["complete"])
        self.assertTrue(result["advisory"])
        self.assertEqual(result["native_calibration"], "missing")
        self.assertEqual(result["resources"]["requests"], 6)
        attempts = [json.loads(path.read_bytes()) for path in self.out.glob("*-attempt.json")]
        self.assertEqual(len(attempts), 6)
        self.assertEqual({a["receipt"]["request_id"] for a in attempts}, set(result["received"]))
        for attempt in attempts:
            self.assertLessEqual(attempt["dispatch_ns"], attempt["first_frame_ns"])
            self.assertLessEqual(attempt["first_frame_ns"], attempt["finished_ns"])
        self.assertEqual(result["grader"]["model"]["snapshot"], "synthetic-2026-01-01")
        self.assertEqual(result["grader"]["version"], "grader-v1")
        by_language = result["by_language"]
        self.assertEqual(by_language["zh"]["preference"], dict(agree=2, disagree=1, abstain=0))
        self.assertTrue(by_language["zh"]["human_disagreement"])
        self.assertFalse(by_language["zh"]["swap_disagreement"])
        self.assertEqual(by_language["zh"]["ratings"]["expression"], dict(agree=6, disagree=0, unrated=0))
        self.assertEqual(by_language["zh"]["ratings"]["judgment"]["unrated"], 6)
        self.assertEqual(by_language["en"]["preference"], dict(agree=1, disagree=1, abstain=0))
        self.assertTrue(by_language["en"]["swap_disagreement"])
        self.assertEqual(by_language["zh-en"]["preference"], dict(agree=0, disagree=0, abstain=1))
        self.assertEqual(by_language["zh-en"]["reviewed"], 1)
        self.assertEqual(by_language["zh-en"]["planned"], 2)
        self.assertEqual(by_language["zh-en"]["graded"], 2)
        first = self.out / "summary.json"
        saved = first.read_bytes()
        self.out = self.root / "revision"
        revised = self.activate(study.grader_profile(self.reviews, version="grader-v2"))
        self.assertNotEqual(result["grader"]["prompt_sha256"], revised["grader"]["prompt_sha256"])
        self.assertEqual(revised["by_language"]["zh"]["preference"], dict(agree=1, disagree=2, abstain=0))
        for a, b in zip(result["rows"], revised["rows"], strict=True):
            self.assertEqual(a["pins"], b["pins"])
            self.assertEqual(a["records"], b["records"])
        self.assertEqual(first.read_bytes(), saved)
        self.assertEqual(review.report(zh), before)

    def test_cli_requires_explicit_review_activation_and_private_new_output(self):
        path = self.example("query")
        self.vote(path, "unable to judge")
        profile, preview = self.root / "profile.json", self.root / "plan.json"

        def cli(*args):
            return subprocess.run([sys.executable, "-BS", study.__file__, *args],
                                  capture_output=True, text=True, timeout=15)

        created = cli("--example-profile", profile, "--review", path, "--grader-version", "grader-v2")
        self.assertEqual(created.returncode, 0, created.stderr)
        manifest = plan.prepare(plan.read_json(profile))
        evidence.save(preview, manifest)
        args = ["--plan", preview, "--profile", profile, "--request-sha256", evidence.digest(manifest),
                "--expires-at", str(int(time.time()) + 1800), "--out", self.out]
        self.assertEqual(cli(*args).returncode, 2)
        self.assertFalse(self.out.exists())
        result = cli(*args, "--review", path)
        self.assertEqual(result.returncode, 0, result.stderr)
        summary = json.loads(result.stdout)
        self.assertEqual(summary["grader"]["version"], "grader-v2")
        self.assertEqual(self.out.stat().st_mode & 0o777, 0o700)
        self.assertEqual((self.out / "summary.json").stat().st_mode & 0o777, 0o400)
        self.assertEqual(cli(*args, "--review", path).returncode, 2)
        self.assertEqual(json.loads(cli("--recover", self.out).stdout), summary)
        snapshot = self.out / "summary.json"
        snapshot.chmod(0o600)
        snapshot.write_bytes(b'{')
        recovery = cli("--recover", self.out)
        self.assertEqual(recovery.returncode, 2)
        self.assertEqual(json.loads(recovery.stdout)["snapshot_gaps"], ["summary.json"])
        self.assertEqual(snapshot.read_bytes(), b'{')

    @unittest.skipUnless(runner.default_daemon().is_file(), "requires the Linux fixture Daemon")
    def test_product_rescore_and_review_never_dispatch_and_grading_keeps_original(self):
        source = self.root / "product"
        runner.run("conversation.casual-chat", 1, runner.default_daemon(), source)
        before = (source / "report.json").read_bytes()
        path = self.root / "review"
        self.reviews.append(path)
        with patch.object(metering, "simulated_text", side_effect=AssertionError("unexpected inference")) as send:
            review.prepare(path, runs=[source])
            self.vote(path, None)
            self.assertEqual(runner.rescore(source, 2)["verdicts"], ["pass"])
            self.assertEqual(runner.report(source)["verdicts"], ["insufficient_evidence"])
            original = review.report(path)["objective"]
            profile = study.grader_profile(self.reviews)
            plan.prepare(profile)
            send.assert_not_called()
        result = self.activate(profile)
        self.assertTrue(result["complete"])
        self.assertEqual(result["rows"][0]["objective"], original)
        self.assertEqual(result["by_language"]["en"]["ratings"]["expression"]["agree"], 1)
        self.assertIsNone(result["by_language"]["en"]["swap_disagreement"])
        self.assertEqual((source / "report.json").read_bytes(), before)

        # Identical scripted exchanges still represent two distinct presentations.
        other, pair = self.root / "second", self.root / "pair"
        runner.run("conversation.casual-chat", 2, runner.default_daemon(), other)
        review.prepare(pair, runs=[source, other])
        self.vote(pair, "both good")
        self.reviews, self.out = [pair], self.root / "swaps"
        result = self.activate(study.grader_profile(self.reviews))
        self.assertTrue(result["complete"])
        self.assertEqual(result["resources"]["retries"], 0)
        self.assertEqual(len(result["received"]), 2)

    def test_recovery_cannot_promote_a_changed_judgment_or_missing_receipt(self):
        path = self.example("research")
        self.vote(path, "both poor")
        result = self.activate(study.grader_profile(self.reviews))
        key = result["rows"][0]["trial_id"]
        finding = self.out / f"{key}-0-judgment.json"
        finding.unlink()
        evidence.save(finding, {"normalized": "both good"})
        (self.out / f"{key}-1-attempt.json").unlink()
        with patch.object(metering, "simulated_text", side_effect=AssertionError("unexpected retry")):
            recovered = study.recover(self.out)
        self.assertFalse(recovered["complete"])
        self.assertEqual(recovered["settled_nanos"], result["settled_nanos"])
        self.assertEqual([p["judgment"] for p in recovered["rows"][0]["presentations"]], [None, None])
        self.assertEqual(json.loads((self.out / "summary.json").read_bytes()), result)
