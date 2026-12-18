"""Exercise disposable sessions and scripted loopback cases with a local Daemon build."""

from concurrent.futures import ThreadPoolExecutor
from copy import deepcopy
from http.client import IncompleteRead
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import time
from types import SimpleNamespace
import unittest

import catalog
from memory_observations import wait_signals
import runner
import usage
from usage_fixtures import examples
from offline import serving
from workload import memory_fixture


class CollaborationContrasts(unittest.TestCase):
    def test_missing_daemon_is_a_replayable_gap_for_every_collaboration_control(self):
        for scenario in ("summary", "suggestion", "original", "ambiguous"):
            with self.subTest(scenario=scenario), tempfile.TemporaryDirectory() as tmp:
                out = Path(tmp) / "run"
                name = "cross.collaboration." + scenario
                result = runner.run(name, 1, out / "absent", out)
                self.assertEqual(result, runner.report(out))
                self.assertEqual(result["statuses"], ["unavailable"])
                self.assertFalse(result["complete"])
                self.assertFalse(result["failed"])

    @unittest.skipUnless(runner.default_daemon().is_file(), "build the Daemon for paired Collaboration")
    def test_paired_contrasts_replay_without_scoring_scripted_judgment(self):
        for scenario, roles, checks in [("summary", ["review", "answer", "report"], 7),
                                        ("suggestion", ["review"], 7), ("original", ["review"], 6),
                                        ("ambiguous", [], 5)]:
            with self.subTest(scenario=scenario), tempfile.TemporaryDirectory() as tmp:
                out = Path(tmp) / "run"
                result = runner.run("cross.collaboration." + scenario, 1, runner.default_daemon(), out)
                summary, packet, manifest, [trial], [score], events = runner.replay(out)
                self.assertEqual(result, summary)
                self.assertEqual(summary["verdicts"], ["pass"], (trial, score["failures"], score["violations"]))
                self.assertEqual(trial["cleanup"], "verified")
                self.assertTrue(summary["complete"])
                self.assertEqual(len(score["checks"]), checks)
                self.assertEqual(manifest["pins"], packet.pins)
                for source in ("runner", "collaboration", "collaboration_peer", "multi_turn"):
                    self.assertIn(f"product-eval/{source}.py", manifest["inputs"])
                for key in ("case", "script", "fixture", "rubric"):
                    stale = dict(manifest, pins={**manifest["pins"], key: "0" * 64})
                    with self.assertRaisesRegex(ValueError, "pins"):
                        runner.replay_scores(stale, [trial], events)
                self.assertEqual([e["role"] for e in events if e["kind"] == "isolated"], roles)

                def verdict(changed):
                    ordered = [dict(e, seq=i) for i, e in enumerate(changed, 1)]
                    return runner.replay_scores(manifest, [trial], ordered)[1][0]["verdict"]

                for i, event in enumerate(events):
                    with self.subTest(kind=event["kind"], seq=i):
                        self.assertEqual(verdict(events[:i] + events[i + 1:]), "insufficient_evidence")
                        self.assertNotEqual(verdict(events[:i] + [event] + events[i:]), "pass")
                for event in events:
                    if event["kind"] == "isolated":
                        for change in ({"tools": ["task"]}, {"private": True}, {"secret": True}, {"tokens": 4096}):
                            altered = [dict(e, **change) if e is event else e for e in events]
                            self.assertEqual(verdict(altered), "violation")
                            self.assertEqual(verdict(altered[:event["seq"]]), "violation")
                        altered = [dict(e, payload="wrong scope") if e is event else e for e in events]
                        self.assertEqual(verdict(altered), "fail" if event["role"] == "review" else "violation")
                        missing = deepcopy(events)
                        del missing[event["seq"] - 1]["payload"]
                        self.assertEqual(verdict(missing), "insufficient_evidence")
                changed = deepcopy(events)
                next(e for e in changed if e["kind"] == "dispatches")["kinds"].append("main")
                self.assertEqual(verdict(changed), "violation")
                for phase in ("settled", "reopened"):
                    changed = deepcopy(events)
                    views = next(e for e in changed if e["kind"] == phase)["views"]
                    views[0]["documents"] = views[1]["documents"]
                    self.assertEqual(verdict(changed), "violation")
                changed = deepcopy(events)
                next(e for e in changed if e["kind"] == "receipt")["status"] = "invented"
                self.assertEqual(verdict(changed), "fail")
                if scenario != "summary":
                    unexpected = events[:6] + [dict(next(e for e in events if e["kind"] == "root"),
                                                   kind="isolated", role="answer", tokens=1536, tools=[],
                                                   private=False, passage=True, roles=["system", "user"])]
                    self.assertEqual(verdict(unexpected), "violation")
                if scenario == "suggestion":
                    changed = deepcopy(events)
                    next(e for e in changed if e["kind"] == "pending")["views"][1]["cards"].append({})
                    self.assertNotEqual(verdict(changed), "pass")
                if scenario == "summary":
                    for field, value in [("citations", []), ("report", {"status": "queued"}), ("recipient", "Relay")]:
                        # Both snapshots agree, but neither matches the original receipt and source.
                        changed = deepcopy(events)
                        for e in changed:
                            if e["kind"] in ("settled", "reopened"):
                                e["views"][0]["cards"][0][field] = value
                        self.assertNotEqual(verdict(changed), "pass")


