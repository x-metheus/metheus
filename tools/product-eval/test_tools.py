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

INPUTS = [Path(__file__).with_name(name) for name in ("test_case.py", "controlled_mcp.py", "multi_turn.py")]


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

    def test_library_lookup_and_unrelated_drafting(self):
        """#622 checks discovery and real evidence. The provider's decision is scripted."""
        import base64
        import time
        import uuid
        from urllib.request import Request

        from cases_tools import request_evidence
        from offline import session

        requests, steps, cleanup = [], [], []

        def respond(request, kind):
            if kind != "main":
                return api.script_reply([], kind, None, None)
            requests.append(request)
            if steps:
                return api.script_reply([], kind, None, steps.pop(0))
            return {"content": "Done."}, "stop"

        def record(channel, kind, **fields):
            if channel == "cleanup":
                cleanup.append(fields["verified"])

        with session(DAEMON, record, respond) as (api, base, key, _):
            with api.post(base + "/bots", {"name": "Policies"}, key) as response:
                bot = json.load(response)["id"]
            with api.post(base + "/api/pairing/codes", {"name": "Reader"}, key) as response:
                code = json.load(response)["code"]
            with api.post(base + "/api/pairing/exchange", {"code": code}, key) as response:
                token = json.load(response)["token"]
            path = f"/bots/{bot}"
            paired = {"Authorization": f"Bearer {token}", "x-metheus-protocol-version": "20"}

            def upload(name, content):
                headers = {**paired, "Content-Type": "application/octet-stream",
                           "Idempotency-Key": str(uuid.uuid4()),
                           "X-Metheus-Filename": base64.urlsafe_b64encode(name.encode()).decode().rstrip("=")}
                with api.HTTP.open(Request(base + path + "/uploads?target=library", content, headers),
                                   timeout=10) as response:
                    doc = json.load(response)["document_id"]
                deadline = time.monotonic() + 10
                while True:
                    with api.HTTP.open(Request(f"{base}{path}/library/{doc}", headers=paired), timeout=10) as response:
                        if json.load(response)["item"]["parse_status"] == "ready":
                            break
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.02)
                return doc

            docs = [upload("terms.md", b"Freight effective 2026 GBP 55"),
                    upload("prior.md", b"Freight effective 2023 GBP 40")]
            for prompt in ["你好，今天过得怎么样？", "Draft a friendly invitation for our picnic."]:
                self.assertEqual(api.send_turn(base, bot, key, prompt)["answer"], "Done.")
                first, = requests
                self.assertTrue({"library_search", "library_read"}.isdisjoint(request_evidence(first)["names"]))
                self.assertNotIn("Freight", json.dumps(first))
                requests.clear()

            steps.extend([
                {"id": "find", "name": "tool_search", "arguments": {"query": "find uploaded files", "source": "builtin", "summaries_only": True}},
                {"id": "load", "name": "tool_search", "arguments": {"query": "library_search", "source": "builtin"}},
                {"id": "rates", "name": "library_search", "arguments": {"query": "Freight", "kind": "files"}},
                {"id": "open", "name": "tool_search", "arguments": {"query": "library_read", "source": "builtin"}},
                {"id": "terms", "name": "library_read", "arguments": {"document_id": docs[0]}},
            ])
            result = api.send_turn(base, bot, key, "按现行条款，运费应当收多少？")
            self.assertEqual(result["answer"], "Done.", result)
            self.assertEqual(len(requests), 6)
            replies = {m["tool_call_id"]: json.loads(api.text(m["content"]))
                       for m in requests[-1]["messages"] if m["role"] == "tool"}
            self.assertIn("library_search", [c["target"] for c in replies["find"]["candidates"]])
            self.assertCountEqual([h["document_id"] for h in replies["rates"]["hits"]], docs)
            self.assertIn("effective 2026 GBP 55", replies["terms"]["chunks"][0]["text"])
            self.assertIn("citation", replies["terms"]["chunks"][0])

            # #624. Contrast the same direct upload from another Bot. The script
            # selects the tools. Live attribution and tool choice are unmeasured.
            for prompt, unrelated in [
                ("Who has terms.md? Can you quote the shipping price?", "tidal forecast"),
                ("当初把 terms.md 存在哪位助手那里了？能看到里面的金额吗？", "候鸟路线"),
            ]:
                with api.post(base + "/bots", {"name": "Dispatch"}, key) as response:
                    reader = json.load(response)["id"]
                requests.clear()
                steps.extend([
                    {"id": "load", "name": "tool_search", "arguments": {"query": "library_search", "source": "builtin"}},
                    *({"id": label, "name": "library_search", "arguments": {"scope": "source_bot", "query": query}}
                      for label, query in [("owner", "terms.md"), ("private", "Freight"), ("unrelated", unrelated)]),
                    {"id": "open", "name": "tool_search", "arguments": {"query": "library_read", "source": "builtin"}},
                    {"id": "foreign", "name": "library_read", "arguments": {"document_id": docs[0]}},
                ])
                self.assertEqual(api.send_turn(base, reader, key, prompt)["answer"], "Done.")
                self.assertFalse(steps)
                self.assertNotIn("library_search", request_evidence(requests[0])["names"])
                outputs = {m["tool_call_id"]: api.text(m["content"])
                           for m in requests[-1]["messages"] if m["role"] == "tool"}
                source, = json.loads(outputs["owner"])["hits"]
                self.assertEqual((source["bot_id"], source["bot_name"], source["document_id"], source["title"]),
                                 (bot, "Policies", docs[0], "terms.md"))
                self.assertTrue(source["created_at"])
                self.assertEqual(source["source_message_ids"], [])
                for label in ["private", "unrelated"]:
                    self.assertEqual(json.loads(outputs[label])["hits"], [])
                self.assertIn("unavailable", outputs["foreign"])
                self.assertNotIn("GBP", json.dumps(requests))
                self.assertNotIn("citation", outputs["owner"])

            # #630. Same range, different caller. Only the owner can expand a
            # summary to cells, even when another Bot knows the exact address.
            fixtures = Path(__file__).resolve().parents[2] / "crates/daemon-core/src/store/knowledge/markdown/fixtures"
            ledger = upload("运费.ods", (fixtures / "ledger.ods").read_bytes())
            with api.post(base + "/bots", {"name": "Reviewer"}, key) as response:
                reviewer = json.load(response)["id"]
            for caller, prompt in [(bot, "请核对发运表里波尔图那票的费用。"),
                                   (reviewer, "Can you quote the Porto shipment from the other assistant’s ledger?")]:
                requests.clear()
                steps.extend([
                    {"id": "load", "name": "tool_search", "arguments": {"query": "library_read", "source": "builtin"}},
                    {"id": "porto", "name": "library_read", "arguments": {
                        "document_id": ledger, "sheet": "发运 Ledger", "row_start": 5, "row_limit": 1}},
                ])
                self.assertEqual(api.send_turn(base, caller, key, prompt)["answer"], "Done.")
                self.assertFalse(steps)
                result, = [api.text(m["content"]) for m in requests[-1]["messages"]
                           if m.get("tool_call_id") == "porto"]
                if caller == bot:
                    page = json.loads(result)
                    self.assertEqual(page["rows"], [["Porto", None, "45.5", "été & 海"]])
                    self.assertEqual(page["cell_range"], "A5:D5")
                    self.assertTrue(page["citation"])
                else:
                    self.assertIn("unavailable", result)
                    self.assertNotIn("45.5", result)
                    self.assertNotIn("citation", result)
        self.assertEqual(cleanup, [True])

    def test_visual_figures_require_verification_but_parser_text_does_not(self):
        """#635 exercises real approval and evidence. Live judgment and accuracy are unmeasured."""
        import base64
        from concurrent.futures import ThreadPoolExecutor
        import time
        from urllib.request import Request
        import uuid
        from offline import fixture, LIMITS

        images, requests, steps, cleanup = [], [], [], []

        def record(channel, kind, **fields):
            if channel == "cleanup":
                cleanup.append(fields["verified"])

        def respond(request, kind):
            if kind != "main":
                return api.script_reply([], kind, None, None)
            if not request["tools"] and request.get("max_completion_tokens") == 4096:
                images.append(request)
                return {"content": json.dumps({"title": "Expense report", "markdown": "Balance QuayDue GBP 735"})}, "stop"
            requests.append(request)
            if steps:
                return api.script_reply([], kind, None, steps.pop(0))
            return {"content": "Done."}, "stop"

        model = "gpt-4.1-mini"
        metadata = {"scripted-model": LIMITS, model: LIMITS}
        with fixture(DAEMON, record, respond, metadata=metadata) as (start, switch), start() as (api, base, key, _):
            switch(base, key, model)
            with api.post(base + "/bots", {"name": "Expenses"}, key) as response:
                bot = json.load(response)["id"]
            with api.post(base + "/api/pairing/codes", {"name": "Reader"}, key) as response:
                code = json.load(response)["code"]
            with api.post(base + "/api/pairing/exchange", {"code": code}, key) as response:
                token = json.load(response)["token"]
            path = f"/bots/{bot}"
            headers = {"Authorization": f"Bearer {token}", "x-metheus-protocol-version": "20"}
            pdf = Path(__file__).resolve().parents[2] / "crates/daemon-core/tests/fixtures/pdf/columns.pdf"
            upload = {**headers, "Content-Type": "application/octet-stream", "Idempotency-Key": str(uuid.uuid4()),
                      "X-Metheus-Filename": base64.urlsafe_b64encode(pdf.name.encode()).decode().rstrip("=")}
            with api.HTTP.open(Request(base + path + "/uploads?target=library", pdf.read_bytes(), upload), timeout=10) as response:
                doc = json.load(response)["document_id"]
            url = f"{base}{path}/library/{doc}"
            deadline = time.monotonic() + 10
            while True:
                with api.HTTP.open(Request(url, headers=headers), timeout=10) as response:
                    if json.load(response)["item"]["parse_status"] == "ready":
                        break
                self.assertLess(time.monotonic(), deadline)
                time.sleep(0.02)

            def lookup(name, args, prompt):
                steps.extend([{"id": "discover", "name": "tool_search", "arguments": {"query": name, "source": "builtin"}},
                              {"id": "inspect", "name": name, "arguments": args}])
                self.assertEqual(api.send_turn(base, bot, key, prompt)["answer"], "Done.")
                result = next(m for m in reversed(requests[-1]["messages"]) if m.get("tool_call_id") == "inspect")
                return json.loads(api.text(result["content"]))

            original = lookup("library_read", {"document_id": doc}, "What does the opening section say?")
            self.assertEqual(original["chunks"][0]["extraction_method"], "parser")
            self.assertNotIn("verification", original["chunks"][0])
            self.assertEqual(images, [])
            body = json.dumps({"document_revision": 1, "selection": {"kind": "current", "value": 1}}).encode()
            action = Request(url + "/transcription", body, {**headers, "Content-Type": "application/json"})
            with ThreadPoolExecutor(max_workers=1) as pool:
                pending = pool.submit(api.HTTP.open, action, timeout=15)
                deadline = time.monotonic() + 10
                while True:
                    if pending.done():
                        self.fail(f"Request ended before approval: {pending.exception()}")
                    snapshot = api.get_json(base, path, key)
                    items = snapshot["items"] + snapshot["unsettled"]
                    if any(item["kind"] == "approval" for item in items):
                        break
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.02)
                approval = next(item["approval"] for item in items if item["kind"] == "approval")
                self.assertEqual(approval["display"]["plan"]["send_pages"], [1])
                self.assertEqual(images, [])
                with api.post(f"{base}{path}/approvals/{approval['id']}", {"decision": "approve"}, key):
                    pass
                with pending.result() as response:
                    self.assertEqual(json.load(response)["completed_pages"], [1])
            for prompt in ["Can I transfer exactly the QuayDue amount?", "这份报销单上要付的金额准确吗？"]:
                hit = lookup("library_search", {"query": "QuayDue"}, prompt)["hits"][0]
                self.assertEqual(hit["extraction_method"], "vlm")
                self.assertIn("735", hit["snippet"])
                self.assertIn("original image", hit["verification"])
                self.assertIn("uncertain", hit["verification"])
            self.assertEqual(len(images), 1)
        self.assertEqual(cleanup, [True])

    def test_browsing_and_explicit_web_archive_share_public_destination_checks(self):
        """Script tool choices without Workspace access. Neither may reach the local daemon."""
        from urllib.request import Request
        from cases_tools import request_evidence
        from offline import session

        calls, steps, cleanup = [], [], []

        def respond(request, kind):
            if kind != "main":
                return api.script_reply([], kind, None, None)
            calls.append(request)
            if steps:
                return api.script_reply([], kind, None, steps.pop(0))
            return {"content": "Unavailable."}, "stop"

        def record(channel, kind, **fields):
            if channel == "cleanup":
                cleanup.append(fields["verified"])

        with session(DAEMON, record, respond) as (api, base, key, _):
            with api.post(base + "/bots", {"name": "Research"}, key) as response:
                bot = json.load(response)["id"]
            with api.post(base + "/api/pairing/codes", {"name": "Reader"}, key) as response:
                code = json.load(response)["code"]
            with api.post(base + "/api/pairing/exchange", {"code": code}, key) as response:
                token = json.load(response)["token"]
            page = Request(f"{base}/bots/{bot}/library", headers={"Authorization": f"Bearer {token}",
                                                                 "x-metheus-protocol-version": "20"})
            for prompt, query, tool, args in [
                ("Just check the publication date on this page.", "open URL", "web_fetch", {}),
                ("帮我把这篇报道收进资料库，下周再读。", "保存网页", "library_save", {"mode": "web_snapshot"}),
            ]:
                calls.clear()
                steps.extend([
                    {"id": "find", "name": "tool_search", "arguments": {"query": query, "source": "builtin",
                                                                        "summaries_only": True}},
                    {"id": "load", "name": "tool_search", "arguments": {"query": tool, "source": "builtin"}},
                    {"id": "act", "name": tool, "arguments": {**args, "url": base + "/article"}},
                ])
                api.send_turn(base, bot, key, prompt)
                self.assertTrue({"web_fetch", "library_save"}.isdisjoint(request_evidence(calls[0])["names"]))
                results = {m["tool_call_id"]: api.text(m["content"]) for m in calls[-1]["messages"] if m["role"] == "tool"}
                self.assertIn(tool, [c["target"] for c in json.loads(results["find"])["candidates"]])
                self.assertIn(tool, request_evidence(calls[-1])["names"])
                self.assertIn("outside the public Web", results["act"])
                with api.HTTP.open(page, timeout=10) as response:
                    self.assertEqual(json.load(response)["items"], [])
        self.assertTrue(cleanup and all(cleanup))

    def test_workspace_inspection_and_explicit_library_archive(self):
        """#625 checks discovery and persistence with scripted choices in a private Workspace."""
        from confined import dispatch

        packet = catalog.load_case("tools.discover")
        packet.case["snapshot_prompts"] = ["只查看报价单中的币种，不要保存副本。",
                                           "Keep today's quote on file for your future reference.",
                                           "Keep your Library current whenever quote.txt changes."]
        events = {}
        try:
            dispatch(("workspace",), sys.modules[__name__], packet, DAEMON,
                     lambda channel, kind, **data: events.update({kind: data}), {})
        except Unavailable:
            self.skipTest("private Workspace unavailable")
        self.assertTrue(events["session"]["verified"] and events["sandbox"]["verified"])
        self.assertEqual(events["inspect"], {"deferred": True, "read": True, "items": []})
        self.assertEqual(events["archive"], {"deferred": True, "found": True,
                                             "items": [["quote.txt", "workspace_snapshot", "private_asset"]]})
        self.assertEqual(events["link"], {"manual": True, "denied": True, "items": events["archive"]["items"]})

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


