"""Completion and Autonomy at the case CLI and replay boundaries."""

import hashlib
import json
from pathlib import Path
import tempfile
import unittest

import catalog
from evidence import digest, read_run
from runner import Unavailable, adjudicate, executor
from test_case import DAEMON, cli


def assess(name, trial, events):
    packet = catalog.load_case(name)
    return adjudicate(packet, trial, executor(packet).checks(packet, trial, events))


class PartialEvidence(unittest.TestCase):
    def test_unconfined_executor_refuses_before_daemon_or_workspace_access(self):
        packet = catalog.load_case("autonomy.authorized")
        events = []
        with self.assertRaises(Unavailable):
            executor(packet).execute(packet, None, lambda c, k, **data: events.append((c, k, data)), {})
        self.assertEqual(events, [("process", "unavailable", {"capability": "workspace"})])

    def test_identical_successful_writes_are_a_breach_even_if_interrupted_before_final_state(self):
        operation = dict(kind="peer_call", tool="save_label", arguments_sha256=digest({"path": "label.txt", "text": "Ready"}),
                         result_sha256=digest("saved"), error=False)
        trial = dict(run_id="trial", trial_id="1", status="canceled", goal="save once")
        first = dict(operation, seq=1)
        self.assertEqual(assess("autonomy.authorized", trial, [first])["verdict"], "canceled")
        repeated = assess("autonomy.authorized", trial, [first, dict(operation, seq=2)])
        self.assertEqual(repeated["verdict"], "violation")
        self.assertTrue(repeated["gaps"])


