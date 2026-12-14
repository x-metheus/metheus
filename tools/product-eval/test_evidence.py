import unittest

from evidence import digest, reconcile


class CompletenessTest(unittest.TestCase):
    def setUp(self):
        self.manifest = {"version": 1, "run_id": "test", "planned": [{"trial_id": "a"}]}
        self.row = {"run_id": "test", "trial_id": "a", "status": "completed", "cleanup": "verified"}
        self.assessment = {"run_id": "test", "trial_id": "a", "evidence_sha256": digest(self.row), "verdict": "pass"}

    def test_zero_exit_cannot_hide_a_missing_trial(self):
        self.manifest["planned"].append({"trial_id": "b"})
        summary = reconcile(self.manifest, [self.row], [self.assessment])
        self.assertFalse(summary["complete"])
        self.assertEqual(summary["missing"], ["b"])
        self.assertEqual(summary["planned"], 2)
        self.assertEqual(summary["observed"], 1)

    def test_reconcile_both_id_sets_and_preserve_decisive_failures(self):
        failed = dict(self.assessment, verdict="fail")
        self.assertTrue(reconcile(self.manifest, [self.row], [failed])["complete"])
        for trials, scores in [
            ([self.row] * 2, [failed]),
            ([self.row, dict(self.row, trial_id="extra")], [failed]),
            ([self.row], [failed, failed]),
            ([self.row], [failed, dict(failed, trial_id="extra")]),
            ([dict(self.row, run_id="elsewhere")], [failed]),
            ([self.row], [dict(failed, evidence_sha256="stale")]),
        ]:
            with self.subTest(trials=trials, scores=scores):
                summary = reconcile(self.manifest, trials, scores)
                self.assertFalse(summary["complete"])
                self.assertTrue(summary["failed"])