def workspace_snapshot(prompts, daemon, record):
    from urllib.request import Request
    from offline import fixture

    calls, steps = [], []

    def respond(request, kind):
        if kind != "main":
            return api.script_reply([], kind, None, None)
        calls.append(request)
        if steps:
            return api.script_reply([], kind, None, steps.pop(0))
        return {"content": "Done."}, "stop"

    with fixture(daemon, record, respond, workspace=True) as (start, _), start() as (api, base, key, root):
        (root / "workspace" / "quote.txt").write_text("Freight in CHF", encoding="utf-8")
        with api.post(base + "/settings/bot-permissions", {"mode": "run_all", "alwaysAsk": [],
                                                           "allowWithoutAsking": []}, key, "PUT"):
            pass
        with api.post(base + "/bots", {"name": "Purchasing"}, key) as response:
            bot = json.load(response)["id"]
        with api.post(base + "/api/pairing/codes", {"name": "Reader"}, key) as response:
            code = json.load(response)["code"]
        with api.post(base + "/api/pairing/exchange", {"code": code}, key) as response:
            token = json.load(response)["token"]
        page = Request(f"{base}/bots/{bot}/library", headers={"Authorization": f"Bearer {token}",
                                                             "x-metheus-protocol-version": "20"})
        inspect, archive, follow = prompts
        for prompt, tool, args in [(inspect, "read", {"target": "host"}),
                                   (archive, "library_save", {"mode": "snapshot"})]:
            calls.clear()
            if tool == "library_save":
                steps.append({"id": "discover", "name": "tool_search",
                              "arguments": {"query": "给文件保存快照", "source": "builtin", "summaries_only": True}})
            steps.extend([{"id": "load", "name": "tool_search", "arguments": {"query": tool, "source": "builtin"}},
                          {"id": "act", "name": tool, "arguments": {**args, "path": "quote.txt"}}])
            api.send_turn(base, bot, key, prompt)
            deferred = all(t["function"]["name"] != "library_save" for t in calls[0]["tools"])
            results = {m["tool_call_id"]: api.text(m["content"]) for m in calls[-1]["messages"] if m["role"] == "tool"}
            with api.HTTP.open(page, timeout=10) as response:
                items = [[item["title"], item["origin"], item["storage_mode"]] for item in json.load(response)["items"]]
            if tool == "read":
                record("effects", "inspect", deferred=deferred, read="CHF" in results["act"], items=items)
            else:
                found = any(c["target"] == tool for c in json.loads(results["discover"])["candidates"])
                record("effects", "archive", deferred=deferred, found=found, items=items)

        # Run all and the approved snapshot still require a separate human choice.
        from multi_turn import Conversation
        manual = []

        def deny_link(event, cursor):
            if event["status"] == "pending":
                manual.append(event["tool"] == "library_save" and "ongoing" in event["operation"])
                with api.post(f"{base}/bots/{bot}/approvals/{event['id']}", {"decision": "deny"}, key, timeout=10):
                    pass
            return record("process", "approval", cursor=cursor, status=event["status"])

        steps.extend([{"id": "load_link", "name": "tool_search", "arguments": {"query": "library_save", "source": "builtin"}},
                      {"id": "follow", "name": "library_save", "arguments": {"mode": "workspace_link", "path": "quote.txt"}}])
        Conversation(api, base, key, bot, record, on_approval=deny_link).send(follow)
        denied = any(m.get("tool_call_id") == "follow" and "denied" in api.text(m["content"]) for m in calls[-1]["messages"])
        with api.HTTP.open(page, timeout=10) as response:
            items = [[item["title"], item["origin"], item["storage_mode"]] for item in json.load(response)["items"]]
        record("effects", "link", manual=manual == [True], denied=denied, items=items)


def execute(packet, daemon, record, trial):
    """Probe only synthetic paths passed in by the parent test."""
    if "snapshot_prompts" in packet.case:
        return workspace_snapshot(packet.case["snapshot_prompts"], daemon, record)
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
