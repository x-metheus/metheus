import unittest

from acceptance_audit import charges


class PeerReconciliation(unittest.TestCase):
    def test_reprice_peer_bytes_and_reject_duplicate_or_conflicting_receipts(self):
        peer = dict(attempt_id='a', trial_id='trial', role='main', input_bytes=5, output_bytes=1)
        attempt = dict(peer, evidence='saved', received_ns=1, charge_nanos=6000, status='settled')
        summary = dict(missing_attempt_evidence=[], received=['a'], resources=dict(requests=1),
                       settled_nanos=6000, unresolved_nanos=0)
        self.assertEqual(charges('core', summary, [peer], [attempt], set()), (6000, 0))
        for change in (dict(charge_nanos=5999), dict(role='grader'), dict(status='unresolved')):
            with self.assertRaises(ValueError):
                charges('core', summary, [peer], [dict(attempt, **change)], set())
        with self.assertRaises(ValueError):
            charges('core', summary, [peer], [attempt], {'a'})
        hold = dict(attempt, status='unresolved', spend_nanos=8000)
        summary.update(settled_nanos=0, unresolved_nanos=8000)
        self.assertEqual(charges('stall', summary, [peer], [hold], set()), (0, 8000))
