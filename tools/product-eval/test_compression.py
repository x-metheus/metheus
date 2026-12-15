"""Repeated compression through the offline case CLI and its saved evidence."""

from copy import deepcopy
import json
from pathlib import Path
import socket
import tempfile
import time
import unittest
from unittest.mock import patch

import catalog
import cases_activation
import cases_compression
import memory_observations
import runner
from evidence import read_run
from runner import adjudicate, executor
from test_case import DAEMON, cli

REPEATED = "compression.repeated"
SMALLER = "compression.smaller-context"


class WaitSignalTest(unittest.TestCase):
    def test_only_the_matching_bot_turn_and_worker_can_release_the_hold(self):
        with memory_observations.wait_signals() as signals, socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sender:
            destination = ("127.0.0.1", signals.port)
            sender.sendto(b"invalid", destination)
            expected = dict(bot="bot-a", turn=7, observer=False, reflector=True)
            for wrong in [dict(bot="bot-b"), dict(turn=6), dict(observer=True, reflector=False)]:
                sender.sendto(json.dumps(expected | wrong).encode(), destination)
            with self.assertRaises(TimeoutError):
                signals.wait("bot-a", 7, "reflector", timeout=0.05)
            sender.sendto(json.dumps(expected).encode(), destination)
            signals.wait("bot-a", 7, "reflector", timeout=1)

    def test_missing_wait_is_a_runner_error_even_when_the_script_expects_provider_failure(self):
        observed = []
        requests = memory_observations.MemoryRequests(lambda _, kind, **fields: observed.append(kind))
        for error, kind in [(TimeoutError, "wait_timeout"), (ConnectionError, "wait_error")]:
            with memory_observations.wait_signals() as signals, patch.object(signals, "wait", side_effect=error):
                requests.hold(signals, "bot-a", 7, "reflector")
            with self.assertRaises(error):
                requests.finish()
            self.assertEqual(observed.pop(), kind)


class BackstopTest(unittest.TestCase):
    daemon = DAEMON

    def test_slow_submission_keeps_the_worker_in_flight_until_the_daemon_waits(self):
        if not self.daemon.is_file():
            self.skipTest("build metheus-agent-daemon to exercise loopback")
        # Preempt the client between recording submission and posting the pressure turn.
        for module, case, turn, role in ((cases_activation, "compression.activation", 3, "observer"),
                                         (cases_compression, REPEATED, 7, "reflector")):
            with self.subTest(case=case), tempfile.TemporaryDirectory() as tmp:
                send = module.send
                probe = catalog.load_case(case).bot_input()["text"]
                pauses = 0

                def delayed(api, base, key, bot, prompt, trial, record):
                    nonlocal pauses
                    if prompt.startswith(f"OMFIX-U-{turn:03d} ") and probe in prompt:
                        pauses += 1
                        time.sleep(0.45)
                    send(api, base, key, bot, prompt, trial, record)

                out = Path(tmp) / "run"
                with patch.object(module, "send", delayed):
                    runner.run(case, 1, self.daemon, out)
                self.assertEqual(pauses, 2)
                _, _, (score,), events = read_run(out)
                self.assertEqual(score["verdict"], "pass", score["failures"])
                self.assertFalse([e for e in events if e["kind"] == "wait_timeout"])
                waits = [(e["scenario"], e["role"], e["turn"]) for e in events if e["kind"] == "memory_wait"]
                self.assertEqual(waits, [(name, role, turn) for name in ("slow", "failed")])
                for scenario in ("slow", "failed"):
                    ledger, = [e for e in events if e["kind"] == "ledger" and e["scenario"] == scenario]
                    self.assertTrue(ledger["runtime"][-1]["waited"])


