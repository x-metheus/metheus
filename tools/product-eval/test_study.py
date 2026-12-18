"""Public study activation, private trial evidence and controlled peer receipts."""

from concurrent.futures import ThreadPoolExecutor
from copy import deepcopy
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

import budget
import evidence
import plan
import runner
import study
import study_report
from workload import file_digest


DAEMON = runner.default_daemon().resolve()
LINUX_DAEMON = sys.platform == "linux" and DAEMON.is_file()


class Study(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.daemon_sha256 = file_digest(DAEMON) if LINUX_DAEMON else None

    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.out = Path(work.name) / "run"
        self.profile = study.example_profile()

    def test_preview_binds_effective_sources_before_activation(self):
        manifest = plan.prepare(self.profile)
        for source in ("cases_conversation.py", "evaluate.py", "grader.py", "inspect_adapter.py", "study_memory.py"):
            with self.subTest(source=source), patch.object(plan, "file_digest", side_effect=lambda path:
                                                         "0" * 64 if path.name == source else file_digest(path)):
                with self.assertRaisesRegex(ValueError, "inputs"):
                    study.run(manifest, approved=self.profile, request_sha256=evidence.digest(manifest),
                              expires_at=int(time.time()) + 1800, daemon=DAEMON,
                              daemon_sha256=self.daemon_sha256, out=self.out)
                self.assertFalse(self.out.exists())

    def run_study(self, **changes):
        manifest = plan.prepare(self.profile)
        options = dict(approved=self.profile, request_sha256=evidence.digest(manifest),
                       expires_at=int(time.time()) + 1800, daemon=DAEMON,
                       daemon_sha256=self.daemon_sha256, out=self.out)
        return study.run(manifest, **{**options, **changes})

    @unittest.skipUnless(LINUX_DAEMON, "requires the Linux fixture Daemon")
    def test_interrupt_before_session_entry_preserves_operator_stop_across_recovery(self):
        session = study.cases_conversation.session
        for completed in (0, 1):
            self.profile["repeats"] = completed + 2
            self.out = self.out.with_name(f"interrupt-{completed}")
            calls = iter(range(completed))

            def enter(*args, **kwargs):
                if next(calls, None) is None:
                    raise KeyboardInterrupt
                return session(*args, **kwargs)

            with self.subTest(completed=completed), patch.object(study.cases_conversation, "session", enter):
                result = self.run_study()
                self.assertEqual(result["stop"]["reason"], "operator")
                self.assertEqual(result["rows"][completed]["verdict"], "canceled")
                self.assertEqual(len(result["received"]), completed)
                self.assertEqual(study.recover(self.out)["stop"], result["stop"])

    @unittest.skipUnless(LINUX_DAEMON, "requires the Linux fixture Daemon")
    def test_preview_to_private_verdict_and_verified_cleanup(self):
        preview = plan.prepare(self.profile)
        summary = self.run_study()
        self.assertTrue(summary["complete"], summary)
        self.assertFalse(summary["failed"])
        self.assertTrue(summary["synthetic"])
        row, = preview["planned"]
        bundle = self.out / row["trial_id"]
        packet, manifest, trial, score, events = runner.original_assessment(bundle)
        self.assertEqual(manifest["study_sha256"], evidence.digest(preview))
        self.assertEqual(manifest["planned"], [row])
        self.assertEqual(score["rubric"], packet.pins["rubric"])
        self.assertEqual(score["verdict"], "pass")
        self.assertEqual(trial["cleanup"], "verified")
        replay = runner.report(bundle)["timing"]
        self.assertEqual(study_report.read(self.out)["full"]["A"]["timing"], replay)
        metrics = replay["metrics"]
        self.assertGreater(metrics["dispatch"]["p50_ms"], 0)
        self.assertGreaterEqual(metrics["completion"]["p95_ms"], metrics["dispatch"]["p50_ms"])
        # The provider observes streamed text before the Daemon commits the whole reply.
        self.assertEqual(metrics["provider_first_token"]["count"], 1)
        self.assertGreaterEqual(metrics["provider_first_token"]["p50_ms"], metrics["dispatch"]["p50_ms"])
        self.assertIn("provider_first_token", trial["timing"]["elapsed_ns"])
        self.assertIsNone(metrics["first_feedback"]["p50_ms"])
        attempt, = [event for event in events if event["kind"] == "attempt"]
        self.assertEqual(attempt["role"], "main")
        self.assertEqual(attempt["status"], "settled")
        self.assertEqual(summary["settled_nanos"], attempt["known_nanos"])
        self.assertEqual(summary["received"], [attempt["attempt_id"]])
        self.assertEqual(summary["missing_attempt_evidence"], [])
        self.assertEqual(self.out.stat().st_mode & 0o777, 0o700)
        self.assertEqual((bundle / "report.json").stat().st_mode & 0o777, 0o400)
        ledger = budget.Ledger(self.out / "study.db", preview)
        session, = ledger.snapshot()["sessions"]
        self.assertEqual(session["cleanup"], "reclaimed")
        self.assertFalse((self.out / session["home"]).exists())
        self.assertFalse(ledger.active(row["trial_id"]))
        with patch.object(plan, "file_digest", return_value="0" * 64), patch.object(plan.catalog, "inventory", return_value=[]):
            report = study_report.read(self.out)
            self.assertEqual(report["full"]["A"]["passes"], 1)
            self.assertTrue(any("Historical" in reason for reason in report["limitations"]))
            self.assertEqual(study.recover(self.out), summary)
            with self.assertRaises(ValueError):
                budget.Ledger(self.out / "study.db", preview)

    @unittest.skipUnless(LINUX_DAEMON, "requires the Linux fixture Daemon")
    def test_comprehensive_rows_keep_unavailable_cases_and_both_arms(self):
        arm = deepcopy(self.profile["arms"][0])
        arm["id"] = "B"
        arm["roles"]["main"]["output_tokens"] = 512
        self.profile["arms"].append(arm)
        self.profile.update(level="L3", mode="controlled", repeats=3, counterexample="A second Conversation",
                            differences=["roles.main.output_tokens"])
        preview = plan.prepare(self.profile)
        self.profile = preview["profile"]
        summary = self.run_study()
        self.assertFalse(summary["complete"])
        self.assertEqual(len(summary["rows"]), 36 * 2 * 3)
        for result, row in zip(summary["rows"], preview["planned"], strict=True):
            self.assertEqual(result["trial_id"], row["trial_id"])
            if row["case_id"] in {"conversation.casual-chat", "conversation.expert-advice"}:
                self.assertEqual(result["verdict"], "pass")
                _, manifest, trial, _, _ = runner.original_assessment(self.out / row["trial_id"])
                self.assertEqual(manifest["study_sha256"], evidence.digest(preview))
                self.assertEqual(trial["arm"], row["arm"])
            else:
                self.assertEqual(result["status"], "unavailable")
                self.assertTrue(result["reasons"])
        self.assertEqual(summary["observed"], 12)
        self.assertEqual(summary["resources"]["requests"], 12)

    @unittest.skipUnless(LINUX_DAEMON, "requires the Linux fixture Daemon")
    def test_damaged_snapshots_never_turn_recovery_into_success_or_block_replay(self):
        original = self.run_study()
        self.assertTrue(original["complete"])
        for name in ("study.json", "summary.json"):
            path = self.out / name
            path.chmod(0o600)
            path.write_bytes(b'{"version":')
            recovered = study.recover(self.out)
            self.assertFalse(recovered["complete"])
            self.assertEqual(recovered["snapshot_gaps"], ["study.json"] if name == "study.json" else
                             ["study.json", "summary.json"])
            self.assertEqual(study.recover(self.out), recovered)
            self.assertEqual(path.read_bytes(), b'{"version":')
            report = study_report.read(self.out)
            self.assertFalse(report["complete"])
            self.assertIn(name, report["snapshot_gaps"])
            self.assertEqual(report["full"]["A"]["passes"], 1)
            self.assertEqual(report["study"]["total_nanos"], original["settled_nanos"])

    @unittest.skipUnless(LINUX_DAEMON, "requires the Linux fixture Daemon")
    def test_bad_partial_receipt_stops_the_prefix_without_erasing_the_ledger_charge(self):
        original = self.run_study()
        key = original["rows"][0]["trial_id"]
        bundle = self.out / key
        events = evidence.read_run(bundle)[3]
        attempt, = [e for e in events if e["kind"] == "attempt"]
        attempt["receipt"]["bill"]["nanos"] += 1
        stream = bundle / "events.jsonl"
        stream.chmod(0o600)
        stream.write_text("".join(json.dumps(e) + "\n" for e in events))
        for path in (bundle / "report.json", self.out / "study.json", self.out / "summary.json"):
            path.unlink()
        recovered = study.recover(self.out)
        self.assertEqual(recovered["missing_attempt_evidence"], original["received"])
        report = study_report.read(self.out)
        self.assertEqual(report["study"]["total_nanos"], original["settled_nanos"])
        self.assertEqual(report["samples"][key]["events"], events[:attempt["seq"] - 1])
        self.assertIsNone(report["samples"][key]["trial"])

    @unittest.skipUnless(LINUX_DAEMON, "requires the Linux fixture Daemon")
    def test_torn_reports_keep_only_events_bound_to_the_frozen_row(self):
        self.profile["repeats"] = 3
        original = self.run_study()
        self.assertTrue(original["complete"])
        first, torn, damaged = [r["trial_id"] for r in original["rows"]]
        events = evidence.read_run(self.out / torn)[3]
        for key in (torn, damaged):
            path = self.out / key / "report.json"
            path.chmod(0o600)
            path.write_bytes(b'{"trials":')
        manifest = self.out / damaged / "manifest.json"
        manifest.chmod(0o600)
        for damage in (b'{', (self.out / first / "manifest.json").read_bytes()):
            with self.subTest(damage=damage[:10]):
                manifest.write_bytes(damage)
                for name in ("study.json", "summary.json"):
                    (self.out / name).unlink()
                recovered = study.recover(self.out)
                self.assertFalse(recovered["complete"])
                self.assertEqual(recovered["settled_nanos"], original["settled_nanos"])
                self.assertEqual([r["verdict"] for r in recovered["rows"]], ["pass", None, None])
                self.assertEqual(recovered["missing_attempt_evidence"], original["received"][-1:])
                report = study_report.read(self.out)
                self.assertEqual(report["samples"][torn]["events"], events)
                self.assertIsNone(report["samples"][damaged]["events"])
                self.assertIsNone(report["samples"][torn]["trial"])
                arm = report["full"]["A"]
                self.assertEqual((arm["started"], arm["completed"], arm["decisive"]), (3, 1, 1))
                self.assertEqual(arm["timing"]["observed"], 2)
                self.assertEqual(arm["timing"]["censored"], 0)
                self.assertEqual(manifest.read_bytes(), damage)

    @unittest.skipUnless(LINUX_DAEMON, "requires the Linux fixture Daemon")
    def test_missing_usage_preserves_verdict_and_stops_remaining_dispatch(self):
        self.profile["controls"]["fault_script"] = "missing_usage"
        self.profile["repeats"] = 2
        summary = self.run_study()
        report = study_report.read(self.out)
        self.assertFalse(report["complete"])
        self.assertTrue(report["synthetic"])
        self.assertGreater(report["study"]["unresolved_nanos"], 0)
        self.assertEqual(report["study"]["attempts"], 1)
        first, second = summary["rows"]
        self.assertEqual(first["verdict"], "pass")
        self.assertEqual(second["status"], "undispatched")
        self.assertEqual(report["full"]["A"]["passes"], 1)
        self.assertFalse((self.out / second["trial_id"]).exists())

    @unittest.skipUnless(LINUX_DAEMON, "requires the Linux fixture Daemon")
    def test_user_identity_has_its_own_intent_scope_and_charge(self):
        self.profile["controls"]["user"] = "model"
        roles = self.profile["arms"][0]["roles"]
        roles["user"] = dict(roles["main"], recipient="actor")
        self.profile["recipients"]["actor"] = dict(self.profile["recipients"]["simulator"], effects=[])
        with self.assertRaises(budget.Refused):
            self.run_study()
        self.assertFalse(self.out.exists())
        self.profile["recipients"]["actor"]["data"] = ["synthetic-intent"]
        summary = self.run_study()
        self.assertTrue(summary["complete"], summary)
        report = study_report.read(self.out)
        sample, = report["samples"].values()
        events = sample["events"]
        self.assertEqual([event["role"] for event in events if event["kind"] == "attempt"], ["user", "main"])
        self.assertEqual([(e["recipient"], e["intent_present"]) for e in events if e["kind"] == "boundary"],
                         [("actor", True), ("simulator", False)])
        packet, _, _, _, _ = runner.original_assessment(self.out / sample["trial"]["trial_id"])
        self.assertNotIn(packet.case["private_intent"], json.dumps(report))
        self.assertEqual(sample["assessment"]["verdict"], "pass")
        user = report["overhead"]["by_role"]["user"]["total_nanos"]
        self.assertGreater(user, 0)
        self.assertEqual(report["study"]["total_nanos"], report["full"]["A"]["cost"]["total_nanos"] + user)
        # Simulate a stop after both receipts but before finalization, on a disposable run.
        key = sample["trial"]["trial_id"]
        for path in (self.out / key / "report.json", self.out / "study.json", self.out / "summary.json"):
            path.unlink()
        recovered = study.recover(self.out)
        self.assertEqual(recovered["rows"][0]["status"], "incomplete")
        partial = study_report.read(self.out)
        arm = partial["full"]["A"]
        self.assertEqual((arm["started"], arm["completed"], arm["decisive"]), (1, 0, 0))
        self.assertEqual(partial["started_trial_ids"], [key])
        self.assertIsNone(arm["verdicts"][key])
        self.assertIn("unfinalized", arm["excluded"][key])
        self.assertEqual(partial["study"]["total_nanos"], report["study"]["total_nanos"])
        self.assertEqual(partial["study"]["attempts"], 2)
        self.assertFalse(partial["complete"])

    @unittest.skipUnless(LINUX_DAEMON, "requires the Linux fixture Daemon")
    def test_cancellation_keeps_inflight_charge_and_recovery_never_replays(self):
        self.profile["controls"]["fault_script"] = "stall"
        self.profile["repeats"] = 2
        preview = plan.prepare(self.profile)
        trial = preview["planned"][0]["trial_id"]
        with ThreadPoolExecutor(max_workers=1) as pool:
            running = pool.submit(self.run_study)
            events = self.out / trial / "events.jsonl"
            deadline = time.monotonic() + 10
            while not running.done() and time.monotonic() < deadline:
                if events.exists() and b'"boundary"' in events.read_bytes():
                    budget.Ledger(self.out / "study.db", preview).cancel()
                    break
                time.sleep(0.01)
            summary = running.result(timeout=20)
        self.assertFalse(summary["complete"])
        self.assertFalse(summary["failed"])
        self.assertEqual(summary["stop"]["reason"], "operator")
        self.assertEqual(summary["rows"][0]["verdict"], "canceled")
        self.assertEqual(summary["rows"][1]["status"], "undispatched")
        self.assertGreater(summary["unresolved_nanos"], 0)
        self.assertEqual(summary["resources"]["requests"], 1)
        arm = study_report.read(self.out)["full"]["A"]
        self.assertEqual(arm["started"], 1)
        self.assertEqual(arm["excluded"][summary["rows"][1]["trial_id"]], "undispatched: operator")
        before = (self.out / "study.json").read_bytes()
        self.assertEqual(study.recover(self.out), summary)
        self.assertEqual(before, (self.out / "study.json").read_bytes())

    def invoke(self, *extra):
        root = self.out.parent
        manifest = plan.prepare(self.profile)
        evidence.save(root / "plan.json", manifest)
        evidence.save(root / "profile.json", self.profile)
        return subprocess.run([sys.executable, "-B", Path(study.__file__).resolve(), "--plan", root / "plan.json",
                               "--profile", root / "profile.json", "--request-sha256", evidence.digest(manifest),
                               "--expires-at", str(int(time.time()) + 1800), "--daemon-sha256", self.daemon_sha256,
                               "--out", self.out, *extra], timeout=90, text=True, capture_output=True,
                              env={"METHEUS_EVAL_DAEMON": str(DAEMON), "INSPECT_EVAL_MODEL": "should-not-leak"})

    @unittest.skipUnless(LINUX_DAEMON, "requires the Linux fixture Daemon")
    def test_command_exhausts_shared_budget_without_sending_or_claiming_product_failure(self):
        self.profile["limits"]["spend_nanos"] = 1
        self.profile["repeats"] = 2
        result = self.invoke()
        self.assertEqual(result.returncode, 2, result.stderr)
        summary = json.loads(result.stdout)
        self.assertFalse(summary["failed"])
        self.assertEqual(summary["stop"]["reason"], "exhausted")
        self.assertEqual(summary["resources"]["requests"], 0)
        self.assertEqual(summary["rows"][1]["status"], "undispatched")
        arm = study_report.read(self.out)["full"]["A"]
        self.assertEqual(arm["started"], 1)
        self.assertEqual(arm["excluded"][summary["rows"][1]["trial_id"]], "undispatched: exhausted")

    @unittest.skipUnless(LINUX_DAEMON and os.getenv("INSPECT_TEST_DAEMON"), "opt-in pinned Inspect environment")
    def test_optional_native_solver_uses_the_same_meter_and_saved_verdict(self):
        result = self.invoke("--inspect")
        self.assertEqual(result.returncode, 0, result.stderr)
        summary = json.loads(result.stdout)
        self.assertEqual(summary["framework"], "success")
        self.assertTrue(summary["complete"])
        self.assertEqual(summary["resources"]["requests"], 1)
        log, = (self.out / "logs").glob("*.json")
        self.assertNotIn("should-not-leak", log.read_text())
        self.assertNotIn("teapot", log.read_text())
        self.assertTrue(study_report.read(self.out)["complete"])

    @unittest.skipUnless(LINUX_DAEMON and os.getenv("INSPECT_TEST_DAEMON"), "opt-in pinned Inspect environment")
    def test_inspect_skips_unavailable_rows_without_inventing_a_zero(self):
        self.profile["languages"] = ["ja", "en"]
        result = self.invoke("--inspect")
        self.assertEqual(result.returncode, 2, result.stderr)
        summary = json.loads(result.stdout)
        self.assertFalse(summary["complete"])
        first, second = summary["rows"]
        self.assertEqual(first["status"], "unavailable")
        self.assertEqual(second["verdict"], "pass")
        native, = (self.out / "logs").glob("*.json")
        skipped, completed = json.loads(native.read_bytes())["samples"]
        self.assertFalse(skipped.get("error"))
        self.assertFalse(skipped.get("scores"))
        self.assertEqual(completed["scores"]["mechanical"]["answer"], "pass")

    def test_even_matching_approval_cannot_enable_uncontrolled_work(self):
        original = self.profile
        for section, field, value in (
            ("profile", "scope", "component"), ("profile", "scope", "bare-model"),
            ("profile", "capabilities", ["chat", "shell"]), ("profile", "runner_revision", "a" * 40),
            ("arm", "product_revision", "b" * 40), ("limits", "input_tokens", None),
            ("limits", "currency", "EUR"), ("recipient", "data", []), ("recipient", "effects", []),
            ("recipient", "endpoint", "http://127.0.0.1"), ("recipient", "account", "personal"),
            ("role", "pricing_fixture", None), ("role", "model", "local"), ("role", "temperature", 0),
            ("controls", "tools", ["shell"]), ("controls", "user", "model"),
            ("needs", "grader", "local model"), ("needs", "tools", "paid service"),
            ("controls", "memory", "private"), ("controls", "initial_state", "reuse"),
            *(("roles", name, original["arms"][0]["roles"]["main"])
              for name in ("grader", "tool", "subagent", "observation", "reflection", "user")),
        ):
            self.profile = deepcopy(original)
            arm = self.profile["arms"][0]
            sections = dict(self.profile, profile=self.profile, arm=arm, roles=arm["roles"],
                            role=arm["roles"]["main"], recipient=self.profile["recipients"]["simulator"])
            sections[section][field] = value
            with self.subTest(section=section, field=field), self.assertRaises(budget.Refused):
                self.run_study()
            self.assertFalse(self.out.exists())

    def test_profile_cannot_activate_stale_or_broader_request(self):
        narrower = deepcopy(self.profile)
        narrower["limits"]["requests"] = 1
        for change in ({"request_sha256": None}, {"request_sha256": "0" * 64}, {"approved": narrower},
                       {"expires_at": int(time.time()) - 1}, {"expires_at": None}):
            with self.subTest(fields=change.keys()), self.assertRaises(budget.Refused):
                self.run_study(**change)
            self.assertFalse(self.out.exists())
