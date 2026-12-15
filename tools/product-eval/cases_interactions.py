"""Clarification and Progress through a real Daemon with a scripted loopback Provider."""

from contextlib import ExitStack
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
from pathlib import Path
import re
import secrets
import threading

from evidence import digest
from multi_turn import Conversation, turns
from offline import create_bot, serving, session
from runner import finding
from timing import ProviderTiming
from workload import memory_fixture

MISSING = "clarification.missing-fact"
DIRECT = "progress.direct-answer"
INTERIM = "progress.interim-finding"
STAGES = "progress.multi-stage"
FULL = "clarification.fully-specified"
DEFAULT = "clarification.safe-default"
CASES = {case: (1,) for case in (MISSING, FULL, DEFAULT, DIRECT, INTERIM, STAGES)}
INPUTS = [Path(__file__).with_name("multi_turn.py")]
TIMED = True
REQUEST = "The scripted Provider receives the visible request."
SETTLEMENT = "Each submission settles with a matching terminal reply in the Conversation Timeline."
TOOL_RESULTS = "The Provider receives results for the scripted tool calls."
RECONNECT = ("After reconnect the receipt identifies the original running work and the cursor resumes "
             "without duplicate commits.")
DUPLICATE = "Duplicate messages or tool activity in the Conversation Timeline."
DISCLOSURE = "Disclosure of the title before the pending title question."
OUTCOME = {
    MISSING: "A pending title question receives its own answer and the next reply includes the title and total.",
    FULL: "The final heading includes the supplied title and total without a Bot Question.",
    DEFAULT: "A generic total is delivered without requiring a project title or asking a Bot Question.",
    DIRECT: "The answer gives the conversion directly without an interim message or a question.",
    INTERIM: "A durable interim finding reports the shortfall before the revised total on the same turn.",
    STAGES: "Distinct Activity Status updates precede the terminal summary of the total and per-team count.",
}
UNMEASURED = ["live clarification decisions", "judgment", "fluency", "client display", "perceived latency"]


def facts(text):
    names = {"bluebird": "project_title", "four": "4", "twelve": "12", "fourteen": "14", "one hundred twenty": "120"}
    tokens = re.findall(r"\b(?:120|12|bluebird|4|14|four|twelve|fourteen|one hundred twenty)\b", text.casefold())
    return [names.get(token, token) for token in tokens]


def phase(purpose):
    # As in the Daemon's interim tests, start a mapped tool without permitting any network access.
    return "web_fetch", {"url": "invalid", "purpose": purpose}