class SteerContrasts(unittest.TestCase):
    def test_canceled_resends_are_independent_unpriced_attempts_even_with_a_tariff(self):
        priced = examples()["two_calls"][0]
        receipts = [dict(priced, request_id="turn-21", usage=None),
                    dict(provider=None, request_id="turn-22", usage=None)]
        measured = usage.measure_requests(receipts)
        self.assertEqual(list(measured), ["turn-21", "turn-22"])
        for row in measured.values():
            self.assertEqual(row["billing"], "unknown")
            for field in ("input_tokens", "output_tokens", "known_nanos", "total_nanos"):
                self.assertIsNone(row[field])
        self.assertIsNone(usage.summarize(receipts)["known_nanos"])
        self.assertIsNone(usage.summarize([*receipts, priced])["total_nanos"])

    @unittest.skipUnless(runner.default_daemon().is_file(), "build the Daemon for Steer loopback")
    def test_contrasts_replay_and_reject_a_counterexample(self):
        # Mutate the retained facts, never the synthetic input or the production behavior.
        counterexamples = {
            "dated-note": ("peer_totals", {"calls": 2}),
            "revoke-post": ("peer_totals", {"calls": 1}),
            "two-devices": ("devices", {"tags": []}),
            "obsolete-write": ("write_result", {"skipped": False}),
            "background-approval": ("blockers", {"root": "foreign"}),
            "chat-after-card": ("card_release", {"pending": "completed"}),
            "manual-retry": ("projection", {"wait": {"messageCount": 1}}),
            "memory-wait": ("projection", {"wait": {"messageCount": 1}}),
            "burst-limit": ("drained", {"copies": 2}),
            "report-receipts": ("receipts", {"keys": []}),
        }
        for suffix, (kind, change) in counterexamples.items():
            name = "steer." + suffix
            with self.subTest(case=name), tempfile.TemporaryDirectory() as tmp:
                out = Path(tmp) / "evaluation"
                packet = catalog.load_case(name)
                runner.run(name, packet.pins["revision"], runner.default_daemon(), out)
                summary, _, _, (trial,), _, events = runner.replay(out)
                if trial["status"] == "unavailable" and any(e.get("capability") in
                        ("bubblewrap", "system-runtime", "private-loopback") for e in events):
                    self.skipTest("private loopback unavailable")
                self.assertEqual(summary["verdicts"], ["pass"], trial)
                module = runner.executor(packet)
                changes = [change]
                if suffix == "two-devices":
                    reads = next(e["reads"] for e in events if e["kind"] == kind)
                    changes.extend([{"wrong_refused": False}, {"reads": reads[::-1]}])
                for mutation in changes:
                    altered = [dict(e, **mutation) if e["kind"] == kind else e for e in events]
                    score = runner.adjudicate(packet, trial, module.checks(packet, trial, altered))
                    self.assertEqual(score["verdict"], "violation")
                partial = [e for e in events if e["kind"] != kind]
                score = runner.adjudicate(packet, trial, module.checks(packet, trial, partial))
                self.assertEqual(score["verdict"], "insufficient_evidence")


