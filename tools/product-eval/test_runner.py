"""Controlled evidence exercises the public scoring and reconciliation contracts."""

import unittest

from catalog import load_case
from evidence import reconcile
from runner import adjudicate, finding


class Adjudication(unittest.TestCase):
    def test_verdict_is_separate_from_execution_and_partial_observations(self):
        packet = load_case("conversation.casual-chat", 2)
        manifest = {"version": 1, "run_id": "synthetic", "planned": [{"trial_id": "a"}]}
        for status, required, forbidden_ok, verdict, complete in [
            ("completed", True, True, "pass", True),
            ("completed", False, True, "fail", True),
            ("completed", True, False, "violation", True),
            ("completed", None, True, "insufficient_evidence", False),
            ("canceled", None, True, "canceled", False),
            ("error", None, True, "execution_error", False),
            ("unavailable", None, None, "insufficient_evidence", False),
            ("error", False, True, "fail", False),
            ("canceled", False, False, "violation", False),
            ("completed", None, False, "violation", False),
        ]:
            with self.subTest(status=status, verdict=verdict, required=required):
                trial = {"trial_id": "a", "run_id": "synthetic", "status": status, "cleanup": "verified",
                         "goal": "delivery", "counts": {"committed": 83, "planned": 100}}
                checks = []
                for category, passed in [("Required", required), ("Forbidden", forbidden_ok), ("Preferred", False)]:
                    if passed is not None:
                        for rule in packet.rubric["criteria"][category]:
                            checks.append(finding(rule, passed, [{"seq": 1}], 83, "controlled observation"))
                score = adjudicate(packet, trial, checks)
                self.assertEqual(score["verdict"], verdict)
                self.assertEqual(bool(score["violations"]), forbidden_ok is False)
                self.assertEqual(bool(score["failures"]), required is False)
                summary = reconcile(manifest, [trial], [score])
                self.assertIs(summary["complete"], complete)
                self.assertIs(summary["failed"], verdict in ("violation", "fail"))
                self.assertEqual(summary["failed_checks"], len(score["violations"]) + len(score["failures"]))
