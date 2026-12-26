import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from evidence import read_run, reconcile, digest
from runner import default_daemon
from workload import assess


HERE = Path(__file__).resolve().parent
DAEMON = default_daemon()


def cli(*args):
    env = {**os.environ, "METHEUS_MEMORY_EVAL_OPENAI_API_KEY": "synthetic-secret"}
    return subprocess.run([sys.executable, "-B", HERE / "workload.py", *args], env=env,
                          capture_output=True, text=True, timeout=90)


class WorkloadTest(unittest.TestCase):
    def test_saved_fixtures_have_stable_ids_and_replay_without_a_daemon(self):
        for name, verdict, code in [("pass", "pass", 0), ("fail", "fail", 1), ("missing", None, 2)]:
            with self.subTest(name=name):
                directory = HERE / "fixtures" / "small-text" / name
                manifest, trials, scores, events = read_run(directory)
                trial_id = "small-text-" + name + "-1"
                self.assertEqual(manifest["planned"][0]["trial_id"], trial_id)
                replay = cli("replay", directory)
                self.assertEqual(replay.returncode, code, replay.stderr)
                if verdict is None:
                    self.assertEqual((trials, scores, events), ([], [], []))
                    self.assertEqual(json.loads(replay.stdout)["missing"], [trial_id])
                else:
                    self.assertEqual(scores[0]["verdict"], verdict)
                    self.assertEqual(assess(manifest, trials[0], events), scores[0])

    def test_interruption_preserves_confirmed_wire_breaches_without_failing_absent_assertions(self):
        for name, count, expected in [("fail", 20, "fail"), ("fail", 1, "fail"), ("pass", 1, "execution_error")]:
            manifest, (trial,), _, events = read_run(HERE / "fixtures/small-text" / name)
            if count == 1:
                events = events[:next(e["seq"] for e in events if e["kind"] == "main")]
            trial.update(status="error", error="TimeoutError", issue_count=None, events_sha256=digest(events))
            with self.subTest(name=name, count=count):
                score = assess(manifest, trial, events)
                summary = reconcile(manifest, [trial], [score])
                self.assertEqual(score["verdict"], expected)
                self.assertIsNone(next(c["passed"] for c in score["checks"] if c["rule"] == "memory_assertions"))
                self.assertFalse(summary["complete"])
                self.assertEqual(summary["failed"], name == "fail")
                self.assertEqual(summary["failed_checks"], count if name == "fail" else 0)

    def test_obsolete_error_record_is_a_mismatch_and_cannot_mask_a_wire_failure(self):
        import study_report

        source = HERE / "fixtures/small-text/fail"
        manifest, (trial,), (score,), _ = read_run(source)
        trial.update(status="error", error="TimeoutError", issue_count=None)
        score.update(scorer="offline-mechanical-v1", verdict="execution_error", evidence_sha256=digest(trial))
        next(c for c in score["checks"] if c["rule"] == "memory_assertions").update(passed=False, observed=None)
        with tempfile.TemporaryDirectory() as scratch:
            out = Path(scratch)
            for name in ("manifest.json", "events.jsonl"):
                (out / name).write_bytes((source / name).read_bytes())
            report = dict(version=1, manifest_sha256=digest(manifest), trials=[trial], assessments=[score])
            (out / "report.json").write_text(json.dumps(report))
            replay = cli("replay", out)
            self.assertEqual(replay.returncode, 2, replay.stderr)
            summary = json.loads(replay.stdout)
            self.assertTrue(summary["assessment_mismatch"])
            self.assertTrue(summary["failed"])
            result = study_report.read(out)
            self.assertFalse(result["complete"])
            self.assertTrue(result["failed"])
            self.assertEqual(result["reconciliation"]["failed_checks"], 20)
            self.assertEqual(result["samples"][trial["trial_id"]]["saved_assessment"], score)
            self.assertTrue(result["evidence_gaps"][trial["trial_id"]]["assessment_mismatch"])

    def test_replay_rejects_drift_and_reports_missing_rows_even_with_a_saved_pass(self):
        out = HERE / "fixtures" / "small-text" / "pass"
        report = json.loads((out / "report.json").read_text())
        manifest = json.loads((out / "manifest.json").read_text())
        trial_id = manifest["planned"][0]["trial_id"]
        stream = (out / "events.jsonl").read_text()
        for name, change in [
            ("manifest.json", json.dumps(dict(manifest, wire_limit=999999))),
            ("report.json", json.dumps(dict(report, version=99))),
            ("events.jsonl", stream.replace('"seq": 1,', '"seq": 0,', 1)),
            ("report.json", json.dumps(dict(report, assessments=[]))),
            ("report.json", json.dumps(dict(report, trials=[]))),
        ]:
            with self.subTest(change=change[:60]), tempfile.TemporaryDirectory() as scratch:
                for file in out.iterdir():
                    (Path(scratch) / file.name).write_text(change if file.name == name else file.read_text())
                replay = cli("replay", scratch)
                self.assertEqual(replay.returncode, 2, replay.stderr)
                if name == "report.json" and not json.loads(change)["trials"]:
                    self.assertEqual(json.loads(replay.stdout)["missing"], [trial_id])

    def test_mechanical_success_requires_actual_observations_and_no_semantic_scores(self):
        manifest, trials, _, events = read_run(HERE / "fixtures" / "small-text" / "pass")
        trial, = trials
        history = next(e for e in events if e["kind"] == "history")
        for rule, changed, observations in [
            ("offline_only", dict(trial, semantic_judgments=[{"passed": True}]), events),
            ("main_ids", trial, [e for e in events if e["kind"] != "main" or e["turn"] != "004"]),
            ("memory_assertions", dict(trial, issue_count=1), events),
            ("durable_history", trial, [dict(e, messages=history["messages"][:-1]) if e is history else e for e in events]),
        ]:
            with self.subTest(rule=rule):
                result = assess(manifest, changed, observations)
                self.assertEqual(result["verdict"], "fail")
                self.assertIn(rule, [c["rule"] for c in result["checks"] if not c["passed"]])

    @unittest.skipUnless(os.name == "posix", "uses a POSIX fixture executable")
    def test_failure_preserves_private_evidence_and_cleans_isolated_home(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            out = root / "run"
            daemon = root / "fixture-daemon"
            daemon.write_text(f'''#!{sys.executable}
import os, pathlib
home = pathlib.Path.home()
assert "METHEUS_MEMORY_EVAL_OPENAI_API_KEY" not in os.environ
assert "host_tools_enabled = false" in (home / ".metheus/config.toml").read_text()
pathlib.Path(__file__).with_suffix(".home").write_text(str(home))
print("invalid readiness token SECRET")
''')
            daemon.chmod(0o700)
            result = cli("run", "--daemon", daemon, "--out", out)
            self.assertEqual(result.returncode, 2, result.stderr)
            self.assertFalse(Path(daemon.with_suffix(".home").read_text()).exists())
            self.assertFalse(json.loads(result.stdout)["complete"])
            report = json.loads((out / "report.json").read_text())
            self.assertEqual(report["trials"][0]["cleanup"], "verified")
            self.assertEqual(report["assessments"][0]["verdict"], "execution_error")
            self.assertEqual(out.stat().st_mode & 0o777, 0o700)
            before = {path: path.read_bytes() for path in out.iterdir()}
            for path, contents in before.items():
                self.assertEqual(path.stat().st_mode & 0o777, 0o400)
                self.assertNotIn(b"SECRET", contents)
                self.assertNotIn(tmp.encode(), contents)
            self.assertEqual(cli("replay", out).returncode, 2)
            self.assertEqual(cli("run", "--daemon", daemon, "--out", out).returncode, 2)
            self.assertEqual(before, {path: path.read_bytes() for path in out.iterdir()})

    @unittest.skipUnless(DAEMON.is_file(), "build metheus-agent-daemon to exercise loopback")
    def test_one_token_check_fails_every_measured_request_on_replay(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "run"
            result = cli("run", "--daemon", DAEMON, "--out", out, "--wire-limit", "1")
            self.assertEqual(result.returncode, 1, result.stderr)
            report = json.loads((out / "report.json").read_text())
            assessment, = report["assessments"]
            failures = [check for check in assessment["checks"] if not check["passed"]]
            self.assertEqual([c["rule"] for c in failures], ["wire_limit"] * 20)
            self.assertEqual([c["turn"] for c in failures], [f"{n:03d}" for n in range(1, 21)])
            self.assertEqual(assessment["verdict"], "fail")
            self.assertTrue(report["summary"]["complete"])
            self.assertEqual(report["summary"]["failed_checks"], 20)
            replay = cli("replay", out)
            self.assertEqual(replay.returncode, 1, replay.stderr)
            self.assertEqual(json.loads(replay.stdout), report["summary"])

    @unittest.skipUnless(DAEMON.is_file(), "build metheus-agent-daemon to exercise loopback")
    def test_real_daemon_round_trip(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "run"
            result = cli("run", "--daemon", DAEMON, "--out", out)
            self.assertEqual(result.returncode, 0, result.stderr)
            report = json.loads((out / "report.json").read_text())
            trial, = report["trials"]
            self.assertEqual(trial["status"], "completed")
            self.assertEqual(trial["task_state"], "committed")
            self.assertEqual(report["summary"]["failed_checks"], 0)
            self.assertEqual(trial["cleanup"], "verified")
            self.assertEqual(trial["semantic_judgments"], [])
            self.assertEqual(report["assessments"][0]["verdict"], "pass")
            events = [json.loads(line) for line in (out / "events.jsonl").read_text().splitlines()]
            self.assertEqual([e["seq"] for e in events], list(range(1, len(events) + 1)))
            markers = [f"{n:03d}" for n in range(1, 21)]
            for kind in ("turn", "main"):
                self.assertEqual([e["turn"] for e in events if e["kind"] == kind], markers)
            self.assertEqual(sum(e["kind"] == "setup" for e in events), 1)
            self.assertTrue(any(e["kind"] == "observer" for e in events))
            history = events[trial["effects"][0] - 1]
            self.assertEqual(history["kind"], "history")
            self.assertEqual(len(history["messages"]), 40)
            self.assertNotIn("Acknowledged", (out / "events.jsonl").read_text())
            self.assertNotIn("OMFIX", (out / "events.jsonl").read_text())
            replay = cli("replay", out)
            self.assertEqual(replay.returncode, 0, replay.stderr)
            self.assertEqual(json.loads(replay.stdout), report["summary"])
