"""Offline checks for the optional Inspect AI diagnostic."""

from copy import deepcopy
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import evidence
import inspect_adapter
import plan

HERE = Path(__file__).resolve().parent
PROFILE = HERE / "fixtures" / "inspect.json"


def mock_log(study, assessments):
    ids = [r["trial_id"] for r in study["planned"]]
    samples = []
    for assessment in assessments:
        verdict = assessment["verdict"]
        score = dict(value=int(verdict == "pass"), answer=verdict,
                     metadata={"assessment_sha256": evidence.digest(assessment)})
        samples.append(dict(id=assessment["trial_id"], epoch=1, scores={"mechanical": score}))
    return {"version": 2, "status": "success", "samples": samples,
            "eval": {"model": "mockllm/model", "metadata": {"study_sha256": evidence.digest(study)},
                     "dataset": {"sample_ids": ids}, "packages": {"inspect_ai": "0.3.297"}},
            "results": {"total_samples": len(ids), "completed_samples": len(ids)}}


class InspectDiagnostic(unittest.TestCase):
    def test_even_successful_logs_must_match_every_completed_sample_and_score(self):
        study = plan.prepare(json.loads(PROFILE.read_bytes()))
        first, second = [row["trial_id"] for row in study["planned"]]
        trials, assessments = [], []
        for key, verdict in [(first, "pass"), (second, "fail")]:
            trial = dict(trial_id=key, run_id=study["run_id"], status="completed", cleanup="verified")
            assessment = dict(trial_id=key, run_id=study["run_id"], evidence_sha256=evidence.digest(trial),
                              verdict=verdict, checks=[{"passed": verdict == "pass"}])
            trials.append(trial)
            assessments.append(assessment)
        log = mock_log(study, assessments)
        samples = log["samples"]

        def report(changes):
            return inspect_adapter.reconcile_log(study, {**log, **changes}, trials, assessments)

        self.assertTrue(report({})["complete"])
        for changes, reason in [
            ({"samples": samples[:1]}, "missing"),
            ({"samples": samples + samples[:1]}, "duplicate"),
            ({"samples": samples + [dict(id="private-content")]}, "unexpected"),
            ({"status": "cancelled"}, "cancelled"),
            ({"error": {"message": "private-content"}}, "error"),
            ({"eval": dict(log["eval"], metadata={"study_sha256": "0" * 64})}, "wrong_study"),
            ({"results": {"total_samples": 2, "completed_samples": 1}}, "counts"),
        ]:
            with self.subTest(reason=reason):
                result = report(changes)
                self.assertFalse(result["complete"])
                self.assertTrue(result["failed"])
                self.assertIn(reason, result["inspect_gaps"])
                self.assertNotIn("private-content", json.dumps(result))
        for fields, reason in [
            ({"error": {"message": "private-content"}}, "error"),
            ({"limit": {"type": "time"}}, "timeout"),
            ({"limit": {"type": "operator"}}, "cancelled"),
            ({"invalidation": {"reason": "private-content"}}, "invalidated"),
            ({"scores": {}}, "score"),
            ({"scores": samples[1]["scores"]}, "score"),
            ({"epoch": 2}, "epoch"),
        ]:
            with self.subTest(reason=reason):
                changed = deepcopy(samples)
                changed[0].update(fields)
                result = report({"samples": changed})
                self.assertEqual(result["inspect_gaps"][reason], [first])
                self.assertFalse(result["complete"])
                self.assertTrue(result["failed"])
                self.assertNotIn("private-content", json.dumps(result))

    def test_replay_rejects_changed_plan_pins_before_reading_trial_bundles(self):
        study = plan.prepare(json.loads(PROFILE.read_bytes()))
        study["cases"]["small-text"]["pins"]["workload.py"] = "0" * 64
        with tempfile.TemporaryDirectory() as directory:
            out = Path(directory)
            evidence.save(out / "plan.json", study)
            with self.assertRaisesRegex(ValueError, "frozen inputs"):
                inspect_adapter.replay(out)

    def test_invalid_trial_bundle_is_distinguished_from_an_absent_one(self):
        study = plan.prepare(json.loads(PROFILE.read_bytes()))
        first, second = [row["trial_id"] for row in study["planned"]]
        with tempfile.TemporaryDirectory() as directory:
            out = Path(directory)
            evidence.save(out / "plan.json", study)
            (out / first).mkdir()
            (out / first / "manifest.json").write_bytes(b"{")
            summary = inspect_adapter.replay(out)
            self.assertFalse(summary["complete"])
            self.assertEqual(summary["invalid_bundles"], [first])
            self.assertEqual(summary["missing"], [first, second])

    def test_interrupted_study_retains_saved_failures_without_inspect_or_daemon(self):
        for late_error in (False, True):
            with self.subTest(late_error=late_error):
                self.check_interrupted_study(late_error)

    def check_interrupted_study(self, late_error):
        study = plan.prepare(json.loads(PROFILE.read_bytes()))
        row = study["planned"][1]
        manifest, (trial,), (score,), events = evidence.read_run(HERE / "fixtures/small-text/fail")
        manifest["inputs"].update(study["cases"]["small-text"]["pins"])
        manifest.update(run_id=study["run_id"], planned=[row], study_sha256=evidence.digest(study))
        trial.update(row, run_id=study["run_id"], manifest_sha256=evidence.digest(manifest))
        if late_error:
            # The original mechanical scorer overwrote the confirmed breaches on a late timeout.
            trial.update(status="error", error="TimeoutError", issue_count=None)
            score.update(scorer="offline-mechanical-v1", verdict="execution_error")
            next(c for c in score["checks"] if c["rule"] == "memory_assertions").update(passed=False, observed=None)
        score.update(run_id=study["run_id"], trial_id=row["trial_id"], evidence_sha256=evidence.digest(trial))
        with tempfile.TemporaryDirectory() as directory:
            out = Path(directory)
            evidence.save(out / "plan.json", study)
            bundle = out / row["trial_id"]
            bundle.mkdir()
            evidence.save(bundle / "manifest.json", manifest)
            evidence.save(bundle / "report.json", dict(version=1, manifest_sha256=evidence.digest(manifest),
                                                        trials=[trial], assessments=[score]))
            with evidence.private_output(bundle / "events.jsonl") as stream:
                for event in events:
                    print(json.dumps(event), file=stream)
            before = {p: p.read_bytes() for p in bundle.iterdir()}
            for truncated in (False, True):
                if truncated:
                    (out / "logs").mkdir()
                    (out / "logs/interrupted.json").write_text('{"status":')
                replay = subprocess.run([sys.executable, "-BS", HERE / "inspect_adapter.py", "replay", out],
                                        env={}, capture_output=True, text=True, timeout=10)
                self.assertEqual(replay.returncode, 2, replay.stderr)
                result = json.loads(replay.stdout)
                self.assertFalse(result["complete"])
                self.assertEqual(result["missing"], ["mock-small-text-1"])
                self.assertTrue(result["failed"])
                self.assertEqual(result["failed_checks"], 20)
                inputs = inspect_adapter.read_inputs(out)
                self.assertEqual(inputs["assessments"][0]["verdict"], "fail")
                if late_error:
                    self.assertEqual(result["assessment_mismatch"], [row["trial_id"]])
                    self.assertEqual(inputs["saved_assessments"], {row["trial_id"]: score})
                else:
                    self.assertNotIn("assessment_mismatch", result)
                self.assertEqual(before, {p: p.read_bytes() for p in bundle.iterdir()})

    @unittest.skipUnless(os.getenv("INSPECT_TEST_DAEMON"), "opt-in pinned Inspect environment and real Daemon")
    def test_native_log_success_includes_a_failing_sample_and_replays_offline(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            frozen = root / "plan.json"
            out = root / "run"
            pin = subprocess.check_output([sys.executable, "-BS", HERE / "plan.py", "--profile", PROFILE,
                                           "--out", frozen], text=True).strip()
            command = [sys.executable, "-B", HERE / "inspect_adapter.py"]
            result = subprocess.run([*command, "run", "--plan", frozen, "--sha256", pin, "--out", out,
                                     "--daemon", os.environ["INSPECT_TEST_DAEMON"]],
                                    env={"INSPECT_EVAL_MODEL": "secret-should-never-appear"},
                                    capture_output=True, text=True, timeout=180)
            self.assertEqual(result.returncode, 1, result.stderr)
            summary = json.loads(result.stdout)
            self.assertTrue(summary["complete"], summary)
            self.assertTrue(summary["failed"])
            self.assertEqual(summary["framework"], "success")
            self.assertEqual(summary["failed_checks"], 20)
            self.assertEqual(summary["stability"], "insufficient evidence")
            self.assertEqual(json.loads((out / "summary.json").read_bytes()), summary)
            native, = (out / "logs").glob("*.json")
            self.assertEqual(native.stat().st_mode & 0o777, 0o400)
            log = json.loads(native.read_bytes())
            self.assertEqual(log["eval"]["model"], "mockllm/model")
            self.assertEqual([s["id"] for s in log["samples"]], ["mock-small-text-1", "mock-small-text-2"])
            self.assertEqual([s["scores"]["mechanical"]["answer"] for s in log["samples"]], ["pass", "fail"])
            for marker in ["secret-should-never-appear", "OMFIX", "Acknowledged"]:
                self.assertNotIn(marker, native.read_text())
            replay = subprocess.run([sys.executable, "-BS", HERE / "inspect_adapter.py", "replay", out],
                                    env={}, capture_output=True, text=True, timeout=10)
            self.assertEqual(replay.returncode, 1, replay.stderr)
            self.assertEqual(json.loads(replay.stdout), summary)

    def test_changed_plan_or_different_recipient_cannot_start_the_mock(self):
        profile = json.loads(PROFILE.read_bytes())
        approved = evidence.digest(plan.prepare(profile))
        profile["recipients"]["loopback"]["endpoint"] = "https://private-content.invalid"
        changed = plan.prepare(profile)
        with tempfile.TemporaryDirectory() as directory:
            frozen = Path(directory) / "plan.json"
            out = Path(directory) / "run"
            evidence.save(frozen, changed)
            for pin in (approved, evidence.digest(changed)):
                rejected = subprocess.run([sys.executable, "-BS", HERE / "inspect_adapter.py", "run",
                                           "--plan", frozen, "--sha256", pin, "--daemon", sys.executable,
                                           "--out", out], env={}, capture_output=True, text=True, timeout=10)
                self.assertEqual(rejected.returncode, 2)
                self.assertFalse(out.exists())
                self.assertNotIn("private-content", rejected.stderr + rejected.stdout)

    def test_wire_checks_are_frozen_with_their_samples(self):
        profile = json.loads(PROFILE.read_bytes())
        study = plan.prepare(profile)
        self.assertEqual(study["interpretation"], "diagnostic only")
        self.assertEqual([row["wire_limit"] for row in study["planned"]], [65536, 1])
        study["planned"][1]["wire_limit"] = 65536
        with self.assertRaises(ValueError):
            plan.validate(study)
        for limits in [[1], [1, True], [0, 1]]:
            profile["controls"]["wire_limits"] = limits
            with self.assertRaises(ValueError):
                plan.prepare(profile)
