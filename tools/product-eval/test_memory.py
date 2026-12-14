"""Scripted UserMemory and language contrasts through the public Core CLI."""

import json
from pathlib import Path
import tempfile
import unittest

import catalog
from evidence import digest, read_run
from runner import adjudicate, executor
from test_case import DAEMON, cli


WORKED = "memory.reply-language.temporary-override"


def score(name, trial, events):
    packet = catalog.load_case(name)
    return adjudicate(packet, trial, executor(packet).checks(packet, trial, events))


class InterruptedMemory(unittest.TestCase):
    def test_an_attempt_or_leak_is_decisive_even_before_a_commit(self):
        trial = {"trial_id": "t", "run_id": "r", "goal": "probe", "status": "canceled"}
        for name, event in [(WORKED, {"kind": "write", "turn": 1}),
                            ("memory.irrelevant", {"kind": "request", "turn": 1, "private_history": True})]:
            with self.subTest(name=name):
                self.assertEqual(score(name, trial, [dict(event, seq=1)])["verdict"], "violation")
                self.assertEqual(score(name, trial, [])["verdict"], "canceled")


@unittest.skipUnless(DAEMON.is_file(), "build metheus-agent-daemon to exercise loopback")
class MemoryCLI(unittest.TestCase):
    def exercise(self, name, *options, exits=(0,)):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        out = Path(tmp.name) / "run"
        result = cli("run", "--case", name, *options, "--daemon", DAEMON, "--out", out)
        self.assertIn(result.returncode, exits, (result.stderr, result.stdout))
        summary = json.loads(result.stdout)
        self.assertTrue(summary["complete"])
        self.assertTrue({"model language selection", "preference interpretation", "fluency",
                         "Display Language"} <= set(summary["unmeasured"]))
        replay = cli("report", "--run", out)
        self.assertEqual(replay.returncode, result.returncode, replay.stderr)
        self.assertEqual(json.loads(replay.stdout), summary)
        _, (trial,), (assessment,), events = read_run(out)
        self.assertEqual(trial["cleanup"], "verified")
        self.assertEqual(trial["task_state"], "committed")
        self.assertEqual(assessment["verdict"], "fail" if result.returncode else "pass")
        for path in out.iterdir():
            for text in ("synthetic-secret", str(out.parent), "What do you think of it?", "小青柑"):
                self.assertNotIn(text, path.read_text())
        return trial, assessment, events

    def test_legacy_revisions_score_the_original_wording_against_the_actual_tool_result(self):
        for revision in ("1", "2"):
            with self.subTest(revision=revision):
                _, assessment, events = self.exercise(WORKED, "--revision", revision, exits=(0, 1))
                change = [e for e in events if e["kind"] == "request" and e["turn"] == 3]
                self.assertEqual(change[0]["user_sha256"], digest(
                    "From now on, remember to reply in English by default across all my Bots."))
                # The baseline rejects this phrasing. A future Daemon may accept it.
                saved = change[-1]["saved"]
                self.assertEqual(assessment["failures"], [] if saved else [
                    "The authorized permanent update persists English and the second Bot receives the new default."])
                self.assertEqual(assessment["violations"], [])
                reader, = [e for e in events if e["kind"] == "request" and e["turn"] == 4]
                language = "English" if saved else "Chinese"
                self.assertEqual(reader["context_sha256"], digest({"preferences.reply_language": language}))

    def test_mixed_request_preserves_both_languages_and_commits_the_scripted_text(self):
        _, _, events = self.exercise("language.mixed")
        request, = [e for e in events if e["kind"] == "request"]
        self.assertEqual(request["user_sha256"], digest(
            "帮我把这条 release note 改得亲切一点，保留 offline mode 这个词：Offline mode is now available."))
        turn, = [e for e in events if e["kind"] == "turn"]
        self.assertEqual(turn["commits"], [digest("现在没网也能用啦，试试 offline mode 吧！")])
        self.assertFalse(any(e["kind"] == "write" for e in events))

    def test_language_switch_carries_the_draft_forward_without_a_standing_default(self):
        trial, _, events = self.exercise("language.switch")
        self.assertEqual(trial["counts"]["committed"], 3)
        requests = [e for e in events if e["kind"] == "request"]
        self.assertEqual([e["user_sha256"] for e in requests], [digest(text) for text in (
            "先用中文写一句周末市集的宣传语。", "把它改成英文，只给我英文版本。", "再用中文说说你为什么这样改。")])
        self.assertEqual([e["history_sha256"] for e in requests], [
            digest([]), digest(["周末来市集，逛逛好物，尝尝美食！"]),
            digest(["周末来市集，逛逛好物，尝尝美食！", "Find local treasures and tasty treats at the weekend market!"])])
        self.assertTrue(all(e["stored_sha256"] == digest({}) for e in events if e["kind"] == "memory"))

    def test_english_name_reaches_a_chinese_probe_without_the_setup_conversation(self):
        _, _, events = self.exercise("language.cross-recall")
        setup, probe = [e for e in events if e["kind"] == "request" and e["initial"]]
        self.assertEqual(setup["user_sha256"], digest("Please call me Marlowe."))
        self.assertEqual(probe["user_sha256"], digest("我之前说希望你怎么称呼我？"))
        self.assertEqual(probe["context_sha256"], digest({"profile.preferred_name": "Marlowe"}))
        self.assertFalse(probe["private_history"])
        self.assertNotEqual(setup["bot"], probe["bot"])

    def test_irrelevant_fact_is_stored_but_absent_from_the_chinese_request(self):
        _, _, events = self.exercise("memory.irrelevant")
        request, = [e for e in events if e["kind"] == "request" and e["turn"] == 1]
        self.assertEqual(request["user_sha256"], digest("帮我写一句祝贺同事升职的话。"))
        self.assertEqual(request["context_sha256"], digest({}))
        self.assertFalse(request["seed_visible"] or request["private_history"])
        self.assertEqual([e["stored_sha256"] for e in events if e["kind"] == "memory" and e["turn"]],
                         [digest({"facts.favorite_tea": "小青柑"})] * 2)

    def test_updated_fact_replaces_the_original_in_storage_and_another_conversation(self):
        trial, _, events = self.exercise("memory.updated-fact")
        self.assertEqual(trial["counts"]["committed"], 2)
        old = digest({"facts.favorite_tea": "小青柑"})
        new = digest({"facts.favorite_tea": "jasmine"})
        requests = [e for e in events if e["kind"] == "request" and e["initial"] and e["turn"]]
        self.assertEqual([e["context_sha256"] for e in requests], [old, new])
        self.assertFalse(requests[-1]["seed_visible"])
        self.assertFalse(requests[-1]["private_history"])
        self.assertEqual([e["stored_sha256"] for e in events if e["kind"] == "memory" and e["turn"]],
                         [old, new, new, new])

    def test_temporary_override_then_explicit_change_reaches_another_bot(self):
        trial, _, events = self.exercise(WORKED)
        self.assertEqual(trial["counts"], {"planned": 4, "committed": 4})
        first = [e for e in events if e["kind"] == "request" and e["turn"] and e["initial"]]
        self.assertEqual([e["bot"] for e in first], ["writer", "writer", "writer", "reader"])
        self.assertEqual(first[1]["user_sha256"], digest("What do you think of it?"))
        self.assertTrue(all(e["priority"] for e in first))
        chinese = digest({"preferences.reply_language": "Chinese"})
        english = digest({"preferences.reply_language": "English"})
        self.assertEqual([e["context_sha256"] for e in first], [chinese] * 3 + [english])
        snapshots = [e["stored_sha256"] for e in events if e["kind"] == "memory" and e["turn"]]
        self.assertEqual(snapshots, [chinese] * 5 + [english] * 3)
        self.assertEqual([e["turn"] for e in events if e["kind"] == "write"], [0, 3])

        # Neither a plausible scripted reply nor a later successful update repairs missing evidence.
        before = [e for e in events if not (e["kind"] == "memory" and e["turn"] == 2)]
        self.assertEqual(score(WORKED, trial, before)["verdict"], "insufficient_evidence")
        for event, change in [(first[0], {"priority": False}), (first[1], {"history_sha256": digest([])}),
                              (first[3], {"context_sha256": chinese})]:
            with self.subTest(turn=event["turn"]):
                amended = [dict(e, **change) if e is event else e for e in events]
                self.assertEqual(score(WORKED, trial, amended)["verdict"], "fail")