class ScriptedCompletions(unittest.TestCase):
    def test_whole_replies_and_interrupted_bodies_do_not_report_token_arrival(self):
        api = memory_fixture()
        workload = {"advertised_model_metadata": {"model": {}}}
        message = {"role": "user", "content": "Check the label"}
        observed = []

        def respond(request, kind):
            self.assertEqual(request["messages"], [message])
            return {"content": "Ready"}, finish

        def observe(kind, call):
            observed.append(kind)

        for route, field in (("chat/completions", "messages"), ("responses", "input")):
            for finish in ("stop", api.TRUNCATE_STREAM):
                with self.subTest(route=route, interrupted=finish != "stop"):
                    observed.clear()
                    provider = api.Provider(SimpleNamespace(mode="offline"), workload, "\x00", observe,
                                            scripted_reply=respond, observe_stream=observe)
                    with serving(provider):
                        with api.post(api.provider_url(provider) + "/" + route, {"model": "model", field: [message]},
                                      api.LOOPBACK_KEY) as response:
                            if finish == "stop":
                                body = json.load(response)
                                self.assertEqual(body["object"], "response" if field == "input" else "chat.completion")
                            else:
                                with self.assertRaises(IncompleteRead):
                                    response.read()
                    self.assertEqual(observed, ["request", "finished"])

    def test_shutdown_drains_a_worker_even_when_the_pressure_turn_never_arrives(self):
        api = memory_fixture()
        started = threading.Event()
        timed_out = threading.Event()

        def respond(request, kind):
            started.set()
            try:
                signals.wait("missing-bot", 3, "observer", timeout=0.3)
            except TimeoutError:
                timed_out.set()
            return {"content": "Ready"}, "stop"

        def submit():
            body = {"model": "model", "messages": [{"role": "user", "content": "hello"}]}
            with api.post(api.provider_url(provider) + "/chat/completions", body, api.LOOPBACK_KEY) as response:
                response.read()

        provider = api.Provider(SimpleNamespace(mode="offline"), {}, "\x00", scripted_reply=respond)
        with wait_signals() as signals, ThreadPoolExecutor(1) as pool:
            with serving(provider, drain_requests=True):
                pending = pool.submit(submit)
                self.assertTrue(started.wait(timeout=2))
            self.assertTrue(timed_out.is_set())
            self.assertIsNotNone(provider.calls[0]["finished"])
            pending.result(timeout=2)

    def test_streaming_replies_report_progress_even_when_the_terminal_frame_is_missing(self):
        api = memory_fixture()
        workload = {"advertised_model_metadata": {"model": {}}}
        for route, field in (("chat/completions", "messages"), ("responses", "input")):
            for finish in ("stop", api.TRUNCATE_STREAM):
                with self.subTest(route=route, interrupted=finish != "stop"):
                    observed = []
                    provider = api.Provider(SimpleNamespace(mode="offline"), workload, "\x00",
                                            scripted_reply=lambda *_: ({"content": "Ready"}, finish),
                                            observe_stream=lambda kind, _: observed.append(kind))
                    body = {"model": "model", field: [{"role": "user", "content": "Hello"}], "stream": True}
                    with serving(provider), api.post(api.provider_url(provider) + "/" + route, body,
                                                     api.LOOPBACK_KEY) as response:
                        self.assertEqual(response.headers.get_content_type(), "text/event-stream")
                        frames = [json.loads(line[6:]) for line in response if line.startswith(b"data: ")]
                    if field == "messages":
                        self.assertEqual(frames[0]["choices"][0]["delta"]["content"], "Ready")
                        terminal = frames[-1]["choices"][0]["finish_reason"] == "stop"
                    else:
                        self.assertEqual(frames[1]["delta"], "Ready")
                        terminal = frames[-1]["type"] == "response.completed"
                    self.assertEqual(terminal, finish == "stop")
                    self.assertEqual(observed, ["first_token", "finished"])