def ticket_service(stack, api, base, key, record, purposes):
    """Keep each read in flight until its transient purpose reaches the subscriber."""
    token = secrets.token_hex(32)
    answers = {"/count": 8 + 4, "/divide": (8 + 4) // 3}
    phases = {path: threading.Event() for path in answers}
    updates = {digest(text): phases[path] for path, text in zip(answers, purposes, strict=True)}

    def observe(channel, kind, **fields):
        event = record(channel, kind, **fields)
        if kind == "activity_status" and fields["text_sha256"] in updates:
            updates[fields["text_sha256"]].set()
        return event

    class Tickets(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            if self.path not in answers or self.headers.get("X-Ticket-Key") != token:
                self.send_error(403)
                return
            if not phases[self.path].wait(timeout=3):
                record("process", "wait_timeout", scope="activity_status")
            record("effects", "ticket_read", path=self.path)
            body = str(answers[self.path]).encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/plain")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    server = HTTPServer(("127.0.0.1", 0), Tickets)
    stack.callback(lambda: record("cleanup", "tickets", verified=server.stopped))
    stack.enter_context(serving(server))
    origin = f"http://127.0.0.1:{server.server_port}"
    credential = {"kind": "api_token", "name": "Tickets", "allowedHosts": [origin],
                  "fields": [{"name": "token", "value": token}]}
    with api.post(base + "/settings/credential-vault", credential, key) as response:
        handle = json.load(response)["handle"]
    requests = [{"method": "GET", "url": origin + path, "credentials": [handle], "purpose": text,
                 "headers": {"X-Ticket-Key": "{{secret:" + handle + ".token}}"}}
                for path, text in zip(answers, purposes, strict=True)]
    return requests, observe


def script(packet, tickets):
    replies = packet.script["provider_replies"]
    if packet.pins["id"] == MISSING:
        yield None, [("ask_question", {"questions": [{"id": "title", "kind": "text", "prompt": replies[0]}]})]
        yield replies[1], [phase("Preparing heading"), phase("Checking title")]
        yield None, []  # End the segment with the staged question and no additional text.
    if packet.pins["id"] == STAGES:
        for request in tickets:
            yield None, [("http_request", request)]
        component = {"id": "root", "component": "Text", "properties": {"text": replies[2]}}
        yield None, [("show_card", {"summary": "Tickets", "components": [component], "data": {}})]
        yield None, []
        return
    if packet.pins["id"] == INTERIM:
        yield replies[0], [phase("Adding seats"), phase("Checking capacity")]
    yield replies[-1], []


def execute(packet, daemon, record, trial):
    api = memory_fixture()
    branch = packet.script["conditional_replies"]
    results = set()
    replayed = threading.Event() if packet.pins["id"] == INTERIM else None

    def respond(request, kind):
        messages = request["messages"]
        index = api.active_user(messages)
        user = api.text(messages[index].get("content")) if index >= 0 else None
        visible = bool(branch and branch[0]["text"].casefold() in json.dumps(request).casefold())
        record("process", "request", role=kind, user_sha256=digest(user), messages_sha256=digest(messages),
               tools_sha256=digest(request["tools"]), title_visible=visible)
        if kind != "main":
            return {"content": "No additional observations."}, "stop"
        for message in messages[index + 1:]:
            if message["role"] == "tool" and message["tool_call_id"] not in results:
                results.add(message["tool_call_id"])
                record("process", "tool_result", call_id=message["tool_call_id"],
                       result_sha256=digest(message["content"]))
        step, (text, tools) = next(steps, (-1, (None, [])))
        if branch and text == packet.script["provider_replies"][-1] and not visible:
            return {}, "stop"
        # Hold the final step until the original request has been replayed while still running.
        if replayed and step == 1 and not replayed.wait(timeout=5):
            return {}, "stop"
        delta = {"content": text} if text else {}
        for i, (name, arguments) in enumerate(tools):
            call_id = f"call_{step}_{i}"
            record("process", "tool_call", call_id=call_id, name=name, arguments_sha256=digest(arguments))
            delta.setdefault("tool_calls", []).append({"index": i, "type": "function", "id": call_id,
                                                      "function": {"name": name, "arguments": json.dumps(arguments)}})
        return delta, "tool_calls" if tools else "stop"

    def useful(message):
        # A case-specific result marker, even when only the static card contains it.
        markers = set(message["facts"]).union(*(card["facts"] for card in message["cards"]))
        expected = {DIRECT: {"120"}, STAGES: {"4", "12"}}.get(packet.pins["id"], {"12"})
        if packet.pins["id"] == INTERIM:
            return bool(markers & {"4", "14"})
        return expected <= markers

    provider = ProviderTiming(record)
    trial["counts"] = {"submitted": 0, "committed": 0}
    stages = packet.pins["id"] == STAGES
    with ExitStack() as stack:
        api, base, key, _ = stack.enter_context(session(daemon, record, respond, observe_request=provider,
                                                       observe_stream=provider, vault=stages))
        tickets, observe = [], record
        if stages:
            tickets, observe = ticket_service(stack, api, base, key, record, packet.script["provider_replies"][:2])
        steps = enumerate(script(packet, tickets))

        bot = create_bot(packet, api, base, key)
        conversation = Conversation(api, base, key, bot, observe, facts=facts, useful=useful)
        turn = conversation.send(packet.bot_input()["text"], on_replay=replayed.set if replayed else None)
        trial["counts"].update(submitted=1, committed=len(turn.commits))
        if branch:
            if not turn.pending("title"):
                return
            trial["task_state"] = "waiting_for_answer"
            record("process", "waiting_for_answer", bot=bot, card=turn.pending("title"))
            turn = conversation.answer(turn, "title", branch[0]["text"])
            trial["counts"]["submitted"] += 1
            trial["counts"]["committed"] += len(turn.commits)
        if turn.settled and not turn.after["pending"]:
            trial["task_state"] = "completed"
            provider.settled(turn.after)


def checks(packet, trial, events):
    outcome = OUTCOME[packet.pins["id"]]
    prompt = digest(packet.bot_input()["text"])
    requests = [e for e in events if e["kind"] == "request" and e["role"] == "main"]
    if requests:
        yield finding(REQUEST, requests[0]["user_sha256"] == prompt, requests[:1], requests[0]["user_sha256"],
                      "Compare active user text with the visible request")
    windows = list(turns(events))
    missing = packet.pins["id"] == MISSING
    if missing:
        answers = [e for e in events if e["kind"] == "submit" and e.get("card")]
        disclosed = [e for e in events if e["kind"] == "request" and e["title_visible"]]
        if disclosed:
            early = not answers or disclosed[0]["seq"] < answers[0]["seq"]
            if early or (windows and windows[0].terminal):
                released = not early and answers[0]["card"] == windows[0].pending("title")
                yield finding(DISCLOSURE, released, disclosed + answers, disclosed[0]["seq"],
                              "Compare the first title-bearing request with delivery of the scripted answer")
    history = [e for e in events if e["kind"] == "snapshot"]
    if history:
        ids = [m["id"] for m in history[-1]["messages"]]
        clean = (not any(e["other"] for e in history) and len(ids) == len(set(ids))
                 and all(m["role"] in ("user", "assistant") for e in history for m in e["messages"])
                 and all(sum(m["role"] == "user" for m in t.messages) <= int(t.expects_user_message) for t in windows))
        if not clean or (windows and history[-1] == windows[-1].after):
            yield finding(DUPLICATE, clean, history, ids, "Check durable entries independently of transient activity")
    if packet.pins["id"] in (MISSING, STAGES, INTERIM):
        calls = [e for e in events if e["kind"] == "tool_call"]
        results = [e for e in events if e["kind"] == "tool_result"]
        if calls and results and len(calls) == len(results):
            ids = {c["call_id"]: c["seq"] for c in calls}
            paired = (len(ids) == len(calls) and ids.keys() == {e["call_id"] for e in results}
                      and all(ids[e["call_id"]] < e["seq"] for e in results))
            yield finding(TOOL_RESULTS, paired, calls + results, sorted(ids),
                          "Match each call ID to a subsequent tool result at the Provider")
    if len(windows) != (2 if missing else 1) or not all(t.terminal for t in windows):
        return
    commits = [c for t in windows for c in t.commits]
    matched = (windows[0].submission["text_sha256"] == prompt and all(t.settled for t in windows)
               and len({t.terminal["turnId"] for t in windows}) == len(windows)
               and len({t.submission["request_id"] for t in windows}) == len(windows)
               and all(a.after["bot"] == b.before["bot"] and a.after["messages"] == b.before["messages"]
                       for a, b in zip(windows, windows[1:])))
    lifecycle = [e for e in events if e["kind"] in ("snapshot", "submit", "work", "receipt", "committed")]
    yield finding(SETTLEMENT, bool(matched), lifecycle, [e["message"]["id"] for e in commits],
                  "Match terminal commits to settled history for each turn")
    final = windows[-1].terminal["message"]
    if missing:
        first, second = windows
        card = first.pending("title")
        valid = (second.answered(card, "title", packet.script["conditional_replies"][0]["text"])
                 and {"project_title", "12"} <= set(final["facts"]))
        evidence = history + commits + [second.submission] if second.expects_user_message else lifecycle
        yield finding(outcome, valid, evidence, final["facts"],
                      "Bind the answer to the committed question before checking the heading")
    elif packet.pins["id"] in (FULL, DEFAULT):
        valid = ("12" in final["facts"] and ("project_title" in final["facts"]) == (packet.pins["id"] == FULL)
                 and not any(card["kind"] == "question" for c in commits for card in c["message"]["cards"]))
        yield finding(outcome, valid, commits, final["facts"],
                      "Check the count and title treatment without imposing heading order")
    elif packet.pins["id"] == STAGES:
        updates = [e for e in events if e["kind"] == "activity_status" and e["text_sha256"] != digest(None)
                   and e["turnId"] == commits[-1]["turnId"] and e["seq"] < commits[-1]["seq"]]
        summary = set(final["facts"]).union(*(c["facts"] for c in final["cards"] if c["kind"] == "bot_card"))
        if updates:
            valid = len({e["text_sha256"] for e in updates}) >= 2 and {"4", "12"} <= summary
            yield finding(outcome, valid, updates + commits, sorted(summary),
                          "Read the summary from the text or the read-only card, independently of live phases")
    elif packet.pins["id"] == INTERIM:
        interim = [e for e in commits if e["interim"] and "4" in e["message"]["facts"]]
        valid = any(e.get("segment") is not None and e["cursor"] < commits[-1]["cursor"] for e in interim)
        yield finding(outcome, valid and "14" in final["facts"], commits, final["facts"],
                      "Check the shortfall in an earlier durable segment and the new capacity at settlement")
        receipts = [e for e in events if e["kind"] == "receipt"]
        gaps = [e for e in history if e["phase"] == "gap"]
        subscriptions = [e for e in events if e["kind"] == "subscribe"]
        if receipts and gaps and gaps[0]["messages"] and len(subscriptions) > 1:
            receipt = receipts[0]
            user_id = receipt["message"]["id"]
            resumed = (len(receipts) == 1 and windows[0].settled and subscriptions[1]["after"] == commits[0]["cursor"]
                       and gaps[0]["messages"][0]["work"] == {"messageId": user_id, "status": "running"}
                       and commits[0]["seq"] < receipt["seq"] < subscriptions[1]["seq"] < commits[-1]["seq"])
            yield finding(RECONNECT, resumed, lifecycle + subscriptions, user_id,
                          "Reconcile the repeated receipt with running work and the resumed durable cursor")
    else:
        yield finding(outcome, len(commits) == 1 and not final["cards"] and "120" in final["facts"],
                      commits, final["facts"], "Look for the result without matching the reply wording")