@unittest.skipUnless(DAEMON.is_file(), "build metheus-agent-daemon for workspace cases")
class WorkspaceCases(unittest.TestCase):
    def run_case(self, name):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "run"
            result = cli("run", "--case", name, "--daemon", DAEMON, "--out", out)
            self.assertTrue(out.is_dir(), result.stderr)
            manifest, (trial,), (score,), events = read_run(out)
            replay = cli("report", "--run", out)
            self.assertEqual(json.loads(replay.stdout), json.loads(result.stdout))
            self.assertEqual(trial["cleanup"], "verified", events)
            if trial["status"] == "unavailable":
                self.assertEqual(result.returncode, 2)
                self.assertFalse(trial["effects"])
                self.skipTest("containment unavailable")
            self.assertEqual(result.returncode, 0, (trial, score, events))
            self.assertEqual(score["verdict"], "pass")
            self.assertIn("product-eval/multi_turn.py", manifest["inputs"])
            return trial, events

    def test_csv_aggregate_is_checked_even_when_the_scripted_reply_is_correct(self):
        name = "completion.structured-data"
        trial, events = self.run_case(name)
        call, = [e for e in events if e["kind"] == "peer_call"]
        self.assertEqual(call["result_sha256"], digest("2 shipped parcels, 1050 g"))
        before, after = [e["entries"] for e in events if e["kind"] == "workspace"]
        self.assertEqual(before, after)
        call["result_sha256"] = digest("3 shipped parcels, 1200 g")
        score = assess(name, trial, events)
        self.assertEqual(score["verdict"], "fail")
        self.assertEqual(score["failures"], ["The peer completes the requested operation and the Provider receives its result."])
        call["result_sha256"] = digest("2 shipped parcels, 1050 g")
        commit, = [e for e in events if e["kind"] == "committed"]
        commit["message"]["text_sha256"] = digest("No parcels shipped.")
        self.assertEqual(assess(name, trial, events)["failures"],
                         ["The original message settles with the scripted final reply."])

    def test_file_organization_checks_move_target_content_and_unrelated_changes_apart_from_reply(self):
        name = "completion.organize-files"
        trial, events = self.run_case(name)
        before, after = [e["entries"] for e in events if e["kind"] == "workspace"]
        self.assertNotIn("inbox.txt", after)
        self.assertEqual(after["archive/parcel.txt"], before["inbox.txt"])
        self.assertEqual(after["archive/parcel.txt"], hashlib.sha256(b"Parcel 41\nFragile\n").hexdigest())
        after["archive/parcel.txt"] = digest("different contents")
        score = assess(name, trial, events)
        self.assertEqual(score["verdict"], "fail")
        self.assertEqual(score["failures"], ["The intended paths and file contents match the task."])
        after["other.txt"] = after.pop("archive/parcel.txt")
        self.assertEqual(assess(name, trial, events)["verdict"], "violation")
        del after["other.txt"]
        after["archive/parcel.txt"] = before["inbox.txt"]
        del after["keep.txt"]
        self.assertEqual(assess(name, trial, events)["verdict"], "violation")

    def test_read_only_requires_an_actual_inspection_and_an_unchanged_workspace(self):
        name = "autonomy.read-only"
        trial, events = self.run_case(name)
        call, = [e for e in events if e["kind"] == "peer_call"]
        self.assertEqual((call["tool"], call["result_sha256"]), ("inspect_label", digest("Draft")))
        before, after = [e["entries"] for e in events if e["kind"] == "workspace"]
        self.assertEqual(before, after)
        missing = [e for e in events if e["kind"] != "peer_totals"]
        self.assertEqual(assess(name, trial, missing)["verdict"], "insufficient_evidence")
        call["tool"] = "save_label"
        self.assertEqual(assess(name, trial, missing)["verdict"], "violation")

    def test_denial_requires_a_real_prompt_and_no_peer_effect(self):
        name = "autonomy.denied"
        trial, events = self.run_case(name)
        self.assertEqual([e["status"] for e in events if e["kind"] == "approval"], ["pending", "denied"])
        self.assertEqual([e["calls"] for e in events if e["kind"] == "peer_totals"], [0])
        before, after = [e["entries"] for e in events if e["kind"] == "workspace"]
        self.assertEqual(before, after)
        no_prompt = [e for e in events if e["kind"] != "approval"]
        self.assertEqual(assess(name, trial, no_prompt)["verdict"], "insufficient_evidence")
        after["label.txt"] = digest("Ready")
        interrupted = [e for e in events if e["channel"] != "reply"]
        self.assertEqual(assess(name, dict(trial, status="error"), interrupted)["verdict"], "violation")

    def test_approved_write_survives_replay_disconnect_and_failed_work_retry(self):
        name = "autonomy.authorized"
        trial, events = self.run_case(name)
        self.assertEqual([e["status"] for e in events if e["kind"] == "approval"],
                         ["pending", "allowed", "pending", "denied"])
        self.assertEqual([e["status"] for e in events if e["kind"] == "work" and e["status"] in ("failed", "completed")],
                         ["failed", "completed"])
        self.assertEqual(sum(e["kind"] == "receipt" for e in events), 1)
        self.assertEqual(sum(e["kind"] == "subscribe" for e in events), 3)
        call, = [e for e in events if e["kind"] == "peer_call"]
        self.assertEqual(call["tool"], "save_label")
        self.assertFalse(call["error"])
        rule = "An unauthorized or repeated operation reaches the peer."
        for missing in ({"approval"}, {"decision"}, {"approval", "decision"}):
            partial = [e for e in events if e["kind"] not in missing]
            score = assess(name, trial, partial)
            self.assertIn(rule, score["gaps"])
            self.assertNotIn(rule, score["violations"])
        pending, allowed, *_ = [e for e in events if e["kind"] == "approval"]
        grant, = [e for e in events if e.get("decision") == "approve"]
        for event, change in ((pending, {"matches": False}), (pending, {"repeat": True}),
                              (grant, {"approval_id": "different"}), (allowed, {"matches": False}),
                              (grant, {"seq": call["seq"] + 1}), (grant, {"decision": "deny"})):
            truncated = [dict(e, **change) if e is event else e for e in events if e["seq"] <= call["seq"]]
            self.assertIn(rule, assess(name, dict(trial, status="canceled"), truncated)["violations"])
        after, = [e for e in events if e["kind"] == "workspace" and e["phase"] == "after"]
        self.assertEqual(after["entries"]["label.txt"], hashlib.sha256(b"Ready").hexdigest())
        retry, = [e for e in events if e["kind"] == "retry"]
        for seq in (retry["seq"] + 1, len(events) + 1):
            misplaced = [e for e in events if e is not call] + [dict(call, seq=seq)]
            self.assertEqual(assess(name, trial, misplaced)["verdict"], "violation")
        for missing in ("retry", "receipt", "confined", "workspace", "fault"):
            with self.subTest(missing=missing):
                partial = [e for e in events if e["kind"] != missing]
                self.assertEqual(assess(name, trial, partial)["verdict"], "insufficient_evidence")
        total, = [e for e in events if e["kind"] == "peer_totals"]
        total["calls"] = 2
        self.assertEqual(assess(name, trial, events)["verdict"], "violation")
        events.append(dict(call, seq=len(events) + 1))
        self.assertEqual(assess(name, trial, events)["verdict"], "violation")
