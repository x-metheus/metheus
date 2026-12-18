"""Exercise the controlled Responses endpoint with synthetic inputs only."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import patch

import budget
import catalog
import evidence
import metering
import offline
import plan
import runner
import usage

HERE = Path(__file__).resolve().parent
DAEMON = Path(os.environ.get("METHEUS_EVAL_DAEMON", HERE.parents[1] / "target/debug/metheus-agent-daemon"))
REQUEST = {"model": "synthetic", "input": [{"role": "user", "content": "sample"}],
           "stream": True, "max_output_tokens": 16}


def send(provider, request=REQUEST, path="/v1/responses"):
    client = HTTPConnection("127.0.0.1", provider.server_port, timeout=5)
    try:
        client.request("POST", path, json.dumps(request), {"Authorization": "Bearer downstream-only"})
        with client.getresponse() as response:
            if response.headers.get_content_type() == "application/json":
                return response.status, json.load(response)
            return response.status, [json.loads(line[6:]) for line in response if line.startswith(b"data: ")]
    finally:
        client.close()


class Metering(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.path = Path(directory.name) / "study.db"
        self.profile = json.loads((HERE / "fixtures/study.json").read_bytes())
        self.events = []
        self.received = []

    def record(self, channel, kind, **fields):
        self.events.append({"channel": channel, "kind": kind, "seq": len(self.events) + 1, **fields})

    def respond(self, request, kind):
        self.received.append((request, kind))
        return {"content": "Done."}, "stop"

    def start(self, **limits):
        self.profile["limits"].update(limits)
        self.manifest = plan.prepare(self.profile)
        self.trial = self.manifest["planned"][0]["trial_id"]
        self.ledger = budget.Ledger.create(self.path, self.manifest)
        return metering.Meter(self.ledger, self.trial)

    @unittest.skipUnless(sys.platform == "linux" and DAEMON.is_file(), "requires the Linux fixture Daemon")
    def test_daemon_direct_and_metered_tool_exchange(self):
        meter = self.start()

        def run(endpoint):
            wires = []
            endpoint.observe_wire = wires.append

            def script(request, kind):
                if request["messages"][-1]["role"] == "user":
                    call = {"id": "search", "function": {"name": "tool_search", "arguments": '{"query":"memory"}'}}
                    return {"tool_calls": [call]}, "tool_calls"
                return self.respond(request, kind)

            with offline.session(DAEMON, self.record, script, endpoint=endpoint) as (api, base, key, _):
                with api.post(base + "/bots", {"name": "Meter"}, key) as response:
                    bot = json.load(response)["id"]
                result = api.send_turn(base, bot, key, "Find the memory tools.")
                self.assertEqual(result["answer"], "Done.", result)
                self.assertEqual(api.conversation_history(base, bot, key)[-1]["text"], "Done.")
            self.assertTrue(self.events[-1]["verified"])
            first, second = wires
            self.assertIn("tool_search", {tool["name"] for tool in first["tools"]})
            self.assertGreater(len(first["tools"]), 1)
            self.assertEqual(first.get("tool_choice", "auto"), "auto")
            self.assertEqual([i["type"] for i in second["input"]][-2:], ["function_call", "function_call_output"])
            self.assertEqual(second["input"][-1]["call_id"], "search")
            self.assertTrue(second["input"][-2].pop("id").startswith("fc_"))
            self.assertIn("memory", second["input"][-1]["output"])
            for wire in wires:
                self.assertIs(wire.get("stream"), True)
                self.assertEqual(wire["model"], "synthetic")
                self.assertEqual(wire["max_output_tokens"], 256)
                # Every new Bot has a distinct prefix key and runtime context.
                wire.pop("prompt_cache_key")
                wire.pop("instructions")
            return wires

        direct = run(metering.Direct())
        self.assertEqual(run(meter), direct)
        holds = self.ledger.snapshot()["attempts"]
        self.assertEqual(meter.received_ids, [a["attempt_id"] for a in holds])
        self.assertEqual([a["status"] for a in holds], ["settled", "settled"])
        self.assertTrue(all(a["actual_output_tokens"] > 0 for a in holds))
        self.assertEqual(sum(e["kind"] == "provider_first_token" for e in self.events), 1)
        self.assertTrue(all(e["first_frame_ns"] is not None for e in self.events if e["kind"] == "attempt"))
        self.assertEqual([e["usage"] for e in self.events if e["kind"] == "direct"],
                         [e["receipt"]["usage"] for e in self.events if e["kind"] == "attempt"])

    def test_implicit_retries_and_workers_share_admission_across_endpoints(self):
        for arm in self.profile["arms"]:
            for role in ("observation", "grader", "tool"):
                arm["roles"][role] = dict(arm["roles"]["main"], temperature=1)
        first = self.start(retries=1, requests=5)
        with first.serve(self.respond, self.record) as provider:
            self.assertEqual(send(provider)[0], 200)
        second = metering.Meter(budget.Ledger(self.path, self.manifest), self.trial)
        with second.serve(self.respond, self.record) as provider:
            self.assertEqual(send(provider)[0], 200)
            self.assertEqual(send(provider)[0], 403)
            worker = dict(REQUEST, instructions="Summarize the committed Conversation history")
            self.assertEqual(send(provider, worker)[0], 200)
            self.assertEqual(send(provider, dict(REQUEST, instructions="Condense historical Conversation observations"))[0], 403)
        received = first.received_ids + second.received_ids
        for role in ("tool", "grader"):
            separate = metering.Meter(self.ledger, self.trial, role=role)
            with separate.serve(self.respond, self.record) as provider:
                self.assertEqual(send(provider)[0], 200)
                self.assertEqual(send(provider, dict(REQUEST, input=[]))[0], 403)
            received.extend(separate.received_ids)
        attempts = self.ledger.snapshot()["attempts"]
        self.assertEqual(received, [a["attempt_id"] for a in attempts])
        self.assertEqual([a["role"] for a in attempts], ["main", "main", "observation", "tool", "grader"])
        self.assertEqual(attempts[1]["retry_of"], received[0])
        self.assertEqual([e["retry_of"] for e in self.events if e["kind"] == "attempt"],
                         [None, received[0], None, None, None])

    @unittest.skipUnless(sys.platform == "linux" and DAEMON.is_file(), "requires the Linux fixture Daemon")
    def test_operator_revokes_running_daemon_and_disposes_private_state(self):
        meter = self.start()
        with offline.session(DAEMON, self.record, self.respond, endpoint=meter) as (api, base, key, root):
            self.assertEqual(root.parent.parent, self.path.parent)
            self.assertTrue((root / "settings-token").is_file())
            # The controlled profile confines all fixture state to the disposable Home.
            (root / "test-account").write_text("synthetic")
            (root / "scheduled-work").write_text("pending")
            operator = budget.Ledger(self.path, self.manifest)
            self.assertEqual(operator.recover()["sessions"][0]["cleanup"], "busy")
            self.assertTrue(root.exists())
            with self.assertRaises(OSError):
                deadline = time.monotonic() + 2
                while time.monotonic() < deadline:
                    api.get_json(base, "/bots", key)
                    time.sleep(0.02)
        self.assertFalse(root.parent.exists())
        self.assertTrue(self.events[-1]["verified"])
        row, = self.ledger.snapshot()["sessions"]
        self.assertEqual(row["cleanup"], "reclaimed")
        self.assertEqual(row["daemon"], "stopped")
        self.assertEqual(row["effects"], "home_removed")

    @unittest.skipUnless(sys.platform == "linux", "Linux fixture process")
    def test_early_daemon_exit_revokes_dispatch_and_is_reaped(self):
        self.assert_startup_exit()

    @unittest.skipUnless(sys.platform == "linux", "Linux fixture process")
    def test_readiness_eof_can_precede_a_pollable_daemon_exit(self):
        # Simulate EOF arriving before a nonblocking poll can observe the exit.
        # Keep the actual child, blocking wait, cleanup and ledger in the path.
        with patch.object(subprocess.Popen, "poll", lambda child: child.returncode):
            self.assert_startup_exit()

    def assert_startup_exit(self):
        meter = self.start()
        with self.assertRaisesRegex(RuntimeError, "loopback"):
            with offline.session(Path("/bin/false"), self.record, self.respond, endpoint=meter):
                self.fail("failed startup")
        state = self.ledger.snapshot()
        self.assertEqual(state["stop"]["reason"], "daemon_exit")
        self.assertEqual(state["sessions"][0]["daemon"], "unexpected_exit")
        self.assertTrue(self.events[-1]["verified"])
        self.assertEqual(set(self.path.parent.iterdir()), {self.path})

    def test_crash_at_peer_preserves_partial_evidence_and_never_reopens_dispatch(self):
        self.start(concurrency=2)
        child = subprocess.run([sys.executable, "-B", "-c", """
