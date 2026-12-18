"""Simulated study admission and recovery. No Provider or credentials required."""

from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest.mock import patch

import accounting
import budget
import plan


def receipt(name, amount, *, inputs=3, outputs=1):
    return {"request_id": name, "provider": "openai", "model": "synthetic",
            "usage": {"input_tokens": inputs, "output_tokens": outputs},
            "bill": {"nanos": amount, "currency": "USD", "source": "simulated-peer"}}


class StudyBudget(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.path = Path(directory.name) / "study.db"
        self.profile = json.loads((Path(__file__).parent / "fixtures/study.json").read_bytes())
        self.profile["limits"].update(spend_nanos=10, concurrency=3)
        for arm in self.profile["arms"]:
            for role in ("observation", "grader"):
                arm["roles"][role] = dict(arm["roles"]["main"], temperature=1)

    def start(self, **limits):
        self.manifest = plan.prepare({**self.profile, "limits": self.profile["limits"] | limits})
        self.trial, self.other = [t["trial_id"] for t in self.manifest["planned"][:2]]
        return budget.Ledger.create(self.path, self.manifest)

    def reserve(self, ledger, name, amount, role="main", **options):
        bounds = dict(input_tokens=4, output_tokens=2, seconds=1, turns=1, tool_calls=0)
        ledger.reserve(name, options.pop("trial_id", self.trial), role, spend_nanos=amount, **(bounds | options))

    def test_grader_ticket_cannot_dispatch_after_source_drift_but_recovery_can_close_it(self):
        ledger = self.start()
        self.reserve(ledger, "grade", 1, "grader")
        with patch.object(plan, "file_digest", return_value="0" * 64):
            with self.assertRaises(budget.Refused):
                with ledger.dispatch("grade"):
                    self.fail("stale runner dispatched")
            state = budget.Ledger.recover_saved(self.path, self.manifest)
            self.assertNotIn("received_ns", state["attempts"][0])
            self.assertEqual(state["stop"]["reason"], "recovery")

    def test_reconcile_one_study_snapshot_even_when_receipts_arrive_late(self):
        ledger = self.start()
        self.reserve(ledger, "answer", 4)
        answer = receipt("answer", 3)
        ledger.settle("answer", answer)
        self.reserve(ledger, "grade", 1, "grader")
        ledger.settle("grade", receipt("grade", 1))
        self.reserve(ledger, "unused", 1)
        ledger.release("unused", unsent_proof="offline-check")
        self.reserve(ledger, "memory", 3, "observation")
        ledger.mark_unresolved("memory")
        snapshot = ledger.snapshot()
        result = accounting.summarize(self.manifest, [], [], [answer], ledger=snapshot)
        self.assertEqual(result["study"]["known_nanos"], 4)
        self.assertEqual(result["study"]["reserved_nanos"], 3)
        self.assertEqual(result["study"]["unresolved_nanos"], 3)
        self.assertIsNone(result["study"]["total_nanos"])
        self.assertEqual(result["requests"]["answer"]["input_tokens"], 3)
        self.assertEqual(result["tasks"][self.trial]["request_ids"], ["answer", "memory"])
        self.assertEqual(result["overhead"]["total_nanos"], 1)
        self.assertEqual(result["requests"]["grade"]["billing"], "reconciled_bill")
        for bad in ([receipt("answer", 2)], [receipt("other", 2)], [receipt("memory", 2)]):
            with self.assertRaises(ValueError):
                accounting.summarize(self.manifest, [], [], bad, ledger=snapshot)
        with self.assertRaises(ValueError):
            accounting.summarize(self.manifest, [], [], [], ledger=dict(snapshot, manifest_sha256="other"))
        ledger.settle("memory", receipt("memory", 2))
        settled = accounting.summarize(self.manifest, [], [], ledger=ledger.snapshot())
        self.assertEqual(settled["study"]["total_nanos"], 6)
        self.assertEqual(settled["study"]["reserved_nanos"], 0)
        self.assertEqual(settled["tasks"][self.trial]["total_nanos"], 5)

    def test_numeric_receipt_ids_cannot_match_text_attempts(self):
        ledger = self.start()
        self.reserve(ledger, "1", 3)
        with self.assertRaises(ValueError):
            ledger.settle(1, receipt(1, 1))
        self.assertEqual(ledger.snapshot()["reserved_nanos"], 3)

    def test_a_broken_upper_bound_records_the_real_bill_and_stops_further_admission(self):
        ledger = self.start()
        self.reserve(ledger, "underestimated", 2)
        ledger.settle("underestimated", receipt("underestimated", 3, outputs=4))
        reopened = budget.Ledger(self.path, self.manifest)
        report = reopened.snapshot()
        self.assertEqual(report["settled_nanos"], 3)
        self.assertEqual(report["resources"]["output_tokens"], 4)
        with self.assertRaisesRegex(budget.Refused, "bound"):
            self.reserve(reopened, "would-fit", 1)

    def test_preview_with_unknown_limits_cannot_create_an_executable_ledger(self):
        for key in plan.LIMITS:
            with self.subTest(key=key), self.assertRaisesRegex(budget.Refused, key):
                self.start(**{key: None})
        self.assertFalse(self.path.exists())

    def test_workers_cannot_replace_or_expand_the_original_scope(self):
        ledger = self.start()
        self.manifest["profile"]["limits"]["spend_nanos"] = 11
        with self.assertRaises(ValueError):
            budget.Ledger(self.path, self.manifest)
        replacement = plan.prepare(self.manifest["profile"])
        with self.assertRaises(FileExistsError):
            budget.Ledger.create(self.path, replacement)
        with self.assertRaisesRegex(budget.Refused, "mismatch"):
            self.reserve(budget.Ledger(self.path, replacement), "changed", 11)
        with self.assertRaisesRegex(budget.Refused, "spend_nanos"):
            self.reserve(ledger, "changed", 11)

    def test_monitor_can_check_authority_during_peer_dispatch(self):
        ledger = self.start()
        self.reserve(ledger, "worker", 1, "observation")
        with ThreadPoolExecutor(1) as pool, ledger.dispatch("worker"):
            # The monitor reads committed authority while the peer records its receipt.
            self.assertTrue(pool.submit(ledger.active, self.trial).result(timeout=2))
        ledger.cancel()
        self.assertFalse(ledger.active(self.trial))
        with self.assertRaises(budget.Refused):
            with ledger.dispatch():
                self.fail("dispatch after cancellation")

    def test_blocked_cancellation_stops_a_reopened_process_and_preserves_the_first_cause(self):
        ledger = self.start()
        self.reserve(ledger, "ticket", 4)
        worker = budget.Ledger(self.path, self.manifest)
        started = ledger.snapshot()["started_ns"]
        sibling = budget.Ledger.create(self.path.with_name("other.db"), self.manifest, clock_ns=lambda: started)
        with ledger.dispatch():
            with self.assertRaises(budget.WriterTimeout):
                worker.cancel("disconnect")
            child = subprocess.run([sys.executable, "-B", "-c", """
import budget, json, sys
ledger = budget.Ledger(sys.argv[1], json.load(sys.stdin))
print(ledger.active(sys.argv[2]))
try:
    ledger.cancel("operator")
except budget.WriterTimeout:
    pass
""", self.path, self.trial], cwd=Path(__file__).parent, input=json.dumps(self.manifest),
                                   text=True, capture_output=True, timeout=5)
            self.assertEqual(child.returncode, 0, child.stderr)
            self.assertEqual(child.stdout.strip(), "False")
        with self.assertRaisesRegex(budget.Refused, "stopped"), worker.dispatch("ticket"):
            self.fail("existing ticket reached the peer")
        with self.assertRaisesRegex(budget.Refused, "stopped"), ledger.session(self.trial):
            self.fail("started a new session")
        with self.assertRaisesRegex(budget.Refused, "stopped"):
            self.reserve(worker, "new", 1)
        ledger.settle("ticket", receipt("ticket", 2))
        state = ledger.recover()
        self.assertEqual(state["stop"]["reason"], "disconnect")
        self.assertEqual(state["stop"]["pending"], ["ticket"])
        self.assertEqual((state["settled_nanos"], state["reserved_nanos"]), (2, 0))
        self.assertTrue(sibling.active(self.trial))

    def test_operator_can_commit_cancellation_while_monitor_reads(self):
        operator = self.start()
        now = operator.snapshot()["started_ns"]
        reading, resume = threading.Event(), threading.Event()

        def clock():
            reading.set()
            if not resume.wait(2):
                self.fail("monitor was never released")
            return now

        monitor = budget.Ledger(self.path, self.manifest, clock_ns=clock)
        with ThreadPoolExecutor(1) as pool:
            check = pool.submit(monitor.active, self.trial)
            try:
                self.assertTrue(reading.wait(2))
                operator.cancel()
            finally:
                resume.set()
            check.result()
        self.assertFalse(monitor.active(self.trial))
        self.assertEqual(operator.snapshot()["stop"]["reason"], "operator")

    def test_wall_time_counts_overlapping_attempts_once_and_reopening_does_not_reset_clocks(self):
        now = 0
        manifest = plan.prepare(self.profile | {"limits": self.profile["limits"] | {"seconds": 10, "task_seconds": 5}})
        ledger = budget.Ledger.create(self.path, manifest, clock_ns=lambda: now)
        self.trial, self.other = [t["trial_id"] for t in manifest["planned"][:2]]
        now = 2_000_000_000
        self.reserve(ledger, "first", 1, seconds=5)
        self.reserve(ledger, "second", 1, "observation", seconds=5)
        self.assertEqual(ledger.snapshot()["attempts"][0]["deadline_ns"], 7_000_000_000)
        now = 6_000_000_001
        recovered = budget.Ledger(self.path, manifest, clock_ns=lambda: now)
        with self.assertRaisesRegex(budget.Refused, "task_seconds"):
            self.reserve(recovered, "too-late", 1)
        with self.assertRaisesRegex(budget.Refused, "seconds"):
            self.reserve(recovered, "also-too-late", 1, trial_id=self.other, seconds=4)
        with self.assertRaisesRegex(budget.Refused, "seconds"):
            self.reserve(recovered, "no-deadline", 1, trial_id=self.other, seconds=0)
        self.reserve(recovered, "fits", 1, trial_id=self.other, seconds=3)
        self.assertTrue(recovered.active(self.trial))
        now = 7_000_000_000
        self.assertFalse(recovered.active(self.trial))
        self.assertEqual(ledger.snapshot()["stop"]["reason"], "timeout")

    def test_settlement_reclaims_only_confirmed_capacity_and_never_refunds_requests(self):
        ledger = self.start(concurrency=1, requests=2, tokens=11)
        self.reserve(ledger, "first", 4)
        ledger.settle("first", receipt("first", 1, inputs=None))
        self.assertEqual(ledger.snapshot()["resources"]["tokens"], 5)
        self.reserve(ledger, "second", 4)
        ledger.settle("second", receipt("second", 2))
        with self.assertRaisesRegex(budget.Refused, "requests"):
            self.reserve(ledger, "third", 1, input_tokens=1, output_tokens=1)

    def test_study_limits_cross_trial_and_arm_boundaries_but_task_limits_do_not(self):
        for key, cap in (("requests", 1), ("tokens", 11), ("output_tokens", 3), ("input_tokens", 7),
                         ("turns", 1), ("tool_calls", 1), ("concurrency", 1),
                         ("task_turns", 1), ("task_tool_calls", 1)):
            with self.subTest(key=key):
                self.path = self.path.with_name(key + ".db")
                ledger = self.start(**{key: cap})
                self.reserve(ledger, "foreground", 1, tool_calls=1)
                ledger.mark_unresolved("foreground")
                local = key.startswith("task_")
                with self.assertRaisesRegex(budget.Refused, key):
                    self.reserve(ledger, "background", 1, "observation", tool_calls=1,
                                 trial_id=self.trial if local else self.other)
                if local:
                    self.reserve(ledger, "elsewhere", 1, trial_id=self.other, tool_calls=1)

    def test_retry_needs_a_distinct_attempt_and_shared_retry_authority(self):
        ledger = self.start(retries=1)
        self.reserve(ledger, "first", 4)
        ledger.mark_unresolved("first")
        for name, options in (("first", {}), ("", {}), ("again", {"retry_of": "unknown"}),
                              ("again", {"retry_of": "first", "trial_id": self.other}),
                              ("again", {"retry_of": "first", "role": "observation"})):
            with self.subTest(name=name, options=options), self.assertRaises(budget.Refused):
                self.reserve(ledger, name, 1, **options)
        self.reserve(ledger, "again", 4, retry_of="first")
        with self.assertRaisesRegex(budget.Refused, "retries"):
            self.reserve(ledger, "third", 1, retry_of="again")
        report = ledger.snapshot()
        self.assertEqual(report["remaining_nanos"], 2)
        self.assertEqual(report["attempts"][1]["retry_of"], "first")

    def test_invalid_or_unknown_bounds_and_unplanned_roles_never_authorize_a_send(self):
        for arm in self.profile["arms"]:
            arm["roles"]["grader"]["pricing_fixture"] = None
        ledger = self.start()
        for bound in (None, -1, False, 0.1, "3"):
            with self.subTest(bound=bound), self.assertRaisesRegex(budget.Refused, "spend_nanos"):
                self.reserve(ledger, "unknown", bound)
        for key in ("input_tokens", "output_tokens", "seconds", "turns", "tool_calls"):
            with self.subTest(key=key), self.assertRaisesRegex(budget.Refused, key):
                self.reserve(ledger, "unknown", 1, **{key: None})
        for options in ({"role": "grader"}, {"role": "tool"}, {"trial_id": "other"}, {"output_tokens": 257}):
            with self.subTest(options=options), self.assertRaises(budget.Refused):
                self.reserve(ledger, "invalid", 1, **options)
        self.assertEqual(ledger.snapshot()["attempts"], [])

    def test_only_proof_of_no_send_releases_a_hold_and_cannot_undo_a_bill(self):
        ledger = self.start()
        self.reserve(ledger, "held", 10)
        ledger.mark_unresolved("held")
        for missing in (None, " ", False):
            with self.assertRaises(ValueError):
                ledger.release("held", unsent_proof=missing)
        self.assertEqual(ledger.snapshot()["remaining_nanos"], 0)
        ledger.release("held", unsent_proof="peer-check-12")
        report = ledger.snapshot()
        self.assertEqual((report["remaining_nanos"], report["settled_nanos"], report["unresolved_nanos"]), (10, 0, 0))
        self.assertEqual(report["attempts"][0]["unsent_proof"], "peer-check-12")
        self.reserve(ledger, "sent", 10)
        ledger.settle("sent", receipt("sent", 5))
        with self.assertRaises(ValueError):
            ledger.release("sent", unsent_proof="unrelated")
        self.assertEqual(ledger.snapshot()["remaining_nanos"], 5)

    def test_lost_reply_keeps_liability_until_a_confirmed_late_receipt(self):
        ledger = self.start()
        self.reserve(ledger, "lost", 7)
        ledger.mark_unresolved("lost")
        self.reserve(ledger, "concurrent", 3, "observation")
        recovered = budget.Ledger(self.path, self.manifest)
        with self.assertRaisesRegex(budget.Refused, "spend_nanos"):
            self.reserve(recovered, "excess", 1)
        missing = receipt("lost", 2)
        del missing["bill"]
        for bad in (missing, receipt("wrong", 2), dict(receipt("lost", 2), model="other"),
                    dict(receipt("lost", 2), bill={"currency": "EUR", "source": "peer", "nanos": 2})):
            with self.assertRaises(ValueError):
                recovered.settle("lost", bad)
        report = recovered.snapshot()
        self.assertEqual((report["reserved_nanos"], report["unresolved_nanos"], report["remaining_nanos"]), (10, 7, 0))
        with ThreadPoolExecutor(2) as pool:
            list(pool.map(lambda worker: worker.settle("lost", receipt("lost", 2)), (ledger, recovered)))
        with self.assertRaises(ValueError):
            ledger.settle("lost", receipt("lost", 1))
        report = ledger.snapshot()
        self.assertEqual((report["settled_nanos"], report["unresolved_nanos"], report["remaining_nanos"]), (2, 0, 5))

    def test_two_workers_share_the_last_capacity_before_either_dispatches(self):
        ledger = self.start()
        race = threading.Barrier(2, timeout=10)

        def worker(name):
            local = budget.Ledger(self.path, self.manifest)
            race.wait()
            try:
                self.reserve(local, name, 7)
            except budget.Refused:
                sent = False
            else:
                sent = True
            return sent, local.snapshot()["remaining_nanos"]

        with ThreadPoolExecutor(2) as pool:
            results = list(pool.map(worker, ("left", "right")))
        self.assertCountEqual(results, [(True, 3), (False, 3)])
        self.assertEqual(ledger.snapshot()["reserved_nanos"], 7)

    def test_overlapping_observer_settles_once_and_crash_preserves_the_last_unit(self):
        ledger = self.start()
        self.reserve(ledger, "foreground", 7)
        self.reserve(ledger, "observer", 3, "observation")
        for _ in range(2):
            ledger.settle("observer", receipt("observer", 2))
        child = subprocess.run([sys.executable, "-B", "-c", """
import budget, json, os, sys
ledger = budget.Ledger(sys.argv[1], json.load(sys.stdin))
ledger.reserve('interrupted', sys.argv[2], 'main', spend_nanos=1, input_tokens=2,
               output_tokens=1, seconds=1, turns=0, tool_calls=0)
os._exit(23)
""", self.path, self.trial], cwd=Path(__file__).parent, input=json.dumps(self.manifest),
                               text=True, capture_output=True, timeout=10)
        self.assertEqual(child.returncode, 23, child.stderr)
        recovered = budget.Ledger(self.path, self.manifest)
        report = recovered.snapshot()
        self.assertEqual((report["settled_nanos"], report["reserved_nanos"], report["remaining_nanos"]), (2, 8, 0))
        self.assertEqual([(a["attempt_id"], a["role"], a["status"]) for a in report["attempts"]], [
            ("foreground", "main", "reserved"), ("observer", "observation", "settled"),
            ("interrupted", "main", "reserved")])
        with self.assertRaisesRegex(budget.Refused, "spend_nanos"):
            self.reserve(recovered, "assessment", 1, "grader")