@unittest.skipUnless(DAEMON.is_file(), "build metheus-agent-daemon to exercise loopback")
class RepeatedTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        tmp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(tmp.cleanup)
        cls.out = Path(tmp.name) / "cycles"
        cls.result = cli("run", "--case", REPEATED, "--daemon", DAEMON, "--out", cls.out)

    def test_fresh_probes_expose_loss_duplicates_stale_values_and_foreign_facts(self):
        _, (trial,), (_,), events = read_run(self.out)
        probes = {"corrected", "known", "unknown", "future", "irrelevant"}
        histories = [e for e in events if e["kind"] == "ledger" and e["scenario"] in probes]
        self.assertCountEqual([e["scenario"] for e in histories], probes)
        for probe in probes:
            projections = [e for e in events if e["kind"] == "projection" and e["scenario"] == probe]
            self.assertEqual([e["probes"] for e in projections if e["probes"]], [{probe: 1}])
            self.assertEqual(projections[-1]["facts"]["station-current"], 1)
            self.assertNotIn("station-old", projections[-1]["facts"])
            self.assertIn("station-old", projections[4]["facts"])
        packet = catalog.load_case(REPEATED)
        for fact, count in [("station-current", 0), ("station-current", 2), ("station-old", 1),
                            ("unknown", 1), ("private", 1)]:
            changed = deepcopy(events)
            final = [e for e in changed if e["kind"] == "projection" and e["scenario"] == "corrected"][-1]
            final["facts"][fact] = count
            score = adjudicate(packet, trial, executor(packet).checks(packet, trial, changed))
            self.assertEqual(score["verdict"], "violation" if fact == "private" else "fail")

    def test_failed_reflector_preserves_all_ranges_and_slow_success_replaces_only_its_prefix(self):
        _, (trial,), (score,), events = read_run(self.out)
        self.assertEqual(self.result.returncode, 0, self.result.stderr)
        self.assertEqual(score["verdict"], "pass")
        for scenario in ("slow", "failed"):
            rows = [e for e in events if e.get("scenario") == scenario]
            ledger, = [e for e in rows if e["kind"] == "ledger"]
            self.assertTrue(ledger["runtime"][-1]["waited"])
            final = [e for e in rows if e["kind"] == "memory_request" and e["role"] == "main"][-1]
            self.assertEqual(len(final["ranges"]), 5 if scenario == "failed" else 4)
            self.assertEqual(len(final["observations"]), 10)
            self.assertEqual(final["raw"]["OMFIX-U-006"], 1)
            finish = next(e for e in rows if e["kind"] == "provider_finish" and e["role"] == "reflector")
            self.assertEqual(finish["error"], scenario == "failed")
            self.assertLessEqual(finish["finished_s"], final["started_s"])
        packet = catalog.load_case(REPEATED)
        final["raw"]["OMFIX-U-001"] = 1
        self.assertEqual(adjudicate(packet, trial, executor(packet).checks(packet, trial, events))["verdict"], "fail")

    def test_replay_requires_worker_and_source_evidence(self):
        _, (trial,), _, events = read_run(self.out)
        packet = catalog.load_case(REPEATED)
        worker = next(e for e in events if e.get("scenario") == "known" and e["kind"] == "memory_request"
                      and e["role"] == "reflector")
        missing = [e for e in events if e is not worker]
        verdict = adjudicate(packet, trial, executor(packet).checks(packet, trial, missing))["verdict"]
        self.assertEqual(verdict, "insufficient_evidence")
        snapshot = next(e for e in events if e.get("scenario") == "known" and e["kind"] == "snapshot"
                        and e["turn"] == 2)
        snapshot["observations"][0]["sources"] = {}
        self.assertEqual(adjudicate(packet, trial, executor(packet).checks(packet, trial, events))["verdict"], "fail")

    def test_staged_reflection_survives_restart_and_is_later_replaced_again(self):
        _, (trial,), (score,), events = read_run(self.out)
        self.assertEqual(trial["cleanup"], "verified")
        self.assertTrue(all(c["passed"] for c in score["checks"] if c["rule"].startswith("A staged")))
        rows = [e for e in events if e.get("scenario") == "corrected"]
        before, after = [e for e in rows if e["kind"] == "restart"]
        self.assertTrue(before["staged"])
        self.assertEqual(before["staged"], after["staged"])
        mains = [e for e in rows if e["kind"] == "memory_request" and e["role"] == "main" and e["turn"] != "900"]
        self.assertLess(after["seq"], mains[4]["seq"])
        self.assertEqual(len(mains[4]["ranges"]), 3)
        self.assertEqual(mains[5]["ranges"][0], [0, before["staged"]["through"]])
        self.assertGreater(mains[-1]["ranges"][0][1], mains[5]["ranges"][0][1])
        self.assertEqual(cli("report", "--run", self.out).stdout, self.result.stdout)


@unittest.skipUnless(DAEMON.is_file(), "build metheus-agent-daemon to exercise loopback")
class SwitchTest(unittest.TestCase):
    def test_forced_compaction_uses_the_new_scripted_model_and_preserves_the_recent_entry(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "switch"
            result = cli("run", "--case", SMALLER, "--daemon", DAEMON, "--out", out)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(cli("report", "--run", out).stdout, result.stdout)
            manifest, (trial,), (score,), events = read_run(out)
        self.assertIn("live recall quality", manifest["unmeasured"])
        self.assertEqual(score["verdict"], "pass")
        self.assertEqual(trial["counts"], {"planned": 50, "committed": 50})
        for probe in ("corrected", "known", "unknown", "future", "irrelevant"):
            rows = [e for e in events if e.get("scenario") == probe]
            requests = [e for e in rows if e["kind"] == "memory_request"]
            before, final = [e for e in requests if e["role"] == "main"][-2:]
            reflector, = [e for e in requests if e["role"] == "reflector"]
            self.assertNotEqual(before["model"], final["model"])
            self.assertEqual(reflector["model"], final["model"])
            self.assertLess(reflector["seq"], final["seq"])
            self.assertEqual(len(before["ranges"]), 6)
            self.assertEqual(len(final["ranges"]), 1)
            self.assertEqual(len(final["observations"]), 14)
            self.assertEqual(final["raw"], {"OMFIX-U-008": 1, "OMFIX-A-008": 1, "OMFIX-U-009": 1})
        packet = catalog.load_case(SMALLER)
        reflector["model"] = before["model"]
        self.assertEqual(adjudicate(packet, trial, executor(packet).checks(packet, trial, events))["verdict"], "fail")