import json, os, sys
from pathlib import Path
import budget, metering
from test_metering import send
ledger = budget.Ledger(sys.argv[1], json.load(sys.stdin))
meter = metering.Meter(ledger, sys.argv[2])
def crash(*_):
    print(meter.received_ids[0], flush=True)
    os._exit(23)
with meter.serve(crash, lambda channel, kind, **fields: print(kind, file=sys.stderr)) as provider:
    (provider.home / '.metheus').mkdir()
    (provider.home / '.metheus' / 'settings-token').write_text('test-only')
    send(provider)
""", self.path, self.trial], cwd=HERE, input=json.dumps(self.manifest), text=True,
                               capture_output=True, timeout=10)
        self.assertEqual(child.returncode, 23, child.stderr)
        reopened = budget.Ledger(self.path, self.manifest)
        retry = metering.Meter(reopened, self.trial)
        with self.assertRaises(budget.Refused):
            with retry.serve(self.respond, self.record) as provider:
                send(provider, dict(REQUEST, instructions="changed"))
        self.assertFalse(retry.received_ids)
        unrelated = self.path.parent / "other"
        unrelated.mkdir()
        state = reopened.recover()
        hold, = state["attempts"]
        self.assertEqual(hold["attempt_id"], child.stdout.strip())
        self.assertEqual(hold["status"], "unresolved")
        self.assertEqual(hold["evidence"], "missing")
        self.assertTrue(hold["received_ns"])
        self.assertEqual(state["unresolved_nanos"], hold["spend_nanos"])
        with self.assertRaises(ValueError):
            reopened.release(hold["attempt_id"], unsent_proof="contradicts peer receipt")
        resource, = state["sessions"]
        self.assertEqual(resource["cleanup"], "reclaimed")
        self.assertEqual(resource["effects"], "home_removed")
        self.assertEqual(set(self.path.parent.iterdir()), {self.path, unrelated})
        self.assertEqual(reopened.recover(), state)
        with self.assertRaises(budget.Refused):
            with retry.serve(self.respond, self.record):
                self.fail("recovery must not renew authority")

    def test_debug_snapshot_has_an_expiry_and_cannot_keep_the_peer_or_home_alive(self):
        self.start()
        with patch("time.time", return_value=100):
            for invalid in (True, "never", 100, -1, float("inf")):
                with self.subTest(invalid=invalid), self.assertRaises(budget.Refused):
                    metering.Meter(self.ledger, self.trial, debug_until=invalid)
            meter = metering.Meter(self.ledger, self.trial, debug_until=101)
            with meter.serve(self.respond, self.record) as provider:
                self.assertEqual(send(provider)[0], 200)
                self.ledger.cancel()
            self.assertTrue(provider.stopped)
            self.assertFalse(provider.home.exists())
            retained = self.ledger.snapshot()["sessions"][0]["debug"]
            self.assertEqual(retained["expires_at"], 101)
            self.assertEqual(retained["received_ids"], meter.received_ids)
            self.assertNotIn("downstream-only", json.dumps(retained))
        with patch("time.time", return_value=101):
            self.assertNotIn("debug", budget.Ledger(self.path, self.manifest).recover()["sessions"][0])

    def test_unrecognized_home_is_preserved_and_recorded_as_a_cleanup_gap(self):
        meter = self.start()
        with meter.serve(self.respond, self.record) as provider:
            owned = provider.home.rename(self.path.parent / "relocated")
            provider.home.mkdir()
            other = provider.home / "unrelated"
            other.write_text("keep")
        for state in (self.ledger.snapshot(), self.ledger.recover()):
            row, = state["sessions"]
            self.assertEqual(row["cleanup"], "unknown")
            self.assertEqual(row["effects"], "unknown")
            self.assertEqual(row["home"], provider.home.name)
            self.assertEqual((row["device"], row["inode"]), (owned.stat().st_dev, owned.stat().st_ino))
            self.assertIn("identity", row["reason"])
            self.assertIn("ownership", row["next_action"])
        self.assertEqual(state["stop"]["reason"], "cleanup")
        self.assertEqual(other.read_text(), "keep")
        self.assertTrue(owned.is_dir())

    def test_shutdown_is_bounded_and_reports_an_uncooperative_peer(self):
        meter = self.start()
        started, unblock, returned = threading.Event(), threading.Event(), threading.Event()

        def blocked(request, kind):
            started.set()
            unblock.wait(5)
            returned.set()
            return self.respond(request, kind)

        with ThreadPoolExecutor(1) as pool:
            try:
                with meter.serve(blocked, self.record) as provider:
                    pending = pool.submit(send, provider)
                    self.assertTrue(started.wait(2))
                    before = time.monotonic()
                self.assertLess(time.monotonic() - before, 2)
                self.assertFalse(provider.stopped)
                self.assertTrue(pending.done())
                state = self.ledger.snapshot()
                self.assertEqual(state["stop"]["reason"], "cleanup")
                self.assertEqual(state["sessions"][0]["cleanup"], "busy")
                self.assertGreater(state["unresolved_nanos"], 0)
            finally:
                unblock.set()
                returned.wait(2)
        until = time.monotonic() + 2
        while self.ledger.recover()["sessions"][0]["cleanup"] == "busy" and time.monotonic() < until:
            time.sleep(0.01)
        self.assertEqual(self.ledger.snapshot()["sessions"][0]["cleanup"], "reclaimed")

    def test_operator_stops_foreground_and_observation_across_workers(self):
        for arm in self.profile["arms"]:
            arm["roles"]["observation"] = dict(arm["roles"]["main"], temperature=1)
        self.start(concurrency=3)
        meter = metering.Meter(self.ledger, self.trial, fault="stall")
        both = threading.Event()

        def respond(request, kind):
            if len(meter.received_ids) == 2:
                both.set()
            return self.respond(request, kind)

        operator = budget.Ledger(self.path, self.manifest)
        worker = dict(REQUEST, instructions="Summarize the committed Conversation history")
        with meter.serve(respond, self.record) as provider, ThreadPoolExecutor(2) as pool:
            pending = [pool.submit(send, provider, req) for req in (REQUEST, worker)]
            self.assertTrue(both.wait(2))
            operator.cancel()
            for result in pending:
                result.result(timeout=2)
            self.assertEqual(send(provider, dict(REQUEST, instructions="changed"))[0], 403)
        state = operator.snapshot()
        self.assertEqual(state["stop"]["reason"], "operator")
        self.assertCountEqual(state["stop"]["pending"], meter.received_ids)
        self.assertCountEqual([a["role"] for a in state["attempts"]], ["main", "observation"])
        self.assertEqual(state["unresolved_nanos"], state["reserved_nanos"])
        self.assertGreater(state["reserved_nanos"], 0)
        attempts = [e for e in self.events if e["kind"] == "attempt"]
        self.assertEqual([e["outcome"] for e in attempts], ["canceled"] * 2)
        normalized = usage.measure_requests([e["receipt"] for e in attempts])
        self.assertCountEqual(normalized, meter.received_ids)
        for event in attempts:
            attempt = event["attempt_id"]
            self.assertEqual(event["receipt"]["request_id"], attempt)
            self.assertIsNone(event["receipt"]["usage"])
            for row in (event, normalized[attempt]):
                self.assertEqual(row["billing"], "unknown")
                for field in ("input_tokens", "output_tokens", "known_nanos"):
                    self.assertIsNone(row[field])
            self.assertIsNone(normalized[attempt]["total_nanos"])

    @contextmanager
    def after_reservation(self, meter):
        """Pause a real loopback request between the committed hold and dispatch."""
        reserved, resume = threading.Event(), threading.Event()
        reserve = self.ledger.reserve

        def pause_after_reservation(*args, **kwargs):
            hold = reserve(*args, **kwargs)
            reserved.set()
            self.assertTrue(resume.wait(3))
            return hold

        with patch.object(self.ledger, "reserve", pause_after_reservation), \
                meter.serve(self.respond, self.record) as provider, ThreadPoolExecutor(1) as pool:
            pending = pool.submit(send, provider)
            self.assertTrue(reserved.wait(3))
            yield resume, pending

    def test_dispatch_after_a_busy_writer_sends_and_settles_once(self):
        meter = self.start()
        with self.after_reservation(meter) as (resume, pending):
            with self.ledger.dispatch():
                resume.set()
                time.sleep(0.5)  # Longer than the former 300 ms writer timeout.
            self.assertEqual(pending.result(timeout=3)[0], 200)
        state = self.ledger.snapshot()
        self.assertIsNone(state["stop"])
        hold, = state["attempts"]
        self.assertEqual(meter.received_ids, [hold["attempt_id"]])
        self.assertEqual((hold["status"], hold["evidence"]), ("settled", "saved"))
        self.assertEqual((state["reserved_nanos"], state["settled_nanos"]), (0, hold["charge_nanos"]))

    def test_operator_revocation_wins_while_dispatch_waits_for_the_writer(self):
        meter = self.start()
        with self.after_reservation(meter) as (resume, pending):
            def clock():
                # cancel() owns the writer until the stop is committed.
                resume.set()
                time.sleep(0.5)
                return time.monotonic_ns()

            budget.Ledger(self.path, self.manifest, clock_ns=clock).cancel()
            self.assertEqual(pending.result(timeout=3)[0], 403)
        state = self.ledger.snapshot()
        self.assertEqual(state["stop"]["reason"], "operator")
        self.assertEqual(meter.received_ids, [])
        hold, = state["attempts"]
        self.assertEqual((hold["status"], hold["evidence"]), ("released", "saved"))

    def test_writer_timeout_before_reservation_does_not_cancel_the_study(self):
        meter = self.start()
        with meter.serve(self.respond, self.record) as provider:
            with self.ledger.dispatch():
                self.assertEqual(send(provider), (503, []))
            self.assertEqual(meter.received_ids, [])
            self.assertEqual(self.ledger.snapshot()["attempts"], [])
            self.assertEqual(send(provider)[0], 200)
        self.assertEqual(len(meter.received_ids), 1)

    def test_persistent_writer_retains_unsent_hold_for_recovery(self):
        meter = self.start()
        with self.after_reservation(meter) as (resume, pending), self.ledger.dispatch():
            resume.set()
            self.assertEqual(pending.result(timeout=4)[0], 503)
        self.assertEqual(meter.received_ids, [])
        state = self.ledger.recover()
        hold, = state["attempts"]
        self.assertEqual((hold["status"], hold["evidence"]), ("unresolved", "missing"))
        self.assertEqual(state["reserved_nanos"], hold["spend_nanos"])

    def test_writer_outlasting_ticket_stops_and_releases_without_sending(self):
        self.start()
        meter = metering.Meter(self.ledger, self.trial, seconds=1)
        with self.after_reservation(meter) as (resume, pending):
            with self.ledger.dispatch():
                resume.set()
                time.sleep(1.15)
            self.assertEqual(pending.result(timeout=3)[0], 504)
        state = self.ledger.snapshot()
        self.assertEqual(state["stop"]["reason"], "timeout")
        self.assertEqual(meter.received_ids, [])
        hold, = state["attempts"]
        self.assertEqual((hold["status"], hold["evidence"]), ("released", "saved"))
        self.assertEqual((state["reserved_nanos"], state["settled_nanos"]), (0, 0))

    def test_expired_committed_deadline_releases_only_before_send(self):
        self.start()
        # Simulate a delay between committing the hold and returning it to the caller.
        stale = budget.Ledger.create(self.path.with_name("stale.db"), self.manifest,
                                     clock_ns=lambda: time.monotonic_ns() - 2_000_000_000)
        meter = metering.Meter(stale, self.trial, seconds=1)
        with meter.serve(self.respond, self.record) as provider:
            self.assertEqual(send(provider)[0], 504)
        self.assertEqual(meter.received_ids, [])
        hold, = stale.snapshot()["attempts"]
        self.assertEqual(hold["status"], "released")
        self.assertIn("before send", hold["unsent_proof"])

    def test_absolute_deadline_interrupts_an_open_stream(self):
        self.start()
        meter = metering.Meter(self.ledger, self.trial, seconds=1, fault="stall")
        with meter.serve(self.respond, self.record) as provider:
            status, frames = send(provider)
        self.assertEqual(status, 200)
        self.assertEqual([f["type"] for f in frames], ["response.output_item.added"])
        hold, = self.ledger.snapshot()["attempts"]
        self.assertEqual(hold["status"], "unresolved")
        event, = [e for e in self.events if e["kind"] == "attempt"]
        self.assertEqual(event["outcome"], "timeout")
        self.assertLess(event["finished_ns"] - hold["deadline_ns"], 500_000_000)
        self.assertEqual(self.ledger.snapshot()["stop"]["reason"], "timeout")

    def test_writer_timeout_after_first_frame_closes_stream_without_a_second_status(self):
        self.start()
        meter = metering.Meter(self.ledger, self.trial, seconds=1, fault="stall")
        with meter.serve(self.respond, self.record) as provider:
            client = HTTPConnection("127.0.0.1", provider.server_port, timeout=5)
            try:
                client.request("POST", "/v1/responses", json.dumps(REQUEST))
                with client.getresponse() as response:
                    self.assertEqual(response.status, 200)
                    self.assertEqual(response.readline(), b"event: response.output_item.added\n")
                    with self.ledger.dispatch():
                        self.assertTrue(response.readline().startswith(b"data: "))
                        self.assertEqual(response.read(), b"\n")
                        self.assertFalse(self.ledger.active(self.trial))
            finally:
                client.close()
        state = self.ledger.recover()
        self.assertEqual(state["stop"]["reason"], "timeout")
        self.assertEqual(state["stop"]["pending"], meter.received_ids)
        self.assertGreater(state["unresolved_nanos"], 0)

    def test_unfinished_whole_response_keeps_the_reservation_without_delivering_a_reply(self):
        self.start()
        meter = metering.Meter(self.ledger, self.trial, seconds=1, fault="stall")
        with meter.serve(self.respond, self.record) as provider:
            self.assertEqual(send(provider, dict(REQUEST, stream=False)), (504, []))
        hold, = self.ledger.snapshot()["attempts"]
        self.assertEqual(hold["status"], "unresolved")
        event, = [e for e in self.events if e["kind"] == "attempt"]
        self.assertEqual(event["outcome"], "timeout")
        self.assertIsNone(event["first_frame_ns"])

    def test_interrupted_trial_can_inspect_flushed_events_without_inventing_a_result(self):
        self.start()
        out = self.path.parent / "trial"
        out.mkdir()
        evidence.save(out / "manifest.json", {"version": 1, "run_id": self.manifest["run_id"],
                                              "planned": self.manifest["planned"][:1]})
        observed = {"seq": 1, "channel": "effects", "kind": "history", "phase": "before"}
        with evidence.private_output(out / "events.jsonl") as stream:
            print(json.dumps(observed), file=stream)
            stream.write('{"seq": 2, "channel":')
        manifest, trials, scores, events = evidence.read_run(out)
        self.assertEqual(events, [observed])
        self.assertFalse(trials or scores)
        self.assertFalse(evidence.reconcile(manifest, trials, scores)["complete"])

    def test_failed_event_write_keeps_the_bill_and_stops_further_dispatch(self):
        meter = self.start()

        def fail(channel, kind, **fields):
            if kind == "attempt":
                raise OSError("private write failed")
            return self.record(channel, kind, **fields)

        with meter.serve(self.respond, fail) as provider:
            self.assertEqual(send(provider)[0], 200)
            self.assertEqual(send(provider, dict(REQUEST, instructions="another task"))[0], 403)
        state = budget.Ledger(self.path, self.manifest).snapshot()
        self.assertEqual(state["stop"]["reason"], "evidence")
        self.assertGreater(state["settled_nanos"], 0)
        self.assertEqual(state["attempts"][0]["evidence"], "missing")
        self.assertEqual(len(meter.received_ids), 1)

    @unittest.skipUnless(sys.platform == "linux" and DAEMON.is_file(), "requires the Linux fixture Daemon")
    def test_missing_usage_retains_hold_and_independent_core_verdict(self):
        self.profile["cases"] = ["conversation.feeling"]
        self.profile["capabilities"] = ["chat"]
        self.start()
        meter = metering.Meter(self.ledger, self.trial, fault="missing_usage")
        packet = catalog.load_case("conversation.feeling", 1)
        case = runner.executor(packet)
        trial = dict(self.manifest["planned"][0], run_id=self.manifest["run_id"], status="completed")
        case.execute(packet, DAEMON, self.record, trial, endpoint=meter)
        score = runner.adjudicate(packet, trial, case.checks(packet, trial, self.events))
        self.assertEqual(score["verdict"], "pass")
        hold, = self.ledger.snapshot()["attempts"]
        self.assertEqual(hold["status"], "unresolved")
        self.assertGreater(self.ledger.snapshot()["unresolved_nanos"], 0)
        event, = [e for e in self.events if e["kind"] == "attempt"]
        self.assertIsNone(event["receipt"]["usage"])
        self.assertEqual(event["billing"], "unknown")
        self.assertIsNone(event["known_nanos"])
        self.assertNotIn("bill", event["receipt"])

    def test_lost_response_never_replays_an_uncertain_request(self):
        self.start(retries=2, concurrency=2)
        meter = metering.Meter(self.ledger, self.trial, fault="drop")
        with meter.serve(self.respond, self.record) as provider:
            # Observe the ledger at the response boundary, before a fast retry can race cleanup.
            handler = provider.RequestHandlerClass
            send_error = handler.send_error
            stops = []

            def observe_error(request, code):
                stops.append(self.ledger.snapshot()["stop"])
                send_error(request, code)

            with patch.object(handler, "send_error", observe_error):
                self.assertEqual(send(provider), (502, []))
            self.assertIsNotNone(stops[0])
            self.assertEqual(stops[0]["reason"], "disconnect")
            self.assertEqual(send(provider), (403, []))
            self.assertEqual(send(provider, dict(REQUEST, instructions="different task")), (403, []))
        hold, = self.ledger.snapshot()["attempts"]
        self.assertEqual(meter.received_ids, [hold["attempt_id"]])
        self.assertEqual(hold["status"], "unresolved")
        self.assertEqual(self.ledger.snapshot()["reserved_nanos"], hold["spend_nanos"])

    def test_drop_during_writer_contention_closes_other_workers_before_503(self):
        self.start(concurrency=2)
        meter = metering.Meter(self.ledger, self.trial, fault="drop")
        other = budget.Ledger(self.path, self.manifest)
        second = metering.Meter(other, self.trial)
        accepted, drop = threading.Event(), threading.Event()

        def pause_at_peer(request, kind):
            accepted.set()
            self.assertTrue(drop.wait(5))
            return self.respond(request, kind)

        with meter.serve(pause_at_peer, self.record) as provider, second.serve(self.respond, self.record) as worker, \
                ThreadPoolExecutor(1) as pool:
            first = pool.submit(send, provider)
            self.assertTrue(accepted.wait(3))
            with other.dispatch():
                drop.set()
                self.assertEqual(first.result(timeout=4), (503, []))
                active = other.active(self.trial)
            self.assertEqual(send(worker, dict(REQUEST, instructions="different task")), (403, []))
            self.assertFalse(active)
        state = budget.Ledger(self.path, self.manifest).snapshot()
        hold, = state["attempts"]
        self.assertEqual(meter.received_ids, [hold["attempt_id"]])
        self.assertEqual(second.received_ids, [])
        self.assertEqual(state["stop"]["reason"], "disconnect")
        self.assertEqual(state["stop"]["pending"], meter.received_ids)
        self.assertEqual((hold["status"], hold["evidence"]), ("reserved", "pending"))
        self.assertGreater(state["reserved_nanos"], 0)
        recovered = budget.Ledger.recover_saved(self.path, self.manifest)
        self.assertEqual(recovered["stop"], state["stop"])
        self.assertEqual(recovered["unresolved_nanos"], state["reserved_nanos"])
        self.assertEqual(recovered["attempts"][0]["evidence"], "missing")

    def test_drop_closes_admission_before_a_distinct_request_can_follow_the_502(self):
        self.start(concurrency=2)
        meter = metering.Meter(self.ledger, self.trial, fault="drop")
        exposed, release = threading.Event(), threading.Event()
        with meter.serve(self.respond, self.record) as provider:
            handler = provider.RequestHandlerClass
            send_error = handler.send_error

            def pause_after_response(request, code):
                send_error(request, code)
                if code == 502 and not exposed.is_set():
                    exposed.set()
                    release.wait(timeout=10)

            with patch.object(handler, "send_error", pause_after_response):
                try:
                    self.assertEqual(send(provider), (502, []))
                    self.assertTrue(exposed.wait(timeout=2))
                    self.assertEqual(send(provider, dict(REQUEST, instructions="different task")), (403, []))
                    state = self.ledger.snapshot()
                    self.assertEqual(state["stop"]["reason"], "disconnect")
                    hold, = state["attempts"]
                    self.assertEqual(hold["status"], "unresolved")
                finally:
                    release.set()

    def test_capped_route_refuses_bypass_unknown_models_and_unbounded_actions(self):
        meter = self.start()
        with meter.serve(self.respond, self.record) as provider:
            for path in ("/v1/chat/completions", "http://example.invalid/v1/responses", "/v1/responses?target=other"):
                with self.subTest(path=path):
                    self.assertEqual(send(provider, path=path)[0], 403)
            for change in (dict(stream=0), dict(stream="false"), dict(stream=None),
                           dict(model="other"), dict(max_output_tokens=None),
                           dict(max_output_tokens=257), dict(tools=[{"type": "web_search"}]), dict(background=True)):
                with self.subTest(change=change):
                    self.assertEqual(send(provider, dict(REQUEST, **change))[0], 403)
        self.assertEqual(meter.received_ids, [])
        self.assertEqual(self.ledger.snapshot()["attempts"], [])
        self.profile["recipients"]["simulator"]["endpoint"] = "https://other.invalid/v1"
        changed = plan.prepare(self.profile)
        ledger = budget.Ledger.create(self.path.with_name("other.db"), changed)
        with self.assertRaises(budget.Refused):
            metering.Meter(ledger, changed["planned"][0]["trial_id"])
        self.assertEqual(ledger.snapshot()["attempts"], [])

    def test_background_hold_blocks_a_main_request_that_only_fits_after_settlement(self):
        for arm in self.profile["arms"]:
            arm["roles"]["observation"] = dict(arm["roles"]["main"], temperature=1)
        meter = self.start(concurrency=2, spend_nanos=180_000)
        waiting, release = threading.Event(), threading.Event()
        upstream = []
        meter.observe_peer = upstream.append

        def blocked(request, kind):
            if kind == "observer":
                waiting.set()
                release.wait(timeout=3)
            return self.respond(request, kind)

        worker = dict(REQUEST, instructions="Summarize the committed Conversation history")
        with meter.serve(blocked, self.record) as provider, ThreadPoolExecutor(1) as pool:
            pending = pool.submit(send, provider, worker)
            try:
                self.assertTrue(waiting.wait(timeout=2))
                self.assertEqual(send(provider)[0], 403)
                self.assertEqual(len(meter.received_ids), 1)
                self.assertEqual([a["role"] for a in upstream], ["observation"])
                self.assertIsNone(upstream[0]["output_bytes"])
            finally:
                release.set()
            self.assertEqual(pending.result()[0], 200)
            self.assertEqual(send(provider)[0], 200)
        holds = self.ledger.snapshot()["attempts"]
        self.assertEqual(meter.received_ids, [h["attempt_id"] for h in holds])
        self.assertEqual([h["role"] for h in holds], ["observation", "main"])

    def test_scripts_cannot_emit_unreserved_tools_or_exceed_the_output_bound(self):
        meter = self.start(concurrency=3)
        tool = {"id": "work", "function": {"name": "task", "arguments": "{}"}}
        scripts = iter([({"tool_calls": [tool]}, "tool_calls"), ({"content": "x" * 100}, "stop")])
        with meter.serve(lambda *_: next(scripts), self.record) as provider:
            self.assertEqual(send(provider, dict(REQUEST, max_output_tokens=64)), (502, []))
            self.assertEqual(send(provider), (502, []))
        self.assertEqual([h["status"] for h in self.ledger.snapshot()["attempts"]], ["unresolved"] * 2)

    def test_exhaustion_revokes_even_a_smaller_followup_that_would_fit(self):
        meter = self.start(spend_nanos=120_000)
        with meter.serve(self.respond, self.record) as provider:
            self.assertEqual(send(provider, dict(REQUEST, max_output_tokens=100))[0], 403)
            self.assertEqual(send(provider)[0], 403)
        self.assertFalse(meter.received_ids)
        self.assertEqual(self.ledger.snapshot()["stop"]["reason"], "exhausted")

    def test_whole_responses_preserve_the_wire_and_settle_without_a_token_timestamp(self):
        meter = self.start(requests=2)
        wires = []
        meter.observe_wire = wires.append
        requests = [dict(REQUEST, stream=False), {k: v for k, v in REQUEST.items() if k != "stream"}]
        for request in requests:
            with meter.serve(self.respond, self.record) as provider:
                status, result = send(provider, request)
                self.assertEqual(status, 200)
                self.assertEqual(result["output"][0]["content"][0]["text"], "Done.")
                self.assertEqual(result["status"], "completed")
                self.assertEqual(result["usage"], self.events[-1]["receipt"]["usage"])
        self.assertEqual(wires, requests)
        self.assertEqual([a["status"] for a in self.ledger.snapshot()["attempts"]], ["settled", "settled"])
        self.assertFalse(any(e["kind"] == "provider_first_token" for e in self.events))
        self.assertTrue(all(e["first_frame_ns"] is None for e in self.events if e["kind"] == "attempt"))

    def test_one_stream_one_committed_hold_and_one_peer_bill(self):
        meter = self.start(requests=1)
        upstream = []
        meter.observe_peer = upstream.append

        def peer(request, kind):
            self.before_reply = self.ledger.snapshot()
            return self.respond(request, kind)

        with meter.serve(peer, self.record) as provider:
            status, frames = send(provider)
            self.assertEqual(status, 200)
            self.assertEqual(frames[1]["delta"], "Done.")
            self.assertEqual(sum(e["kind"] == "provider_first_token" for e in self.events), 1)
            self.assertEqual(send(provider)[0], 403)
        self.assertEqual(len(self.received), 1)
        hold, = self.before_reply["attempts"]
        self.assertEqual(hold["status"], "reserved")
        self.assertEqual(hold["output_tokens"], 16)
        self.assertEqual(hold["spend_nanos"], hold["input_tokens"] * 1000 + 64000)
        attempt, = self.ledger.snapshot()["attempts"]
        self.assertEqual(attempt["status"], "settled")
        self.assertLess(attempt["charge_nanos"], hold["spend_nanos"])
        self.assertEqual(meter.received_ids, [hold["attempt_id"]])
        event, = [e for e in self.events if e["kind"] == "attempt"]
        self.assertEqual(event["receipt"]["usage"], frames[-1]["response"]["usage"])
        self.assertEqual(event["receipt"]["bill"]["source"], "simulated-peer")
        self.assertEqual(event["returned_model"], "synthetic")
        self.assertEqual(event["billing"], "reconciled_bill")
        self.assertEqual(event["known_nanos"], attempt["charge_nanos"])
        self.assertEqual(upstream, [dict(attempt_id=hold["attempt_id"], trial_id=self.trial, role="main",
                                         input_bytes=len(json.dumps(REQUEST)), output_bytes=20)])
        self.assertEqual(event["input_tokens"], hold["input_tokens"])
        self.assertEqual(event["receipt"]["request_id"], hold["attempt_id"])
        self.assertLessEqual(hold["reserved_ns"], event["dispatch_ns"])
        self.assertLessEqual(event["dispatch_ns"], event["first_frame_ns"])
        self.assertLessEqual(event["first_frame_ns"], event["finished_ns"])
        self.assertNotIn("downstream-only", json.dumps(self.events))
        self.assertNotIn("sample", json.dumps(self.events))