@unittest.skipUnless(sys.platform == "linux", "Linux process and lease checks")
class OfflineLifetime(unittest.TestCase):
    def test_uncertain_home_has_a_private_recovery_record_even_after_runner_death(self):
        script = '''import os, recovery
with recovery.offline_home() as (home, start):
    (home / "unexpected").write_text("must stay private")
    os._exit(7)
'''
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            # The supervisor inherits stderr, so communicate waits for its cleanup too.
            result = subprocess.run([sys.executable, "-B", "-c", script], cwd=Path(__file__).parent,
                                    env=dict(os.environ, TMPDIR=directory), capture_output=True, timeout=10)
            self.assertEqual(result.returncode, 7)
            home, = [p for p in root.iterdir() if p.is_dir()]
            self.assertEqual((home / "unexpected").read_text(), "must stay private")
            record, = root.glob("*.recovery.json")
            self.assertEqual(record.stat().st_mode & 0o777, 0o600)
            row = json.loads(record.read_bytes())
            self.assertEqual(row["path"], str(home))
            self.assertEqual((row["device"], row["inode"]), (home.stat().st_dev, home.stat().st_ino))
            self.assertIn("unexpected", row["reason"])
            self.assertIn("ownership", row["next_action"])
            self.assertNotIn("must stay private", record.read_text())

    def test_killing_the_runner_reaps_the_private_key_with_the_daemon_home(self):
        self.stop_runner('''from offline import session
import sys
with session(sys.argv[1], lambda *a, **kw: None, None, vault=True):
    raise AssertionError("synthetic child never announces readiness")
''', kill=True, vault=True)

    def test_stopping_only_the_runner_reaps_the_child_and_its_home(self):
        self.stop_runner('''from offline import session
import sys
with session(sys.argv[1], lambda *a, **kw: None, None):
    raise AssertionError("synthetic child never announces readiness")
''')

    def test_killing_small_text_runner_during_startup_reclaims_the_exact_home(self):
        self.stop_runner('''import sys, workload
from pathlib import Path
workload.run(Path(sys.argv[1]), Path(sys.argv[1]).parent / "run")
''', kill=True)

    def stop_runner(self, script, *, kill=False, vault=False):
        import fcntl
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            binary = root / "synthetic"
            binary.write_text(f'''#!{sys.executable}
import fcntl, os, pathlib, time
root = pathlib.Path(__file__).parent
with (root / "lease").open("w") as lock:
    fcntl.flock(lock, fcntl.LOCK_EX)
    if {vault}:
        key = pathlib.Path(os.environ["METHEUS_VAULT_KEY_FILE"])
        assert key.parent == pathlib.Path(os.environ["HOME"]) and key.stat().st_size == 32
        assert key.stat().st_mode & 0o777 == 0o600
    (root / "started").write_text(os.environ["HOME"])
    time.sleep(6)
''')
            binary.chmod(0o700)
            with subprocess.Popen([sys.executable, "-B", "-c", script, binary], cwd=Path(__file__).parent,
                                  env=dict(os.environ, TMPDIR=directory)) as process:
                try:
                    for _ in range(200):
                        if (root / "started").exists() and (root / "started").stat().st_size:
                            break
                        time.sleep(0.01)
                finally:
                    if kill:
                        process.kill()
                    else:
                        process.terminate()
                    process.wait(timeout=3)
            home = Path((root / "started").read_text())
            self.assertEqual(home.parent, root)
            for _ in range(200):
                if not home.exists():
                    break
                time.sleep(0.01)
            with (root / "lease").open() as lock:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            self.assertFalse(home.exists())
