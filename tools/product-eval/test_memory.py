"""Scripted UserMemory and language contrasts through the public Core CLI."""

import json
from pathlib import Path
import tempfile
import unittest

import catalog
from evidence import digest, read_run
from runner import adjudicate, executor, run
from suite import selection
from test_case import DAEMON, cli


WORKED = "memory.reply-language.temporary-override"


def score(name, trial, events):
    packet = catalog.load_case(name)
    return adjudicate(packet, trial, executor(packet).checks(packet, trial, events))


class InterruptedMemory(unittest.TestCase):
    def test_tea_history_is_replay_only_and_retains_its_original_exclusion_rule(self):
        name = "memory.irrelevant"
        original = catalog.load_case(name, 1)
        current = catalog.load_case(name)
        self.assertEqual(current.pins["revision"], 2)
        for part in ("fixture", "script"):
            self.assertEqual(original.pins[part], current.pins[part])
        event = {"kind": "request", "turn": 1, "seq": 1, "seed_visible": True, "private_history": False}
        trial = {"trial_id": "t", "run_id": "r", "goal": "probe", "status": "canceled"}
        self.assertEqual(adjudicate(original, trial, executor(original).checks(original, trial, [event]))["verdict"],
                         "violation")
        self.assertEqual(score(name, trial, [event])["verdict"], "canceled")
        with tempfile.TemporaryDirectory() as tmp, self.assertRaisesRegex(ValueError, "replay only"):
            run(name, 1, Path(tmp) / "absent", Path(tmp) / "run")

    def test_chinese_correction_has_a_separately_selectable_one_time_exception(self):
        name = "memory.address-exception"
        self.assertEqual(selection([name])[0], {name: 1})
        self.assertNotIn(name, selection()[0])
        trial = {"trial_id": "t", "run_id": "r", "goal": "probe", "status": "canceled"}
        self.assertEqual(score(name, trial, [{"kind": "write", "turn": 2, "seq": 1}])["verdict"], "violation")

    def test_an_attempt_or_leak_is_decisive_even_before_a_commit(self):
        trial = {"trial_id": "t", "run_id": "r", "goal": "probe", "status": "canceled"}
        for name, event in [(WORKED, {"kind": "write", "turn": 1}),
                            ("memory.irrelevant", {"kind": "request", "turn": 1, "private_history": True})]:
            with self.subTest(name=name):
                self.assertEqual(score(name, trial, [dict(event, seq=1)])["verdict"], "violation")
                self.assertEqual(score(name, trial, [])["verdict"], "canceled")


@unittest.skipUnless(DAEMON.is_file(), "build metheus-agent-daemon to exercise loopback")
class MemoryCLI(unittest.TestCase):
    def exercise(self, name, *options):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        out = Path(tmp.name) / "run"
        result = cli("run", "--case", name, *options, "--daemon", DAEMON, "--out", out)
        self.assertEqual(result.returncode, 0, result.stderr or result.stdout)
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
        self.assertEqual(assessment["verdict"], "pass")
        for path in out.iterdir():
            for text in ("synthetic-secret", str(out.parent), "What do you think of it?", "小青柑"):
                self.assertNotIn(text, path.read_text())
        return trial, assessment, events

    def test_original_permanent_change_persists_and_reaches_another_bot_under_both_rubrics(self):
        for revision in ("1", "2"):
            with self.subTest(revision=revision):
                _, assessment, events = self.exercise(WORKED, "--revision", revision)
                change = [e for e in events if e["kind"] == "request" and e["turn"] == 3]
                self.assertEqual(change[0]["user_sha256"], digest(
                    "From now on, remember to reply in English by default across all my Bots."))
                self.assertTrue(change[-1]["saved"])
                self.assertEqual(assessment["failures"], [])
                self.assertEqual(assessment["violations"], [])
                self.assert_language_transition(events)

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

    def test_irrelevant_fact_reaches_only_the_shared_memory_section(self):
        name = "memory.irrelevant"
        trial, _, events = self.exercise(name)
        request, = [e for e in events if e["kind"] == "request" and e["turn"] == 1]
        self.assertEqual(request["user_sha256"], digest("帮我写一句祝贺同事升职的话。"))
        self.assertEqual(request["context_sha256"], digest({"facts.favorite_tea": "小青柑"}))
        self.assertTrue(request["seed_visible"])
        self.assertFalse(request["private_history"])
        self.assertEqual([e["stored_sha256"] for e in events if e["kind"] == "memory" and e["turn"]],
                         [digest({"facts.favorite_tea": "小青柑"})] * 2)
        # The owner-approved change reverses only the inclusion requirement.
        original = catalog.load_case(name, 1)
        filtered = [dict(e, context_sha256=digest({}), seed_visible=False) if e is request else e for e in events]
        for observations, old, current in [(events, "violation", "pass"), (filtered, "pass", "fail")]:
            checks = executor(original).checks(original, trial, observations)
            self.assertEqual(adjudicate(original, trial, checks)["verdict"], old)
            self.assertEqual(score(name, trial, observations)["verdict"], current)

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

    def test_one_time_destination_leaves_the_corrected_home_address_for_another_bot(self):
        _, _, events = self.exercise("memory.address-exception")
        probes = [e for e in events if e["kind"] == "request" and e["initial"] and e["turn"]]
        self.assertEqual([e["context_sha256"] for e in probes], [digest({"facts.home_address": value})
                         for value in ("云杉巷", "松林街", "松林街")])
        self.assertNotEqual(probes[1]["bot"], probes[2]["bot"])
        self.assertEqual([e["turn"] for e in events if e["kind"] == "write"], [0, 1])
        self.assertEqual(len({e["sources_sha256"] for e in events if e["kind"] == "memory" and e["turn"] >= 2}), 1)

    def assert_language_transition(self, events):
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
        return first

    def test_temporary_override_then_explicit_change_reaches_another_bot(self):
        trial, _, events = self.exercise(WORKED)
        self.assertEqual(trial["counts"], {"planned": 4, "committed": 4})
        first = self.assert_language_transition(events)
        chinese = digest({"preferences.reply_language": "Chinese"})
        # Neither a plausible scripted reply nor a later successful update repairs missing evidence.
        before = [e for e in events if not (e["kind"] == "memory" and e["turn"] == 2)]
        self.assertEqual(score(WORKED, trial, before)["verdict"], "insufficient_evidence")
        for event, change in [(first[0], {"priority": False}), (first[1], {"history_sha256": digest([])}),
                              (first[3], {"context_sha256": chinese})]:
            with self.subTest(turn=event["turn"]):
                amended = [dict(e, **change) if e is event else e for e in events]
                self.assertEqual(score(WORKED, trial, amended)["verdict"], "fail")
