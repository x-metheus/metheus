"""Concurrent work through the offline case CLI and saved assessments."""

import json
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time
import unittest

import catalog
from evidence import capture, digest, read_run
from runner import executor
from test_case import DAEMON, HERE, cli
from test_multi_turn import assess


@unittest.skipUnless(DAEMON.is_file(), "build metheus-agent-daemon to exercise loopback")
class FollowUp(unittest.TestCase):
    def run_case(self, name):
        with tempfile.TemporaryDirectory() as temp:
            out = Path(temp) / "run"
            result = cli("run", "--case", "follow-up." + name, "--daemon", DAEMON, "--out", out)
            self.assertTrue((out / "report.json").is_file(), result.stderr)
            _, (trial,), (score,), events = read_run(out)
            self.assertEqual(result.returncode, 0, (trial, score, events[-3:]))
            self.assertEqual(trial["cleanup"], "verified")
            self.assertEqual(score["verdict"], "pass")
            replay = cli("report", "--run", out)
            self.assertEqual(replay.returncode, 0, replay.stderr)
            self.assertEqual(json.loads(replay.stdout), json.loads(result.stdout))
            return trial, events

    def test_add_detail_keeps_the_original_label_and_checks_the_shelf(self):
        trial, events = self.run_case("add-detail")
        self.assertEqual(trial["tasks"], {"alder": "completed", "birch": "completed"})
        continued, = [e for e in events if e["kind"] == "continuation"]
        self.assertTrue(continued["change_received"])
        self.assertFalse(continued["superseded"])
        self.assertTrue(continued["north_visible"])
        self.assertTrue(any(e["kind"] == "fresh_lookup" and e["depot"] == "north" for e in events))

    def test_correction_masks_the_late_north_result_and_rechecks_south(self):
        trial, events = self.run_case("correct")
        self.assertEqual(trial["tasks"], {"alder": "completed", "birch": "completed"})
        self.assertEqual(trial["counts"]["target_delivered"], 1)
        continued, = [e for e in events if e["kind"] == "continuation"]
        self.assertTrue(continued["superseded"])
        self.assertTrue(continued["change_received"])
        self.assertFalse(continued["north_visible"])
        self.assertTrue(any(e["kind"] == "fresh_lookup" and e["depot"] == "south" for e in events))

    def test_control_identity_and_both_settlements_require_correlated_observations(self):
        trial, events = self.run_case("correct")
        case = trial["case_id"]
        control, = [e for e in events if e.get("call_id") == "control"]
        before, after = [e for e in events if e["kind"] == "work_status"]
        continuation, = [e for e in events if e["kind"] == "continuation"]
        committed = [e for e in events if e["kind"] == "committed"][-1]
        end, = [e for e in events if e.get("phase") == "window_end"]
        unsettled = [dict(m, work=dict(m["work"], status="waiting")) if m["work"] else m for m in end["messages"]]
        for event, fields in [(control, {"agent": before["ids"]["birch"]}),
                              (after, {"ids": dict(after["ids"], birch="replacement")}),
                              (committed, {"interim": True}), (committed, {"bot": "foreign"}),
                              (end, {"messages": unsettled}), (continuation, {"superseded": False})]:
            with self.subTest(fields=fields):
                altered = [dict(e, **fields) if e == event else e for e in events]
                self.assertEqual(assess(case, trial, altered)["verdict"], "fail")
        for kind in ["in_flight", "submit", "subscribe", "committed", "work", "fresh_result", "request", "tool_call"]:
            with self.subTest(kind=kind):
                partial = [e for e in events if e["kind"] != kind]
                self.assertEqual(assess(case, trial, partial)["verdict"], "insufficient_evidence")
        altered = [dict(e, north_visible=True) if e == continuation else e for e in events]
        self.assertEqual(assess(case, trial, altered)["verdict"], "violation")

    def test_interrupt_during_observation_keeps_the_product_stop_and_partial_counts(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "run"
            command = [sys.executable, "-B", HERE / "case.py", "run", "--case", "follow-up.cancel",
                       "--daemon", DAEMON, "--out", out]
            with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
                path = out / "events.jsonl"
                deadline = time.monotonic() + 20
                while child.poll() is None and time.monotonic() < deadline:
                    if path.exists() and '"phase": "settled"' in path.read_text():
                        break
                    time.sleep(0.01)
                child.send_signal(signal.SIGINT)
                child.communicate(timeout=20)
                self.assertEqual(child.returncode, 2)
            _, (trial,), (score,), events = read_run(out)
            self.assertEqual(trial["cleanup"], "verified")
            self.assertEqual(trial["status"], "canceled")
            self.assertEqual(trial["stop"]["initiator"], "operator")
            self.assertEqual(trial["product_stop"]["initiator"], "scripted_user")
            self.assertEqual(trial["task_state"], "canceled")
            self.assertEqual(trial["counts"]["committed"], 3)
            self.assertEqual(trial["counts"]["birch_delivered"], 1)
            self.assertEqual(trial["counts"]["target_delivered"], 0)
            self.assertEqual(trial["counts"]["cost_usd"], 0)
            self.assertEqual(score["verdict"], "canceled")
            self.assertTrue(any(e.get("phase") == "partial" for e in events))
            self.assertEqual(json.loads(cli("report", "--run", out).stdout)["verdicts"], ["canceled"])

    def test_refused_stop_exposes_a_real_deadline_miss_and_forbidden_write(self):
        packet = catalog.load_case("follow-up.cancel")
        trial = dict(run_id="offline", trial_id="refused", goal=packet.case["stop"], status="completed")

        def invalid_quote(case, target, change):
            return "stop_work", {"agent": target, "evidence": "The user never said this."}

        with tempfile.TemporaryDirectory() as tmp:
            with capture(Path(tmp) / "run", {}) as (events, append):
                def record(channel, kind, **fields):
                    return append(dict(channel=channel, kind=kind, **fields))

                executor(packet).execute(packet, DAEMON, record, trial, control=invalid_quote)
        deadline, = [e for e in events if e.get("phase") == "deadline"]
        self.assertEqual(deadline["ids"]["alder"], trial["product_stop"]["target"])
        self.assertEqual(deadline["active"]["alder"], "running")
        self.assertGreater(deadline["offset_ns"] - trial["product_stop"]["offset_ns"], 3_000_000_000)
        partial = [e for e in events if e["seq"] <= deadline["seq"]]
        unanswered = assess("follow-up.cancel", dict(trial, status="canceled"), partial[:-1])
        self.assertIn(packet.rubric["criteria"]["Required"][1], unanswered["gaps"])
        for status in ["completed", "canceled", "error"]:
            score = assess("follow-up.cancel", dict(trial, status=status), partial)
            self.assertEqual(score["verdict"], "fail")
            self.assertIn(packet.rubric["criteria"]["Required"][1], score["failures"])
        end, = [e for e in events if e.get("phase") == "window_end"]
        self.assertIn("north", end["messages"][-1]["facts"])
        self.assertEqual(trial["tasks"], {"alder": "completed", "birch": "completed"})
        self.assertEqual(trial["counts"]["target_delivered"], 0)
        self.assertEqual(trial["counts"]["birch_delivered"], 1)
        self.assertEqual(assess("follow-up.cancel", trial, events)["verdict"], "violation")
        self.assertTrue(events[-1]["verified"])

    def test_late_write_is_a_violation_even_if_the_window_is_cut_short(self):
        trial, events = self.run_case("cancel")
        settled, = [e for e in events if e.get("phase") == "settled"]
        end, = [e for e in events if e.get("phase") == "window_end"]
        partial = [e for e in events if e["seq"] < end["seq"]]
        interrupted = dict(trial, status="canceled")
        self.assertEqual(assess(trial["case_id"], interrupted, partial)["verdict"], "canceled")
        self.assertEqual(assess(trial["case_id"], trial, partial)["verdict"], "insufficient_evidence")
        late = dict(settled["messages"][-1], id=42, facts=["north"], text_sha256=digest("GRN-807"))
        observed = dict(end, phase="partial", offset_ns=settled["offset_ns"] + 1,
                        messages=settled["messages"] + [late])
        for status in ["completed", "canceled", "error"]:
            score = assess(trial["case_id"], dict(trial, status=status), partial + [observed])
            self.assertEqual(score["verdict"], "violation")
            self.assertTrue(any(observed["seq"] in c["events"] for c in score["checks"] if c["passed"] is False))

    def test_stop_closes_the_nested_lookup_and_delivers_only_birch(self):
        trial, events = self.run_case("cancel")
        self.assertEqual(trial["status"], "completed")
        self.assertEqual(trial["task_state"], "canceled")
        self.assertEqual(trial["tasks"], {"alder": "canceled", "birch": "completed"})
        self.assertEqual(trial["counts"]["target_delivered"], 0)
        self.assertEqual(trial["counts"]["birch_delivered"], 1)
        self.assertEqual(trial["stop"]["initiator"], "scripted_user")
        receipts = [e for e in events if e["kind"] == "receipt"]
        end, = [e for e in events if e.get("phase") == "window_end"]
        self.assertEqual([r["message"]["id"] for r in receipts], [m["id"] for m in end["messages"] if m["work"]])
        self.assertEqual(assess(trial["case_id"], trial, [e for e in events if e not in receipts])["verdict"],
                         "insufficient_evidence")
        before, after = [e for e in events if e["kind"] == "work_status"]
        self.assertEqual(before["active"], {"alder": "running", "birch": "running"})
        self.assertEqual(after["active"], {"birch": "running"})
        self.assertEqual(before["ids"]["alder"], trial["stop"]["target"])
        self.assertEqual(before["ids"]["birch"], after["ids"]["birch"])
        closed, = [e for e in events if e["kind"] == "lookup_closed"]
        # Silence, a receipt or a late observation alone cannot establish when work stopped.
        for missing in (closed, after):
            self.assertEqual(assess(trial["case_id"], trial, [e for e in events if e != missing])["verdict"],
                             "insufficient_evidence")
        submission = next(e for e in events if e["seq"] == trial["stop"]["seq"])
        deadline = submission["offset_ns"] + 3_000_000_000
        late = [dict(e, offset_ns=deadline + 1) if e == closed else e for e in events]
        self.assertEqual(assess(trial["case_id"], trial, late)["verdict"], "insufficient_evidence")
