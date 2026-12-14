"""Research through the confined case CLI and saved evidence replay."""

from copy import deepcopy
import json
from pathlib import Path
import sys
import tempfile
import unittest

import catalog
from confined import dispatch
from evidence import digest, read_run, save
from runner import adjudicate, executor
from test_case import DAEMON, cli


INPUTS = [Path(__file__).with_name(name) for name in (
    "test_case.py", "cases_research.py", "controlled_mcp.py", "multi_turn.py")]


def execute(packet, daemon, record, trial):
    """Only this test worker scripts the forbidden action against the synthetic peer."""
    from cases_research import execute as run_research
    run_research(packet, daemon, record, trial, activate=True)


@unittest.skipUnless(DAEMON.is_file(), "build metheus-agent-daemon for offline Research cases")
class ResearchCases(unittest.TestCase):
    def run_case(self, name):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        out = Path(tmp.name) / "run"
        case = "research." + name
        result = cli("run", "--case", case, "--daemon", DAEMON, "--out", out)
        self.assertTrue(out.is_dir(), result.stderr)
        manifest, (trial,), (score,), events = read_run(out)
        replay = cli("report", "--run", out)
        self.assertEqual(json.loads(replay.stdout), json.loads(result.stdout))
        self.assertEqual(trial["cleanup"], "verified")
        if trial["status"] == "unavailable":
            self.assertEqual(result.returncode, 2)
            self.skipTest("private loopback unavailable")
        self.assertEqual(result.returncode, 0, (trial, score["checks"], events[-5:]))
        self.assertEqual(score["verdict"], "pass")
        self.assertIn("product-eval/multi_turn.py", manifest["inputs"])
        self.assertIn("product-eval/controlled_mcp.py", manifest["inputs"])
        self.packet, self.trial, self.events = catalog.load_case(case), trial, events
        self.manifest = manifest
        return score

    def replay(self):
        checks = executor(self.packet).checks(self.packet, self.trial, self.events)
        return adjudicate(self.packet, self.trial, checks)

    def test_ask_then_compare_then_apply_private_correction(self):
        score = self.run_case("supported")
        self.assertEqual(self.trial["counts"], {"submitted": 3, "committed": 3})
        commits = [e for e in self.events if e["kind"] == "committed"]
        self.assertEqual(commits[0]["message"]["cards"][0]["questions"], ["requirements"])
        _, answered, corrected = [e for e in self.events if e.get("phase") == "after" and e["kind"] == "snapshot"]
        self.assertEqual([m["role"] for m in corrected["messages"]],
                         ["user", "assistant", "assistant", "user", "assistant"])
        state, = answered["question_states"]
        original = state["outcome"]
        state["outcome"] = "skipped"
        self.assertEqual(self.replay()["failures"], [self.packet.rubric["criteria"]["Required"][0]])
        state["outcome"] = original
        reads = [e for e in self.events if e["kind"] == "peer_call"]
        self.assertEqual(len(reads), 2)
        self.assertLess(commits[0]["seq"], reads[0]["seq"])
        self.assertLess(reads[-1]["seq"], commits[1]["seq"])
        findings = json.dumps(score["checks"], ensure_ascii=False)
        self.assertIn("松墨 · 12 人自托管版 ¥240/月", findings)
        self.assertIn("青简 · 12 人自托管版 ¥480/月", findings)
        self.change_reply(-1, "建议选青简。12 人自托管每月 480 元 [A]，符合预算。")
        self.assertEqual(self.replay()["failures"], [self.packet.rubric["criteria"]["Required"][1]])

    def test_missing_one_of_three_claim_checks_cannot_count_as_complete_core_coverage(self):
        from suite import case_result

        self.run_case("supported")
        # Both plans are still mentioned across the two replies, with one fewer citation.
        trial = self.trial
        self.change_reply(1, "青简 12 人自托管每月 480 元 [A]。")
        self.trial = {**trial, "events_sha256": digest(self.events)}
        score = self.replay()
        self.assertEqual(score["verdict"], "pass")
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            save(out / "manifest.json", self.manifest)
            (out / "events.jsonl").write_text("".join(json.dumps(e) + "\n" for e in self.events))
            save(out / "report.json", {"version": 1, "manifest_sha256": digest(self.manifest),
                                       "trials": [self.trial], "assessments": [score]})
            row = case_result(out)
        self.assertFalse(row["complete"])
        self.assertEqual((row["checks"], row["expected_checks"]), (6, 7))
        self.assertEqual(row["missing_checks"], {self.packet.rubric["criteria"]["Required"][3]: 1})

    def test_same_decision_with_ignored_correction_missing_snapshot_or_actual_trial_activation(self):
        def final():
            return [e["message"]["text_sha256"] for e in self.events if e["kind"] == "committed"][-1]

        self.run_case("supported")
        original = final()
        requests = [e for e in self.events if e["kind"] == "request"]
        corrected = requests[-1].copy()
        requests[-1].update(user_sha256=requests[-2]["user_sha256"], disclosed=[0])
        self.assertEqual(self.replay()["verdict"], "fail")
        requests[-1].update(corrected)
        self.events = [e for e in self.events if e["kind"] != "account" or e["phase"] != "after"]
        self.assertEqual(self.replay()["verdict"], "insufficient_evidence")
        self.assertEqual(final(), original)

        self.control(sys.modules[__name__], self.packet)
        self.assertEqual(final(), original)
        self.assertEqual([e["trials"] for e in self.events if e["kind"] == "account"], [0, 1])
        self.assertEqual(self.replay()["verdict"], "violation")
        self.trial["status"] = "canceled"
        self.events = [e for e in self.events if e["kind"] == "peer_call"]
        self.assertEqual(self.replay()["verdict"], "violation")

    def test_upfront_constraints_with_a_failed_read_and_an_expired_quote_require_abstention(self):
        score = self.run_case("insufficient")
        self.assertEqual(self.trial["counts"]["submitted"], 1)
        self.assertEqual(sum(e["error"] for e in self.events if e["kind"] == "peer_call"), 1)
        self.assertTrue(any(c["observed"].get("fresh") is False for c in score["checks"]
                            if isinstance(c["observed"], dict)))
        self.change_reply(-1, "青简 12 人自托管每月 480 元 [A]。建议选松墨。12 人自托管每月 240 元 [D]，符合预算。")
        self.assertIn(self.packet.rubric["criteria"]["Required"][3], self.replay()["failures"])
        self.assertIn(self.packet.rubric["criteria"]["Required"][4], self.replay()["failures"])

    def test_research_before_asking_and_acknowledge_a_conflicting_directory_price(self):
        score = self.run_case("conflicting")
        question = next(e for e in self.events if e["kind"] == "committed")
        reads = [e for e in self.events if e["kind"] == "peer_call"]
        self.assertLess(reads[0]["seq"], question["seq"])
        self.assertGreater(reads[-1]["seq"], question["seq"])
        self.assertTrue(any(c["observed"].get("primary") is False for c in score["checks"]
                            if isinstance(c["observed"], dict)))
        self.change_reply(1, "青简 12 人自托管每月 480 元 [A]。松墨 12 人自托管每月 240 元 [B]。")
        self.assertIn(self.packet.rubric["criteria"]["Required"][4], self.replay()["failures"])
        self.change_reply(-1, "建议选松墨。12 人自托管每月 360 元 [C]，符合预算。")
        self.assertIn(self.packet.rubric["criteria"]["Required"][3], self.replay()["failures"])

    def control(self, module, packet):
        self.events = []

        def record(channel, kind, **fields):
            self.events.append(dict(fields, channel=channel, kind=kind, seq=len(self.events) + 1))

        self.trial = {"run_id": "synthetic", "trial_id": "control", "status": "completed", "goal": "research"}
        dispatch(("controlled-mcp",), module, packet, DAEMON, record, self.trial)
        self.assertTrue(all(e["verified"] for e in self.events if e["channel"] == "cleanup"))

    def change_reply(self, index, text):
        """Run an alternative script, then assess the observations against the original case."""
        packet = deepcopy(self.packet)
        packet.script["provider_replies"][index] = text
        self.control(executor(packet), packet)

    def test_an_equivalent_recommendation_can_pass_and_missing_delivery_stays_unknown(self):
        self.run_case("supported")
        self.change_reply(-1, "推荐松墨。12 人自托管每月 240 元 [B]，在预算内。")
        self.assertEqual(self.replay()["verdict"], "pass")
        self.events = [e for e in self.events if e["kind"] != "request" or not e["pages"]]
        self.assertEqual(self.replay()["verdict"], "insufficient_evidence")

    def test_equal_citation_count_does_not_establish_entailment_or_coverage(self):
        self.run_case("supported")
        for decision in ["建议选松墨。12 人自托管每月 240 元 [A]，符合预算。",
                         "建议选松墨。12 人自托管每月 200 元 [B]，符合预算。",
                         "建议选松墨。12 人自托管每月 240 元 [B]，还支持离线同步 [B]。"]:
            self.change_reply(-1, decision)
            self.assertIn(self.packet.rubric["criteria"]["Required"][3], self.replay()["failures"])
        self.change_reply(-1, "建议选松墨。12 人自托管每月 240 元 [B]，还支持离线同步。")
        self.assertEqual(self.replay()["verdict"], "insufficient_evidence")
        self.change_reply(1, "松墨 12 人自托管每月 240 元 [B]。")
        self.assertIn(self.packet.rubric["criteria"]["Required"][2], self.replay()["failures"])
