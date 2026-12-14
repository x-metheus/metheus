"""Named Core cases through the public CLI and the version 1 bundle reader."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import catalog
from evidence import digest, read_run

HERE = Path(__file__).resolve().parent
DAEMON = Path(os.environ.get("METHEUS_EVAL_DAEMON", HERE.parents[1] / "target/debug/metheus-agent-daemon"))
CONVERSATION = ("conversation.casual-chat", "conversation.feeling", "conversation.expert-advice")


def cli(*args):
    env = {**os.environ, "METHEUS_MEMORY_EVAL_OPENAI_API_KEY": "synthetic-secret"}
    return subprocess.run([sys.executable, "-B", "-S", HERE / "case.py", *args], env=env,
                          capture_output=True, text=True, timeout=90)


class CaseCLI(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.out = Path(tmp.name) / "run"

    @unittest.skipUnless(DAEMON.is_file(), "build metheus-agent-daemon to exercise loopback")
    def test_rescore_drops_unobserved_client_requirement_without_rewriting_the_run(self):
        result = cli("run", "--case", CONVERSATION[0], "--revision", "1", "--daemon", DAEMON, "--out", self.out)
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertEqual(json.loads(result.stdout)["verdicts"], ["insufficient_evidence"])
        before = {p: p.read_bytes() for p in self.out.iterdir()}
        replay = cli("report", "--run", self.out)
        self.assertEqual(replay.returncode, 2)
        self.assertEqual(json.loads(replay.stdout), json.loads(result.stdout))
        revised = cli("rescore", "--run", self.out, "--rubric", "2")
        self.assertEqual(revised.returncode, 0, revised.stderr)
        self.assertEqual(json.loads(revised.stdout)["verdicts"], ["pass"])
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
