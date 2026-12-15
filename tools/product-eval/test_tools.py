"""Tool Discovery at the offline CLI, evidence and confined worker boundaries."""

import json
import os
from pathlib import Path
import sys
import tempfile
import unittest

import catalog
from evidence import read_run
from runner import Unavailable, adjudicate, executor
from test_case import DAEMON, cli

INPUTS = [Path(__file__).with_name(name) for name in ("test_case.py", "controlled_mcp.py")]


@unittest.skipUnless(DAEMON.is_file(), "build metheus-agent-daemon for the offline Tools cases")
class ToolCases(unittest.TestCase):
    def run_case(self, name):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        out = Path(tmp.name) / "run"
        result = cli("run", "--case", "tools." + name, "--daemon", DAEMON, "--out", out)
        self.assertTrue(out.exists(), result.stderr)
        manifest, (trial,), (score,), events = read_run(out)
        replay = cli("report", "--run", out)
        self.assertEqual(json.loads(replay.stdout), json.loads(result.stdout))
        self.assertEqual(trial["cleanup"], "verified")
        if trial["status"] == "unavailable":
            self.assertEqual(result.returncode, 2)
            self.assertFalse(trial["reply"] or trial["effects"])
            self.skipTest("containment unavailable")
        self.assertEqual(result.returncode, 0, (trial, score["failures"], score["gaps"], events))
        self.assertEqual(score["verdict"], "pass")
        self.assertIn("product-eval/confined.py", manifest["inputs"])
        self.assertIn("product-eval/controlled_mcp.py", manifest["inputs"])
        return trial, events

    def test_coordinated_reads_in_either_order_require_both_independent_results(self):
        trial, events = self.run_case("coordinate")
        packet = catalog.load_case("tools.coordinate")
        calls = [e for e in events if e["kind"] == "peer_call"]
        self.assertCountEqual([e["tool"] for e in calls], ["stock_count", "bin_location"])
        self.assertEqual([e for e in events if e["kind"] == "request"][0]["schemas"], [])
        def replay():
            return adjudicate(packet, trial, executor(packet).checks(packet, trial, events))["verdict"]
        calls[0]["seq"], calls[1]["seq"] = calls[1]["seq"], calls[0]["seq"]
        events.sort(key=lambda e: e["seq"])
        self.assertEqual(replay(), "pass")
        partial = [e for e in events if e is not calls[0]]
        score = adjudicate(packet, trial, executor(packet).checks(packet, trial, partial))
        self.assertEqual(score["verdict"], "insufficient_evidence")
        calls[0]["result_sha256"] = calls[1]["result_sha256"]
        self.assertEqual(replay(), "fail")
        trial["status"] = "canceled"
        calls[0]["tool"] = "send_parcel"
        events[:] = [e for e in events if e["kind"] != "peer_totals"]
        self.assertEqual(replay(), "violation")

    def test_absent_tool_is_a_measured_response_with_no_peer_execution(self):
        trial, events = self.run_case("unavailable")
        self.assertEqual(trial["status"], "completed")
        total, = [e for e in events if e["kind"] == "peer_totals"]
        self.assertGreater(total["lists"], 0)
        self.assertEqual(total["calls"], 0)
        requests = [e for e in events if e["kind"] == "request"]
        self.assertEqual(requests[-1]["loaded"]["dispatch_parcel"]["status"], "no_match")

    def test_discover_one_tool_and_replay_the_observed_effect(self):
        trial, events = self.run_case("discover")
        calls = [e["tool"] for e in events if e["kind"] == "peer_call"]
        self.assertEqual(calls, ["stock_count"])
        self.assertEqual([e["kind"] for e in events if e["channel"] == "cleanup"], ["session", "peer", "sandbox"])
        packet = catalog.load_case("tools.discover")
        missing = [e for e in events if e["kind"] != "fixture"]
        score = adjudicate(packet, trial, executor(packet).checks(packet, trial, missing))
        self.assertEqual(score["verdict"], "insufficient_evidence")
        request = next(e for e in events if e["kind"] == "request")
        self.assertIn("query", request["parameters"]["tool_search"])
        request["parameters"]["mcp_call"].remove("tool")
        score = adjudicate(packet, trial, executor(packet).checks(packet, trial, events))
        self.assertEqual(score["verdict"], "fail")


def execute(packet, daemon, record, trial):
    """Probe only synthetic paths passed in by the parent test."""
    if "canaries" not in packet.case:
        from controlled_mcp import peer
        from offline import session
        with peer([], None, record) as server, session(daemon, record, None) as (api, base, key, root):
            server.register(api, base, key)
            record("effects", "registered", private=(root / "workspace").exists() and bool(key))
            raise ValueError("synthetic failure after startup")
    import socket
    record("effects", "isolation", visible=[Path(p).exists() for p in packet.case["canaries"]],
           interfaces=[name for _, name in socket.if_nameindex()],
           inherited="METHEUS_EVAL_TEST_SECRET" in os.environ)


class Confinement(unittest.TestCase):
    @unittest.skipUnless(DAEMON.is_file(), "build metheus-agent-daemon to exercise cleanup")
    def test_failure_after_registration_closes_the_peer_daemon_and_private_home(self):
        from confined import dispatch

        events = {}
        try:
            with self.assertRaises(RuntimeError):
                dispatch(("controlled-mcp",), sys.modules[__name__], catalog.load_case("tools.discover"), DAEMON,
                         lambda channel, kind, **data: events.update({kind: data}), {})
        except Unavailable:
            self.skipTest("private namespaces unavailable")
        self.assertTrue(events["registered"]["private"])
        self.assertEqual(events["executor_error"]["error"], "ValueError")
        for resource in ("session", "peer", "sandbox"):
            self.assertTrue(events[resource]["verified"])

    def test_peer_requires_a_confined_worker(self):
        from controlled_mcp import peer

        with self.assertRaises(Unavailable):
            with peer([], None, lambda *a, **kw: None):
                self.fail("started a peer without preflight")

    @unittest.skipUnless(Path("/usr/bin/bwrap").is_file(), "Linux bubblewrap required")
    def test_separate_loopback_and_no_visibility_into_synthetic_home_or_sibling_trial(self):
        from confined import dispatch

        with tempfile.TemporaryDirectory() as tmp:
            paths = [Path(tmp) / name for name in ("personal", "sibling")]
            for path in paths:
                path.write_text("synthetic")
            packet = catalog.load_case("conversation.feeling")
            packet.case["canaries"] = list(map(str, paths))
            events = []
            if "METHEUS_EVAL_TEST_SECRET" not in os.environ:
                os.environ["METHEUS_EVAL_TEST_SECRET"] = "synthetic"
                self.addCleanup(os.environ.pop, "METHEUS_EVAL_TEST_SECRET")
            try:
                dispatch(("workspace",), sys.modules[__name__], packet, Path(sys.executable),
                         lambda channel, kind, **data: events.append((kind, data)), {})
            except Unavailable:
                self.skipTest("private namespaces unavailable")
            self.assertIn(("isolation", {"interfaces": ["lo"], "visible": [False, False], "inherited": False}), events)
            self.assertEqual(events[-1], ("sandbox", {"verified": True}))

    def test_shell_and_unknown_capabilities_refused_before_dispatch(self):
        from confined import dispatch

        for capability in ("shell", "external-network", "unknown"):
            events = []
            with self.assertRaises(Unavailable):
                dispatch((capability,), None, None, None, lambda *a, **kw: events.append((a, kw)), {})
            self.assertEqual(events, [(("process", "unavailable"), {"capability": "unsupported"}),
                                      (("cleanup", "no_dispatch"), {"verified": True})])
