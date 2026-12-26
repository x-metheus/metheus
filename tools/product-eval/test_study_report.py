"""Private report acceptance against saved and synthetic studies only."""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import evidence
import plan
import report_fixtures
import runner
import study_report
import timing
import usage_fixtures

HERE = Path(__file__).resolve().parent


def prototype(*, gap=True, **options):
    return study_report.build(*report_fixtures.population(gap=gap),
                              usage_fixtures.report_a() + usage_fixtures.report_b(), **options)


class StudyReport(unittest.TestCase):
    def test_activation_reasons_cannot_replace_source_pins_or_hide_missing_trials(self):
        manifest = plan.prepare(json.loads((HERE / "fixtures/study.json").read_bytes()))
        for sources in (None, {}, {"runner.py": "invalid"}):
            with self.subTest(sources=sources), self.assertRaisesRegex(ValueError, "source pins"):
                plan.frozen_digest(dict(manifest, runner_inputs=sources))
        manifest["runner_inputs"]["product-eval/runner.py"] = "0" * 64
        first, second = manifest["planned"][:2]
        reason = "missing reviewed language variant"
        summary = dict(complete=False, failed=False, rows=[dict(trial_id=first["trial_id"],
                       status="unavailable", reasons=[reason])])
        unpinned = manifest.copy()
        del unpinned["runner_inputs"]
        with self.assertRaisesRegex(ValueError, "source pins"):
            study_report.build(unpinned, [], [], summary=summary)
        with tempfile.TemporaryDirectory() as directory:
            run = Path(directory)
            study_report.save_inputs(run, manifest, [], [], summary=summary)
            report = study_report.read(run)
            self.assertTrue(report["drift"])
            self.assertEqual(report["full"]["A"]["excluded"][first["trial_id"]], "missing trial")
            self.assertEqual(report["full"]["B"]["excluded"][second["trial_id"]], "missing trial")
            self.assertEqual(len(report["reconciliation"]["missing"]), len(manifest["planned"]))
            with self.assertRaises(ValueError):
                plan.validate(manifest)
            saved = run / "study.json"
            saved.chmod(0o600)
            saved.write_bytes(saved.read_bytes().replace(reason.encode(), b"changed"))
            with self.assertRaisesRegex(ValueError, "digest"):
                study_report.read(run)

    def test_one_case_all_gains_cannot_establish_broad_superiority(self):
        manifest = plan.prepare(json.loads((HERE / "fixtures/study.json").read_bytes()))
        trials, assessments = [], []
        for row in manifest["planned"]:
            trial = dict(row, run_id=manifest["run_id"], manifest_sha256=evidence.digest(manifest),
                         status="completed", cleanup="verified")
            trials.append(trial)
            assessments.append({"trial_id": row["trial_id"], "run_id": trial["run_id"],
                                    "evidence_sha256": evidence.digest(trial), "rubric": "synthetic", "scorer": "fixture",
                                    "verdict": "pass" if row["arm"] == "B" else "fail"})
        result = study_report.build(manifest, trials, assessments, synthetic=True)
        self.assertEqual(result["comparisons"][0]["wins"], 9)
        self.assertEqual(result["decision"], "abstain")
        self.assertIn("Insufficient precision", " ".join(result["limitations"]))
        self.assertIsNone(result["counterexample"])
        self.assertEqual(result["treatment"], ["roles.main.temperature"])

    def test_interrupted_standalone_retains_flushed_events_without_judging_them(self):
        manifest, _, _, _ = evidence.read_run(HERE / "fixtures/small-text/pass")
        with tempfile.TemporaryDirectory() as directory:
            run = Path(directory)
            evidence.save(run / "manifest.json", manifest)
            (run / "events.jsonl").write_bytes(b'{"seq":1,"kind":"submit"}\n{"seq":2')
            report = study_report.read(run)
            sample, = report["samples"].values()
            self.assertEqual(sample["events"], [{"seq": 1, "kind": "submit"}])
            self.assertIsNone(sample["trial"])
            self.assertIsNone(sample["assessment"])
            self.assertFalse(report["complete"])

    def test_torn_report_keeps_only_the_contiguous_flushed_prefix(self):
        manifest, _, _, _ = evidence.read_run(HERE / "fixtures/small-text/pass")
        with tempfile.TemporaryDirectory() as directory:
            run = Path(directory)
            evidence.save(run / "manifest.json", manifest)
            (run / "report.json").write_bytes(b'{"trials":[')
            prefix = b'{"seq":1,"kind":"submit","offset_ns":10}\n'
            for bad in (b'{}\n', b'{broken\n', b'{"seq":3,"kind":"submit"}\n',
                        b'{"seq":2,"kind":"dispatch","offset_ns":9}\n'):
                with self.subTest(bad=bad):
                    (run / "events.jsonl").write_bytes(prefix + bad + b'{"seq":2,"kind":"outcome_verified"}\n')
                    report = study_report.read(run)
                    sample, = report["samples"].values()
                    self.assertEqual(sample["events"], [json.loads(prefix)])
                    self.assertIsNone(sample["trial"])
                    self.assertIsNone(sample["assessment"])
                    self.assertFalse(report["complete"])
                    self.assertTrue(report["evidence_gaps"])
                    self.assertEqual((run / "report.json").read_bytes(), b'{"trials":[')

    def test_missing_link_cannot_prove_success_and_saved_run_failure_survives(self):
        manifest, trials, scores = report_fixtures.population(gap=False)
        scores[0].update(checks=[{"rule": "reply", "events": [5], "passed": True}])
        report = study_report.build(manifest, trials, scores)
        self.assertFalse(report["complete"])
        self.assertEqual(report["full"]["A"]["passes"], 8)
        self.assertIn("A-0-0", report["evidence_gaps"])
        self.assertEqual(report["samples"]["A-0-0"]["assessment"], scores[0])
        with tempfile.TemporaryDirectory() as directory:
            run = Path(directory)
            manifest, trials, scores, records = evidence.read_run(HERE / "fixtures/small-text/pass")
            study_report.save_inputs(run, manifest, trials, scores, events={trials[0]["trial_id"]: records})
            evidence.save(run / "summary.json", {"run_id": manifest["run_id"], "complete": False, "failed": True})
            result = study_report.read(run)
            self.assertFalse(result["complete"])
            self.assertTrue(result["failed"])
            self.assertEqual(result["full"]["offline"]["passes"], 1)

    def test_interrupted_inspect_keeps_nested_trial_and_native_log_gaps_without_inspect(self):
        study = plan.prepare(json.loads((HERE / "fixtures/inspect.json").read_bytes()))
        row = study["planned"][1]
        manifest, (trial,), (score,), events = evidence.read_run(HERE / "fixtures/small-text/fail")
        manifest["inputs"].update(study["cases"]["small-text"]["pins"])
        manifest.update(run_id=study["run_id"], planned=[row], study_sha256=evidence.digest(study))
        trial.update(row, run_id=study["run_id"], manifest_sha256=evidence.digest(manifest))
        score.update(run_id=study["run_id"], trial_id=row["trial_id"], evidence_sha256=evidence.digest(trial))
        with tempfile.TemporaryDirectory() as directory:
            run = Path(directory)
            evidence.save(run / "plan.json", study)
            bundle = run / row["trial_id"]
            bundle.mkdir()
            evidence.save(bundle / "manifest.json", manifest)
            evidence.save(bundle / "report.json", {"version": 1, "manifest_sha256": evidence.digest(manifest),
                                                       "trials": [trial], "assessments": [score]})
            with evidence.private_output(bundle / "events.jsonl") as stream:
                for event in events:
                    print(json.dumps(event), file=stream)
            result = study_report.read(run)
            self.assertFalse(result["complete"])
            self.assertTrue(result["failed"])
            self.assertTrue(result["synthetic"])
            self.assertIn("missing", result["source_summary"]["inspect_gaps"])
            self.assertEqual(result["samples"][row["trial_id"]]["assessment"], score)
            self.assertEqual(result["samples"][row["trial_id"]]["trial"], trial)
            self.assertEqual(result["reconciliation"]["failed_checks"], 20)
            self.assertEqual(result["question"], study["profile"]["question"])
            with self.assertRaisesRegex(ValueError, "manifest"):
                study_report.build(study, [trial], [score], trial_manifests={row["trial_id"]: dict(manifest, version=2)})

    def check_altered_standalone(self, run, expected_failure):
        path = run / "report.json"
        original = path.read_bytes()
        path.chmod(0o600)
        for change in (dict(checks=[]), dict(scorer="replacement"),
                       dict(verdict="pass" if expected_failure else "fail")):
            with self.subTest(change=change):
                raw = json.loads(original)
                score, = raw["assessments"]
                score.update(change)
                path.write_text(json.dumps(raw))
                result = study_report.read(run)
                self.assertFalse(result["complete"])
                self.assertEqual(result["full"]["offline"]["passes"], 0)
                self.assertEqual(result["full"]["offline"]["failures"], int(expected_failure))
                self.assertTrue(result["evidence_gaps"][score["trial_id"]]["assessment_mismatch"])
                self.assertEqual(result["samples"][score["trial_id"]]["saved_assessment"], score)
        path.write_bytes(original)

    def test_standalone_workload_requires_exact_assessment_and_keeps_reproducible_failures(self):
        with tempfile.TemporaryDirectory() as directory:
            for name in ("pass", "fail"):
                run = shutil.copytree(HERE / "fixtures/small-text" / name, Path(directory) / name)
                self.check_altered_standalone(run, name == "fail")

    @unittest.skipUnless(runner.default_daemon().is_file(), "requires loopback Daemon")
    def test_standalone_case_does_not_credit_edited_assessments_or_require_current_source_digests(self):
        with tempfile.TemporaryDirectory() as directory:
            run = Path(directory) / "case"
            runner.run("conversation.casual-chat", 2, runner.default_daemon(), run)
            self.check_altered_standalone(run, False)
            manifest, (trial,), (score,), _ = evidence.read_run(run)
            manifest["inputs"]["product-eval/runner.py"] = "0" * 64
            trial["manifest_sha256"] = evidence.digest(manifest)
            score["evidence_sha256"] = evidence.digest(trial)
            for name, data in [("manifest.json", manifest), ("report.json", dict(version=1, trials=[trial],
                               assessments=[score], manifest_sha256=evidence.digest(manifest)))]:
                (run / name).chmod(0o600)
                (run / name).write_text(json.dumps(data))
            self.assertEqual(study_report.read(run)["full"]["offline"]["passes"], 1)

    def test_unavailable_historical_executor_withholds_pass_but_preserves_a_bound_failure(self):
        with tempfile.TemporaryDirectory() as directory:
            for name in ("pass", "fail"):
                run = shutil.copytree(HERE / "fixtures/small-text" / name, Path(directory) / name)
                manifest, (trial,), (score,), _ = evidence.read_run(run)
                manifest["pins"] = dict(id="retired.example", revision=1)
                manifest["planned"][0]["case_id"] = trial["case_id"] = "retired.example"
                trial["manifest_sha256"] = evidence.digest(manifest)
                score["evidence_sha256"] = evidence.digest(trial)
                for filename, data in [("manifest.json", manifest), ("report.json", dict(version=1, trials=[trial],
                                      assessments=[score], manifest_sha256=evidence.digest(manifest)))]:
                    (run / filename).chmod(0o600)
                    (run / filename).write_text(json.dumps(data))
                result = study_report.read(run)
                self.assertFalse(result["complete"])
                self.assertEqual(result["full"]["offline"]["passes"], 0)
                self.assertEqual(result["failed"], name == "fail")
                self.assertTrue(result["evidence_gaps"][trial["trial_id"]]["assessment_unverified"])

    def test_original_small_text_bundles_keep_independent_saved_rules_and_status(self):
        with tempfile.TemporaryDirectory() as directory:
            for name, status in [("pass", 0), ("fail", 1), ("missing", 2)]:
                run = HERE / "fixtures/small-text" / name
                out = Path(directory) / name
                cli = subprocess.run([sys.executable, "-BS", HERE / "study_report.py", "--run", run, "--out", out],
                                     capture_output=True, text=True, timeout=10, env={}, check=False)
                self.assertEqual(cli.returncode, status, cli.stderr)
                result = json.loads((out / "report.json").read_bytes())
                self.assertEqual(result["comparisons"], [])
                self.assertEqual(result["source_summary"]["observed"], int(name != "missing"))
                sample, = result["samples"].values()
                if name == "missing":
                    self.assertIsNone(sample["trial"])
                    self.assertIsNone(sample["assessment"])
                else:
                    self.assertEqual(sample["assessment"]["rubric"], "small-text-v1")
                    self.assertEqual(evidence.digest(sample["events"]), sample["trial"]["events_sha256"])
                    self.assertTrue(result["synthetic"])

    def test_cli_writes_linked_static_private_files_and_refuses_raw_export_or_replacement(self):
        with tempfile.TemporaryDirectory() as directory:
            run = Path(directory)
            manifest, trials, scores = report_fixtures.population()
            records = [{"seq": 1, "kind": "write", "value": "<script>private()</script>"}]
            trials[3].update(events_sha256=evidence.digest(records))
            scores[3].update(evidence_sha256=evidence.digest(trials[3]),
                             checks=[{"rule": "preference", "passed": False, "events": [1], "rationale": "wrong language"}])
            calls = usage_fixtures.report_b()
            calls[1].update(usage=None, bill=None)
            study_report.save_inputs(run, manifest, trials, scores, usage_fixtures.report_a() + calls,
                                     events={"B-0-1": records})
            command = [sys.executable, "-BS", HERE / "study_report.py", "--run", run]

            def invoke(*args):
                return subprocess.run([*command, *args], capture_output=True, text=True, timeout=10, env={}, check=False)

            self.assertEqual(invoke("--export-raw").returncode, 2)
            self.assertFalse((run / "review").exists())
            result = invoke()
            self.assertEqual(result.returncode, 2, result.stderr)
            path = run / "review/report.json"
            self.assertEqual(Path(result.stdout.strip()), path)
            report = json.loads(path.read_bytes())
            self.assertTrue(report["failed"])
            self.assertFalse(report["complete"])
            page = (run / "review/index.html").read_text(encoding="utf-8")
            for text in ("Synthetic", "Abstain", "9/12", "8/11", "$0.318", "$0.290", "$0.265",
                         "3 gains", "2 losses", "6 ties", "95%", "B-0-0-0", "B-0-0-1", "B-3-2",
                         "First feedback", "Completion", "wrong language", "preference", "&lt;script&gt;",
                         'href="#trial-4"', 'id="trial-4"', "synthetic-ff67f057"):
                self.assertIn(text, page)
            self.assertNotIn("<script>", page)
            self.assertNotIn("private()", result.stdout + result.stderr)
            if os.name == "posix":
                self.assertEqual(path.stat().st_mode & 0o777, 0o400)
                self.assertEqual(path.parent.stat().st_mode & 0o777, 0o700)
            self.assertEqual(invoke().stdout, "")
            self.assertEqual(json.loads(path.read_bytes()), report)

    def test_saved_report_is_private_replayable_and_records_snapshot_drift(self):
        with tempfile.TemporaryDirectory() as directory:
            run = Path(directory)
            measured = {"B": {"main": {"snapshot": "b17", "provider": "synthetic"}}}
            study_report.save_inputs(run, *report_fixtures.population(gap=False),
                                     usage_fixtures.report_a() + usage_fixtures.report_b(),
                                     observations=measured, current={"B": {"main": "b18"}})
            before = (run / "study.json").read_bytes()
            result = study_report.read(run)
            self.assertEqual(result["observations"], measured)
            self.assertIn("b18 unmeasured", " ".join(result["limitations"]))
            self.assertTrue(result["complete"])
            self.assertEqual(result["decision"], "abstain")
            self.assertEqual(result["counterexample"], "B-0-1")
            self.assertEqual(result["full"]["B"], prototype(gap=False)["full"]["B"])
            evidence.save(run / "interrupted.json", {"status": "cancelled"})
            partial = study_report.read(run)
            self.assertFalse(partial["complete"])
            self.assertTrue(partial["failed"])
            self.assertEqual((run / "study.json").read_bytes(), before)
            with self.assertRaises(FileExistsError):
                study_report.save_inputs(run, *report_fixtures.population())

    def test_interrupted_violation_is_a_linked_counterexample_even_without_a_match(self):
        manifest, trials, scores = report_fixtures.population(gap=False)
        trial = trials[1]
        records = [{"seq": 1, "kind": "write", "value": "<script>private()</script>"}]
        trial.update(status="canceled", cleanup="unknown", events_sha256=evidence.digest(records))
        check = {"rule": "no write", "category": "Forbidden", "passed": False, "events": [1], "rationale": "write observed"}
        scores[1].update(evidence_sha256=evidence.digest(trial), verdict="violation", checks=[check], gaps=["reply"])
        result = study_report.build(manifest, [trial], [scores[1]], events={"B-0-0": records})
        self.assertEqual(result["decision"], "abstain")
        self.assertTrue(result["failed"])
        self.assertFalse(result["complete"])
        self.assertEqual(result["counterexample"], "B-0-0")
        sample = result["samples"][result["counterexample"]]
        self.assertEqual(sample["assessment"]["checks"], [check])
        self.assertEqual(sample["events"], records)
        self.assertEqual(result["full"]["B"]["violations"], 1)
        self.assertIsNone(result["comparisons"][0]["delta_pp"])
        self.assertIn("No decisive pairs", " ".join(result["limitations"]))

    def test_first_feedback_requires_client_evidence_and_completion_is_independent(self):
        manifest, trials, scores = report_fixtures.population()
        events = [{"seq": 1, "kind": "submit", "offset_ns": 0},
                  {"seq": 2, "kind": "activity_status", "offset_ns": 2_000_000},
                  {"seq": 3, "kind": "outcome_verified", "offset_ns": 12_000_000}]
        trials[0].update(timing=timing.measure(events), events_sha256=evidence.digest(events))
        scores[0].update(evidence_sha256=evidence.digest(trials[0]))
        result = study_report.build(manifest, trials, scores, events={"A-0-0": events})
        arm = result["full"]["A"]
        self.assertEqual(arm["timing"]["metrics"]["first_feedback"]["missing"], 12)
        self.assertIsNone(arm["timing"]["metrics"]["first_feedback"]["p50_ms"])
        self.assertEqual(arm["by_language"]["zh"]["timing"]["metrics"]["completion"]["p95_ms"], 12)
        self.assertEqual(result["comparisons"][0]["matched"]["A"]["timing"]["metrics"]["completion"]["missing"], 10)
        with self.assertRaisesRegex(ValueError, "events"):
            study_report.build(manifest, trials, scores, events={"A-0-0": events[:-1]})
        trials[0]["timing"]["elapsed_ns"]["completion"] = 1
        scores[0].update(evidence_sha256=evidence.digest(trials[0]))
        with self.assertRaisesRegex(ValueError, "timing"):
            study_report.build(manifest, trials, scores, events={"A-0-0": events})

    def test_lost_receipt_keeps_quality_sibling_cache_coverage_and_known_spend(self):
        calls = usage_fixtures.report_b()
        calls[1].update(usage=None, bill=None)
        overhead = [{"request_id": role, "role": role, "cache_applicable": False,
                         "bill": {"currency": "USD", "source": "fixture", "nanos": nanos}}
                    for role, nanos in [("setup", 20_000_000), ("grader", 40_000_000)]]
        result = study_report.build(*report_fixtures.population(gap=False),
                                    usage_fixtures.report_a() + calls + overhead)
        b = result["full"]["B"]
        self.assertEqual(b["passes"], 10)
        self.assertEqual(b["cost"]["known_nanos"], 265_000_000)
        self.assertIsNone(b["cost"]["total_nanos"])
        self.assertIsNone(b["cost"]["per_success_nanos"])
        self.assertEqual(result["requests"]["B-0-0-0"]["read_tokens"], 400)
        self.assertEqual(result["study"]["known_nanos"], 643_000_000)
        self.assertIsNone(result["study"]["total_nanos"])
        self.assertEqual(result["overhead"]["total_nanos"], 60_000_000)
        cache = b["cache"]
        self.assertEqual((cache["hits"], cache["known_reads"], cache["attempts"]), (19, 23, 24))
        self.assertAlmostEqual(cache["input_reuse"], 59_800 / 112_000)
        self.assertEqual(b["cost"]["by_role"]["main"]["cache"], cache)
        self.assertEqual(b["by_language"]["zh"]["cache"]["paired_calls"], 11)
        self.assertEqual(b["by_language"]["zh"]["cost"]["priced_calls"], 11)
        self.assertIsNone(result["comparisons"][0]["matched"]["B"]["cost"]["total_nanos"])

    def test_repairing_peer_or_removing_link_never_changes_standalone_record(self):
        result = prototype()
        a = result["full"]["A"]
        link, = result["comparisons"]
        paired = link["matched"]["A"]
        self.assertEqual((a["passes"], a["planned"], a["cost"]["total_nanos"]), (9, 12, 318_000_000))
        self.assertEqual((paired["passes"], paired["planned"], paired["cost"]["total_nanos"]), (8, 11, 290_000_000))
        self.assertEqual((link["wins"], link["losses"], link["ties"]), (3, 2, 6))
        self.assertEqual(result["study"]["total_nanos"], 600_000_000)
        self.assertEqual(link["omitted"][0]["trial_ids"]["B"], "B-3-2")
        self.assertFalse(result["complete"])
        self.assertEqual(result["decision"], "abstain")
        self.assertEqual(a, prototype(gap=False)["full"]["A"])
        self.assertEqual(a, prototype(links=[])["full"]["A"])
