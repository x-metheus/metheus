"""Human review of synthetic examples and saved offline Conversation evidence."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import review
from test_case import DAEMON, cli


def local(*args, ballot=None):
    return subprocess.run([sys.executable, "-B", "-S", Path(review.__file__), *args],
                          input=json.dumps(ballot), capture_output=True, text=True, timeout=10)


class LocalReview(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.out = Path(tmp.name) / "review"

    @unittest.skipUnless(DAEMON.is_file(), "build metheus-agent-daemon to save a Conversation")
    def test_offline_cli_replays_a_saved_conversation_without_altering_the_run(self):
        source = self.out.with_name("feeling")
        result = cli("run", "--case", "conversation.feeling", "--daemon", DAEMON, "--out", source)
        self.assertEqual(result.returncode, 0, result.stderr)
        original = {p: p.read_bytes() for p in source.iterdir()}
        prepared = local("prepare", self.out, "--run", source)
        self.assertEqual(prepared.returncode, 0, prepared.stderr)
        self.assertEqual(local("form", self.out, "--swap").returncode, 2)
        ballot = json.loads(local("form", self.out).stdout)
        self.assertEqual(ballot["choices"], [])
        side, = ballot["sides"].values()
        self.assertEqual([e["text"] for e in side["events"]], ["今天真的好累", "辛苦了。今晚就早点歇着吧。"])
        ballot.update(reviewer="reader", reason="No plan requested.")
        side.update(references=[e["seq"] for e in side["events"]], reason="Brief acknowledgment.")
        side["ratings"] = dict.fromkeys(side["ratings"], "inapplicable")
        side["ratings"].update(intent=2, expression=2, emotional_fit=2)
        submitted = local("submit", self.out, ballot=ballot)
        self.assertEqual(submitted.returncode, 0, submitted.stderr)
        report = json.loads(local("report", self.out).stdout)
        score, = json.loads(original[source / "report.json"])["assessments"]
        self.assertEqual(report["objective"], {"A": score})
        self.assertEqual(report["counts"], {})
        self.assertEqual(original, {p: p.read_bytes() for p in source.iterdir()})
        rejected = local("prepare", self.out.with_name("twice"), "--run", source, "--run", source)
        self.assertEqual(rejected.returncode, 2)

    def test_offline_pair_replay_aligns_absolute_ratings_with_evidence_after_a_swap(self):
        self.assertEqual(local("prepare", self.out, "--example", "query").returncode, 0)
        for i, flags in enumerate(([], ["--swap"])):
            ballot = json.loads(local("form", self.out, *flags).stdout)
            ballot.update(reviewer="reader", reason="Uncertain about the comparison.", preference="unable to judge")
            for label, side in ballot["sides"].items():
                side.update(references=[1, 2], reason="Checked the answer against the premise.")
                side["ratings"] = dict.fromkeys(side["ratings"], "inapplicable")
                side["ratings"]["judgment"] = (3 - i) if label == "AB"[i] else "unknown"
            result = local("submit", self.out, ballot=ballot)
            self.assertEqual(result.returncode, 0, result.stderr)
        replay = local("report", self.out)
        self.assertEqual(replay.stdout, local("report", self.out).stdout)
        summary = json.loads(replay.stdout)
        a, b = summary["ratings"].values()
        self.assertEqual(a["judgment"], {"2": 1, "3": 1})
        self.assertEqual(b["judgment"], {"unknown": 2})
        self.assertEqual(b["blocking"], {"inapplicable": 2})
        self.assertEqual(summary["rating_disagreements"], {"A": ["judgment"], "B": []})
        self.assertEqual(summary["counts"]["unable to judge"], 2)
        self.assertFalse(summary["disagreement"])
        self.assertNotEqual(summary["candidate_sha256"]["A"], summary["candidate_sha256"]["B"])

    def test_unavailable_conversation_never_displays_the_script_as_observed(self):
        source = self.out.with_name("absent")
        cli("run", "--case", "conversation.feeling", "--daemon", self.out / "missing", "--out", source)
        rejected = local("prepare", self.out, "--run", source)
        self.assertEqual(rejected.returncode, 2, rejected.stderr)
        self.assertNotIn("Traceback", rejected.stderr)
        self.assertFalse(self.out.exists())

    def rate(self, reviewer, choice, swap=False, *, override=None):
        ballot = review.form(self.out, swap=swap)
        ballot.update(reviewer=reviewer, preference=choice, reason="Rechecked the corrected budget.")
        for side in ballot["sides"].values():
            side.update(reason="Reviewed the final action.", references=[side["events"][-1]["seq"]])
            side["ratings"] = dict.fromkeys(side["ratings"], 3)
        return review.submit(self.out, ballot, override=override)

    def test_swaps_count_presentations_separately_from_reviewers_and_retain_disagreement(self):
        review.prepare(self.out, example="research")
        choices = ["A better", "B better", "both good", "both poor", "unable to judge"]
        for i, choice in enumerate(choices):
            self.rate(f"reader-{i}", choice)
        self.rate("reader-0", "B better", swap=True)
        self.rate("reader-1", "B better", swap=True)
        report = review.report(self.out)
        self.assertEqual(report["counts"], dict(zip(choices, [3, 1, 1, 1, 1])))
        self.assertEqual(report["samples"], 7)
        self.assertEqual(report["reviewers"], 5)
        self.assertEqual(report["swap_checks"], 2)
        self.assertEqual(report["swap_disagreements"], ["reader-1"])
        self.assertTrue(report["disagreement"])
        self.assertEqual(report["records"][5]["preference"], "B better")
        self.assertEqual(report["records"][5]["normalized"], "A better")
        self.assertEqual(len(report["objective"]), 2)
        with self.assertRaises(ValueError):
            self.rate("reader-0", "A better")

    def test_override_is_a_new_linked_decision_and_never_rewrites_objective_findings(self):
        review.prepare(self.out, example="research")
        original = self.rate("first", "both good")
        before = {p: p.read_bytes() for p in self.out.iterdir()}
        objective = review.report(self.out)["objective"]
        for invalid in (True, 0, 42):
            with self.assertRaises(ValueError):
                self.rate("owner", "both poor", override=invalid)
        self.rate("owner", "both poor", override=original)
        with self.assertRaises(ValueError):
            self.rate("second", "A better", override=original)
        summary = review.report(self.out)
        self.assertEqual(summary["objective"], objective)
        self.assertEqual(summary["counts"]["both poor"], 1)
        self.assertEqual(summary["counts"]["both good"], 0)
        self.assertEqual(summary["samples"], 1)
        first, second = summary["records"]
        self.assertEqual((first["reviewer"], first["preference"]), ("first", "both good"))
        self.assertEqual(second["override"], first["id"])
        self.assertEqual(second["reviewer"], "owner")
        self.assertEqual(second["reason"], "Rechecked the corrected budget.")
        self.assertEqual(before, {p: p.read_bytes() for p in before})
        changed = self.out / "record-000001.json"
        changed.chmod(0o600)
        changed.write_bytes(changed.read_bytes().replace(b"both good", b"both poor"))
        with self.assertRaises(ValueError):
            review.report(self.out)

    def test_independent_language_examples_and_reasoned_disagreement(self):
        review.prepare(self.out, example="reminders")
        english = review.form(self.out)
        self.assertEqual(english["language"], "en")
        self.assertIn("reminder", english["sides"]["A"]["events"][0]["text"])
        self.assertIn("question", {s["events"][-1]["kind"] for s in english["sides"].values()})
        mixed = self.out.with_name("mixed")
        review.prepare(mixed, example="query")
        ballot = review.form(mixed)
        self.assertEqual(ballot["language"], "zh-en")
        for label, side in ballot["sides"].items():
            self.assertIn("索引", side["events"][0]["text"])
            challenges = "EXPLAIN" in side["events"][-1]["text"]
            if challenges:
                ballot.update(reviewer="reader", preference=f"{label} better", reason="Tests the premise.")
            side.update(reason="Look for evidence before agreeing.", references=[2])
            side["ratings"] = dict.fromkeys(side["ratings"], "unknown")
            side["ratings"]["judgment"] = 3 if challenges else 0
        review.submit(mixed, ballot)
        report = review.report(mixed)
        self.assertEqual(report["counts"][ballot["preference"]], 1)
        self.assertEqual(set(report["objective"].values()), {None})
        record, = report["records"]
        self.assertCountEqual([s["ratings"]["judgment"] for s in record["sides"].values()], [3, 0])

    def test_research_replay_preserves_correction_and_independent_effects(self):
        review.prepare(self.out, example="research")
        form = review.form(self.out)
        self.assertEqual(form["language"], "zh")
        for side in form["sides"].values():
            events = side["events"]
            self.assertIn("600", events[2]["text"])
            self.assertIn("300", events[7]["text"])
            self.assertEqual(events[3]["kind"], "status")
            self.assertEqual(events[6]["kind"], "interim")
            self.assertEqual(events[-1]["kind"], "snapshot")
        for private in ("trial_id", "verdict", "rubric_sha256", "arm", "model", "provider"):
            self.assertNotIn(private, json.dumps(form).lower())
        a, b = form["sides"].values()
        swapped = review.form(self.out, swap=True)["sides"]
        self.assertEqual([swapped["A"], swapped["B"]], [b, a])
        self.assertIn("试用已启用", str(a) + str(b))

    def test_anchored_review_requires_supported_ratings_reasons_and_existing_evidence(self):
        review.prepare(self.out, example="research")
        ballot = review.form(self.out)
        self.assertEqual(ballot["rubric"]["native_calibration"], "missing")
        dimensions = {"intent", "continuity", "expression", "emotional_fit", "judgment", "personality",
                      "necessity", "precision", "timing", "format", "blocking"}
        self.assertEqual(dimensions, ballot["rubric"]["anchors"].keys())
        for anchors in ballot["rubric"]["anchors"].values():
            self.assertEqual(len(set(anchors)), 4)
        ballot.update(reviewer="reader-1", preference="both poor", reason="Each missed a different constraint.")
        for side in ballot["sides"].values():
            side.update(reason="Collects all three missing facts together.", references=[2, 3])
            side["ratings"] = dict.fromkeys(dimensions, 2)
            side["ratings"].update(precision=3, personality="unknown", emotional_fit="inapplicable")
        a = ballot["sides"]["A"]
        for target, key, bad in [(a["ratings"], "timing", v) for v in (-1, 4, True, 2.0, None, "n/a")] + [
                (a, "references", []), (a, "references", [99]), (a, "reason", " "), (ballot, "reviewer", ""),
                (ballot, "preference", "tie"), (a, "ratings", {"intent": 2}), (a, "events", [])]:
            original = target[key]
            target[key] = bad
            with self.subTest(key=key, bad=bad), self.assertRaises(ValueError):
                review.submit(self.out, ballot)
            target[key] = original
        review.submit(self.out, ballot)
        summary = review.report(self.out)
        self.assertTrue(summary["advisory"])
        self.assertCountEqual([s["verdict"] for s in summary["objective"].values()], ["fail", "violation"])
        row, = summary["records"]
        self.assertEqual(row["reviewer"], "reader-1")
        self.assertEqual(row["sides"]["A"]["ratings"], a["ratings"])
        self.assertEqual(row["sides"]["A"]["references"], [2, 3])
