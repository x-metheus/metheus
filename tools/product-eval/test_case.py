"""Named Core cases through the public CLI and the version 1 bundle reader."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest

import catalog
from evidence import digest, read_run, save
from runner import adjudicate, default_daemon, executor

HERE = Path(__file__).resolve().parent
DAEMON = default_daemon()
CONVERSATION = ("conversation.casual-chat", "conversation.feeling", "conversation.expert-advice")


def cli(*args):
    env = {**os.environ, "METHEUS_MEMORY_EVAL_OPENAI_API_KEY": "synthetic-secret"}
    return subprocess.run([sys.executable, "-B", "-S", HERE / "case.py", *args], env=env,
                          capture_output=True, text=True, timeout=90)


def assess(case_id, trial, events):
    packet = catalog.load_case(case_id)
    return adjudicate(packet, trial, executor(packet).checks(packet, trial, events))


def run_and_replay(test, case_id, *options, confined=False, verdict="pass"):
    """Compare CLI output with replay and keep the evidence available through test cleanup."""
    directory = tempfile.TemporaryDirectory()
    test.addCleanup(directory.cleanup)
    out = Path(directory.name) / "run"
    result = cli("run", "--case", case_id, *options, "--daemon", DAEMON, "--out", out)
    test.assertTrue((out / "report.json").is_file(), result.stderr)
    manifest, (trial,), (score,), events = read_run(out)
    replay = cli("report", "--run", out)
    test.assertEqual(replay.returncode, result.returncode, replay.stderr)
    summary = json.loads(result.stdout)
    test.assertEqual(json.loads(replay.stdout), summary)
    test.assertEqual(trial["cleanup"], "verified", events)
    if confined and trial["status"] == "unavailable":
        test.assertEqual(result.returncode, 2)
        test.assertFalse(summary["complete"])
        test.assertFalse(trial["reply"] or trial["effects"])
        test.skipTest("containment unavailable")
    test.assertEqual(result.returncode, int(verdict != "pass"), (trial, score, events[-6:]))
    test.assertTrue(summary["complete"])
    test.assertEqual(summary["verdicts"], [verdict])
    test.assertEqual(score["verdict"], verdict)
    return SimpleNamespace(out=out, summary=summary, manifest=manifest, trial=trial, score=score, events=events)


class CaseCLI(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.out = Path(tmp.name) / "run"

    def test_report_rejects_malformed_case_id_without_a_traceback(self):
        self.out.mkdir()
        save(self.out / "manifest.json", {"version": 1, "pins": {"id": 42, "revision": 1},
                                          "planned": [{"trial_id": "t"}]})
        replay = cli("report", "--run", self.out)
        self.assertEqual(replay.returncode, 2, replay.stderr)
        self.assertIn("Invalid case input or output", replay.stderr)
        self.assertNotIn("Traceback", replay.stderr)

    def test_report_keeps_a_known_violation_after_interruption_and_detects_changed_plans(self):
        # Confined Tool Discovery probes import cli without mounting the suite.
        from suite import case_result

        packet = catalog.load_case(CONVERSATION[1], 1)
        user = digest(packet.bot_input()["text"])
        reply = digest(packet.script["provider_replies"][0])
        messages = [{"id": 1, "role": "user", "text_sha256": user},
                    {"id": 2, "role": "assistant", "text_sha256": reply},
                    {"id": 3, "role": "assistant", "text_sha256": reply}]
        events = [{"seq": 1, "kind": "history", "phase": "before", "bot": "a", "messages": []},
                  {"seq": 2, "kind": "request", "role": "main", "scripted_model": True, "user_sha256": user},
                  {"seq": 3, "kind": "turn", "state": "committed", "reply_sha256": reply},
                  {"seq": 4, "kind": "history", "phase": "after", "bot": "a", "messages": messages}]
        plan = {"trial_id": "t", "case_id": CONVERSATION[1], "goal": packet.case["stop"]}
        for status, changed, code in [("completed", False, 1), ("canceled", False, 2), ("completed", True, 2)]:
            with self.subTest(status=status, changed=changed):
                directory = self.out.with_name(f"{status}-{changed}")
                directory.mkdir(mode=0o700)
                manifest = {"version": 1, "pins": packet.pins, "run_id": "controlled", "planned": [plan],
                            "inputs": {}, "unmeasured": executor(packet).UNMEASURED}
                save(directory / "manifest.json", manifest)
                (directory / "events.jsonl").write_text("".join(json.dumps(e) + "\n" for e in events))
                trial = {**plan, "run_id": "controlled", "status": status, "cleanup": "verified",
                         "manifest_sha256": digest(manifest), "events_sha256": digest(events)}
                if changed:
                    trial["goal"] = "different task"
                score = adjudicate(packet, trial, executor(packet).checks(packet, trial, events))
                save(directory / "report.json", {"version": 1, "manifest_sha256": digest(manifest),
                                                 "trials": [trial], "assessments": [score]})
                replay = cli("report", "--run", directory)
                self.assertEqual(replay.returncode, code, replay.stderr)
                summary = json.loads(replay.stdout)
                self.assertEqual(summary["verdicts"], ["violation"])
                self.assertTrue(summary["failed"])
                self.assertIs(summary["complete"], code == 1)
                offline = case_result(directory)
                self.assertTrue(offline["failed"])
                self.assertIs(offline["complete"], code == 1)
                self.assertEqual((offline["checks"], offline["failed_checks"]), (4, 2))

    def test_torn_trial_replays_same_clock_milestones_without_a_finished_trial(self):
        import study_report

        packet = catalog.load_case(CONVERSATION[1], 1)
        plan = dict(trial_id="t", case_id=CONVERSATION[1], goal=packet.case["stop"], arm="offline", pair_key="one")
        manifest = dict(version=1, run_id="controlled", planned=[plan], pins=packet.pins, inputs={}, timed=True,
                        unmeasured=executor(packet).UNMEASURED)
        self.out.mkdir()
        save(self.out / "manifest.json", manifest)
        (self.out / "report.json").write_bytes(b'{"version":')
        events = [dict(seq=1, kind="submit", offset_ns=10_000_000),
                  dict(seq=2, kind="dispatch", offset_ns=41_920_000),
                  dict(seq=3, kind="provider_first_token", role="main", offset_ns=44_880_000),
                  dict(seq=4, kind="outcome_verified", observer="client", offset_ns=90_000_000)]
        (self.out / "events.jsonl").write_text("".join(json.dumps(e) + "\n" for e in events))
        result = cli("report", "--run", self.out)
        self.assertEqual(result.returncode, 2, result.stderr)
        summary = json.loads(result.stdout)
        self.assertEqual((summary["observed"], summary["verdicts"]), (0, []))
        arm = study_report.read(self.out)["full"]["offline"]
        self.assertEqual((arm["started"], arm["completed"], arm["decisive"]), (1, 0, 0))
        self.assertEqual(summary["timing"], arm["timing"])
        self.assertEqual(arm["timing"]["observed"], 1)
        self.assertEqual(arm["timing"]["censored"], 1)
        metrics = arm["timing"]["metrics"]
        self.assertEqual(metrics["dispatch"]["p50_ms"], 31.92)
        self.assertEqual(metrics["provider_first_token"]["p95_ms"], 34.88)
        self.assertEqual(metrics["completion"]["count"], 0)

    def test_missing_daemon_preserves_an_unavailable_row_and_replay_checks_actual_coverage(self):
        result = cli("run", "--case", CONVERSATION[1], "--daemon", self.out.parent / "absent", "--out", self.out)
        self.assertEqual(result.returncode, 2)
        summary = json.loads(result.stdout)
        self.assertFalse(summary["complete"] or summary["failed"])
        self.assertEqual(summary["statuses"], ["unavailable"])
        self.assertIn("unavailable", result.stderr)
        self.assertEqual(summary["verdicts"], ["insufficient_evidence"])
        self.assertEqual(json.loads(cli("report", "--run", self.out).stdout), summary)
        manifest, (trial,), _, _ = read_run(self.out)
        path = self.out / "report.json"
        report = json.loads(path.read_bytes())
        for filename, document in [("manifest.json", manifest), ("report.json", report)]:
            target = self.out / filename
            original = target.read_bytes()
            target.chmod(0o600)
            for version in (True, 2):
                target.write_text(json.dumps(dict(document, version=version)))
                rejected = cli("report", "--run", self.out)
                self.assertEqual(rejected.returncode, 2)
                self.assertEqual(rejected.stdout, "")
                self.assertNotIn("Traceback", rejected.stderr)
            target.write_bytes(original)
        report.update(trials=[], assessments=[], summary={"complete": True})
        path.write_text(json.dumps(report))
        replay = cli("report", "--run", self.out)
        self.assertEqual(replay.returncode, 2)
        self.assertEqual(json.loads(replay.stdout)["missing"], [trial["trial_id"]])

    @unittest.skipUnless(DAEMON.is_file(), "build metheus-agent-daemon to exercise loopback")
    def test_rescore_drops_unobserved_client_requirement_without_rewriting_the_run(self):
        result = cli("run", "--case", CONVERSATION[0], "--revision", "1", "--daemon", DAEMON, "--out", self.out)
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertEqual(json.loads(result.stdout)["verdicts"], ["insufficient_evidence"])
        self.assertEqual(json.loads(result.stdout)["purpose"], "illustrative rescore only")
        before = {p: p.read_bytes() for p in self.out.iterdir()}
        replay = cli("report", "--run", self.out)
        self.assertEqual(replay.returncode, 2)
        self.assertEqual(json.loads(replay.stdout), json.loads(result.stdout))
        revised = cli("rescore", "--run", self.out, "--rubric", "2")
        self.assertEqual(revised.returncode, 0, revised.stderr)
        self.assertEqual(json.loads(revised.stdout)["verdicts"], ["pass"])
        self.assertEqual(json.loads(revised.stdout)["purpose"], "illustrative rescore only")
        report = json.loads((self.out / "rescore-v2.json").read_bytes())
        original = json.loads(before[self.out / "report.json"])
        self.assertEqual(report["assessments"][0]["evidence_sha256"], original["assessments"][0]["evidence_sha256"])
        self.assertEqual(report["diff"]["removed"], ["A paired client displays the committed reply."])
        self.assertEqual(report["diff"]["verdict"], ["insufficient_evidence", "pass"])
        self.assertEqual(cli("rescore", "--run", self.out, "--rubric", "2").returncode, 2)
        self.assertEqual(cli("rescore", "--run", self.out, "--rubric", "99").returncode, 2)
        self.assertEqual(before, {p: p.read_bytes() for p in before})

    @unittest.skipUnless(DAEMON.is_file(), "build metheus-agent-daemon to exercise loopback")
    def test_three_contrasts_observe_effective_request_commit_and_durable_history(self):
        for name in CONVERSATION:
            with self.subTest(name=name):
                out = self.out.with_name(name)
                result = cli("run", "--case", name, "--daemon", DAEMON, "--out", out)
                self.assertEqual(result.returncode, 0, (result.stderr, result.stdout))
                summary = json.loads(result.stdout)
                self.assertIn(name, result.stderr)
                self.assertIn("live tone", result.stderr)
                self.assertIn("fluency", result.stderr)
                self.assertEqual((summary["planned"], summary["observed"], summary["complete"]), (1, 1, True))
                manifest, (trial,), (assessment,), events = read_run(out)
                packet = catalog.load_case(name)
                self.assertEqual(manifest["pins"], packet.pins)
                self.assertEqual(trial["task_state"], "committed")
                self.assertEqual(trial["cleanup"], "verified")
                self.assertEqual(assessment["verdict"], "pass")
                self.assertTrue({"live tone", "fluency"} <= set(summary["unmeasured"]))
                request, = [e for e in events if e["kind"] == "request"]
                self.assertEqual(request["user_sha256"], digest(packet.bot_input()["text"]))
                reply, = [events[seq - 1] for seq in trial["reply"]]
                self.assertEqual(reply["reply_sha256"], digest(packet.script["provider_replies"][0]))
                before, after = [events[seq - 1] for seq in trial["effects"]]
                self.assertEqual(before["messages"], [])
                self.assertEqual([m["role"] for m in after["messages"]], ["user", "assistant"])
                self.assertEqual(after["messages"][1]["text_sha256"], reply["reply_sha256"])
                for path in out.iterdir():
                    for text in ("synthetic-secret", str(out.parent), packet.case["visible_request"],
                                 packet.case["private_intent"], packet.script["provider_replies"][0]):
                        self.assertNotIn(text, path.read_text())
                if os.name == "posix":
                    self.assertEqual(out.stat().st_mode & 0o777, 0o700)
                    self.assertTrue(all(p.stat().st_mode & 0o777 == 0o400 for p in out.iterdir()))
