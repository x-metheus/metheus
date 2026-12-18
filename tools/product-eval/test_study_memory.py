"""Synthetic notebook studies through explicit activation and saved evidence."""

from concurrent.futures import ThreadPoolExecutor
import json
from threading import Event
from pathlib import Path
from types import SimpleNamespace
import sys
import tempfile
import time
import unittest

import budget
import cases_compression
import catalog
import evidence
from memory_observations import MemoryRequests
import plan
import runner
import study
import study_memory
import study_report
from workload import file_digest


DAEMON = runner.default_daemon().resolve()
LINUX_DAEMON = sys.platform == "linux" and DAEMON.is_file()


class MemoryStudy(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.out = Path(work.name) / "run"

    def run_study(self, profile):
        manifest = plan.prepare(profile)
        return study.run(manifest, approved=profile, request_sha256=evidence.digest(manifest),
                         expires_at=int(time.time()) + 1800, daemon=DAEMON,
                         daemon_sha256=file_digest(DAEMON) if LINUX_DAEMON else None, out=self.out)

    def test_overlapping_worker_callbacks_keep_their_own_finish(self):
        first, second = Event(), Event()

        class Overlap(list):
            def append(self, call):
                super().append(call)
                if call["kind"] == "observer":
                    first.set()
                    second.wait(0.25)
                else:
                    second.set()

        events = []
        requests = MemoryRequests(lambda channel, kind, **row: events.append((kind, row)))
        requests.origin = 100.0  # Keep the synthetic finish offsets exactly representable.
        requests.calls = Overlap()
        call = dict(turn=None, model="scripted-model", started=requests.origin, observation_ranges=[],
                    raw={}, observations={}, raw_history_bytes=0, observation_section_bytes=0,
                    wire_input_tokens_estimate=10)
        with ThreadPoolExecutor(2) as pool:
            observer = pool.submit(requests, "request", dict(call, kind="observer", attempt_id="a",
                                                            finished=requests.origin + 3))
            self.assertTrue(first.wait(2))
            main = pool.submit(requests, "request", dict(call, kind="main", attempt_id="b",
                                                        finished=requests.origin + 1))
            main.result()
            observer.result()
        requests.finish()
        finishes = {e["request_id"]: (e["role"], e["finished_s"]) for k, e in events if k == "provider_finish"}
        self.assertEqual({e["attempt_id"]: finishes[e["request_id"]] for k, e in events if k == "memory_request"},
                         {"a": ("observer", 3), "b": ("main", 1)})

    def test_worker_roles_are_explicit_and_cannot_be_combined_with_other_treatments(self):
        for change in ("reflection", "observation", "permission", "alias", "user", "capability", "sampling"):
            with self.subTest(change=change):
                profile = study_memory.matrix_profile()
                roles = profile["arms"][0]["roles"]
                if change in ("reflection", "observation"):
                    del roles[change]
                elif change == "permission":
                    profile["recipients"]["reflection"]["data"] = ["synthetic-intent"]
                elif change == "alias":
                    roles["observation"]["recipient"] = "main"
                elif change == "user":
                    profile["controls"]["user"] = "model"
                elif change == "capability":
                    profile["capabilities"].remove("reflection")
                else:
                    roles["reflection"]["temperature"] = 0
                plan.prepare(profile)
                with self.assertRaises(budget.Refused):
                    study.authorize(profile)
                self.assertFalse(self.out.exists())

    def test_frozen_policy_rejects_undeclared_drift_or_partial_pins(self):
        profile = study_memory.example_profile()
        plan.prepare(profile)
        candidate = profile["arms"][1]["memory_policy"]
        candidate["message_tokens"] = 1600
        with self.assertRaisesRegex(ValueError, "exact arm differences"):
            plan.prepare(profile)
        del candidate["message_tokens"]
        with self.assertRaises(ValueError):
            plan.prepare(profile)

    @unittest.skipUnless(LINUX_DAEMON, "requires the Linux fixture Daemon")
    def test_unsupported_policy_and_language_are_unavailable_without_dispatch(self):
        profile = study_memory.example_profile()
        for arm in profile["arms"]:
            arm["memory_policy"]["batch_tokens"] += 1
        profile["languages"] = ["en", "ja"]
        summary = self.run_study(profile)
        self.assertFalse(summary["complete"])
        self.assertEqual(summary["received"], [])
        self.assertEqual({row["status"] for row in summary["rows"]}, {"unavailable"})
        self.assertEqual({r["reasons"][0] for r in summary["rows"]},
                         {"unsupported notebook thresholds", "missing reviewed notebook case or language"})

    @unittest.skipUnless(LINUX_DAEMON, "requires the Linux fixture Daemon")
    def test_worker_budget_exhaustion_leaves_gaps_and_recovery_cannot_invent_measurements(self):
        profile = study_memory.matrix_profile()
        profile["limits"]["requests"] = 3
        summary = self.run_study(profile)
        self.assertFalse(summary["complete"])
        self.assertEqual(summary["stop"]["reason"], "exhausted")
        # The next main request can exhaust admission before the concurrent Observer's
        # reserved ticket reaches the peer. Reconcile actual receipts, never count a hold as a send.
        attempts = budget.Ledger(self.out / "study.db", plan.prepare(profile)).snapshot()["attempts"]
        self.assertEqual(len(attempts), 3)
        self.assertIn(len(summary["received"]), (2, 3))
        self.assertCountEqual(summary["received"], [a["attempt_id"] for a in attempts if "received_ns" in a])
        row, = summary["rows"]
        self.assertIn("corrected", row["memory"]["missing"])
        self.assertNotIn("corrected", row["memory"]["scenarios"])
        self.assertEqual(study.recover(self.out)["rows"], summary["rows"])

    @unittest.skipUnless(LINUX_DAEMON, "requires the Linux fixture Daemon")
    def test_final_reflection_settles_after_the_foreground_history_finishes(self):
        manifest = plan.prepare(study_memory.matrix_profile())
        ledger = budget.Ledger.create(self.out.with_suffix(".db"), manifest)
        context = SimpleNamespace(ledger=ledger, planned=manifest["planned"][0])
        packet = catalog.load_case(cases_compression.SMALLER)
        spec = next(spec for spec in study_memory.controls() if spec.name == "batch")
        trial = {"counts": {"committed": 0}}
        held, foreground, interrupted = Event(), Event(), Event()
        attempts = []

        def record(channel, kind, **row):
            if kind == "worker_input" and row["role"] == "reflector" and trial["counts"]["committed"] >= spec.count:
                # The private Bot committed once before the notebook. Hold only the final turn's
                # real peer reply across foreground completion, well inside its ticket deadline.
                held.set()
                foreground.wait(2)
                interrupted.wait(0.25)
            elif kind == "ledger":
                self.assertTrue(held.wait(2))
                foreground.set()
            elif kind == "attempt":
                attempts.append(row)
                if row["outcome"] != "completed":
                    interrupted.set()

        cases_compression.history(packet, DAEMON, record, trial, spec,
                                  controlled=lambda *args: study_memory.endpoint(context, *args))
        self.assertTrue(foreground.is_set())
        state = ledger.snapshot()
        self.assertIsNone(state["stop"])
        self.assertEqual(state["sessions"][0]["cleanup"], "reclaimed")
        self.assertCountEqual([a["attempt_id"] for a in state["attempts"]],
                              [a["attempt_id"] for a in attempts if a["status"] == "settled" and a["receipt"]["usage"]])

    @unittest.skipUnless(LINUX_DAEMON, "requires the Linux fixture Daemon")
    def test_diagnostic_matches_histories_and_checks_policy_at_the_wire(self):
        summary = self.run_study(study_memory.matrix_profile())
        self.assertTrue(summary["complete"], summary["rows"])
        self.assertFalse(summary["failed"])
        row, = summary["rows"]
        matrix = row["memory"]
        self.assertEqual(matrix["missing"], [])
        self.assertFalse(matrix["causal_attribution"])
        self.assertEqual(matrix["billing"]["settled"], len(summary["received"]))
        _, _, trial, _, events = runner.original_assessment(self.out / row["trial_id"])
        self.assertEqual(trial["counts"], dict(planned=155, committed=155))
        self.assertCountEqual([e["attempt_id"] for e in events if e["kind"] == "memory_request"], summary["received"])
        self.assertEqual(sum(e["kind"] == "provider_finish" and e["finished_s"] is not None for e in events),
                         len(summary["received"]))
        for e in events:
            if e["kind"] == "memory_request":
                self.assertIsNone(e["provider_usage"])
                self.assertGreater(e["wire_input_tokens_estimate"], 0)
        controls = matrix["scenarios"]
        for value, raw in ((149999, 16000), (150000, 60000), (150001, 60000)):
            for name, expected in (("defaults", raw), ("fixed", 60000)):
                control = controls[f"{name}-{value + 8192}"]
                self.assertEqual(control["derived_input"], value)
                self.assertEqual(control["policy"]["message_tokens"], expected)
        paths = {"large": [149999, 149999], "small": [4725, 4725],
                 "down": [149999, 4725], "up": [4725, 149999]}
        for name, sizes in paths.items():
            self.assertEqual(controls[name]["capacities"], sizes)
            self.assertEqual(controls[name]["history_sha256"], controls["large"]["history_sha256"])
            self.assertEqual(controls[name]["policy"], controls["large"]["policy"])
            self.assertEqual(controls[name]["loss"], [])
            self.assertEqual(controls[name]["duplicates"], [])
        for name, threshold in (("raw", "message_tokens"), ("batch", "batch_tokens"),
                                ("tail", "retain_tokens"), ("reflection", "reflection_tokens")):
            self.assertEqual([key for key, value in controls["large"]["policy"].items()
                              if controls[name]["policy"][key] != value], [threshold])
            self.assertEqual(controls[name]["history_sha256"], controls["large"]["history_sha256"])
        for name, prepared, injected in (("before-preparation", False, False), ("prepared", True, False),
                                         ("included", True, True), ("restarted", True, True)):
            self.assertEqual(controls[name]["prepared"], prepared)
            self.assertEqual(controls[name]["injected"], injected)
        self.assertTrue(controls["restarted"]["restarted"])
        self.assertIn("station-current", controls["corrected"]["facts"])
        self.assertNotIn("station-old", controls["corrected"]["facts"])
        self.assertIn("irrelevant", controls["irrelevant"]["facts"])
        self.assertNotIn("unknown", controls["unknown"]["facts"])
        self.assertEqual(study_report.read(self.out)["source_summary"]["rows"], summary["rows"])

        # The observer and reflector use product labels distinct from their billing roles.
        for name in ("study.json", "summary.json"):
            (self.out / name).unlink()
        report = self.out / row["trial_id"] / "report.json"
        report.chmod(0o600)
        report.write_bytes(b'{"trials":')
        recovered = study.recover(self.out)
        self.assertFalse(recovered["complete"])
        self.assertEqual(recovered["missing_attempt_evidence"], [])
        self.assertEqual(recovered["settled_nanos"], summary["settled_nanos"])
        sample, = study_report.read(self.out)["samples"].values()
        self.assertEqual(sample["events"], events)
        self.assertIsNone(sample["assessment"])

    @unittest.skipUnless(LINUX_DAEMON, "requires the Linux fixture Daemon")
    def test_paired_batch_treatment_uses_the_actual_switch_and_both_metered_workers(self):
        profile = study_memory.example_profile()
        self.assertEqual(profile["differences"], ["memory_policy.batch_tokens"])
        summary = self.run_study(profile)
        self.assertTrue(summary["complete"], summary["rows"])
        self.assertFalse(summary["failed"])
        self.assertEqual(len(summary["rows"]), 6)
        attempts = []
        for row, batch in zip(summary["rows"], (500, 600, 600, 500, 500, 600)):
            _, manifest, trial, score, events = runner.original_assessment(self.out / row["trial_id"])
            self.assertIn("product-eval/study_memory.py", manifest["inputs"])
            self.assertEqual(score["verdict"], "pass")
            self.assertEqual(trial["counts"], dict(planned=50, committed=50))
            self.assertEqual(sum(e["kind"] == "switch" for e in events), 5)
            logs = [e["runtime"] for e in events if e["kind"] == "ledger"]
            self.assertEqual(len(logs), 5)
            for log in logs:
                self.assertEqual({t["batch_tokens"] for t in log}, {batch})
                self.assertEqual(log[-1]["reflection_tokens"], 2362)
                self.assertTrue(log[-1]["waited"])
            attempts.extend(e for e in events if e["kind"] == "attempt")
        self.assertEqual({a["role"] for a in attempts}, {"main", "observation", "reflection"})
        self.assertCountEqual(summary["received"], [a["attempt_id"] for a in attempts])
        self.assertEqual(summary["settled_nanos"], sum(a["known_nanos"] for a in attempts))
        self.assertEqual(study_report.read(self.out)["decision"], "abstain")

        # A torn first trial must not prevent reconciliation of the five intact trials.
        key = summary["rows"][0]["trial_id"]
        directory = self.out / key
        for path in (self.out / "study.json", self.out / "summary.json", directory / "report.json"):
            path.unlink()
        (directory / "report.json").write_bytes(b'{"trials":')
        stream = directory / "events.jsonl"
        records = [json.loads(line) for line in stream.read_bytes().splitlines()]
        damaged = [event for event in records if event["kind"] == "memory_request"][3]
        missing_id = damaged.pop("attempt_id")
        stream.chmod(0o600)
        stream.write_text("".join(json.dumps(event) + "\n" for event in records))
        recovered = study.recover(self.out)
        self.assertFalse(recovered["complete"])
        self.assertIn(missing_id, recovered["missing_attempt_evidence"])
        self.assertEqual(recovered["received"], summary["received"])
        self.assertEqual(recovered["settled_nanos"], summary["settled_nanos"])
        self.assertEqual(recovered["rows"][1:], summary["rows"][1:])
        first = study_report.read(self.out)["samples"][key]
        self.assertEqual(first["events"], records[:damaged["seq"] - 1])
        self.assertIsNone(first["assessment"])
