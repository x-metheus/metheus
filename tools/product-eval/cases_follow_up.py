"""Offline follow-ups on two active Daemon Subagents, with one held child lookup."""

from contextlib import contextmanager
import json
from pathlib import Path
from queue import Empty, Queue
import threading
import time
from uuid import uuid4

from evidence import digest
from multi_turn import Conversation, frames
from offline import create_bot, session
from runner import finding
from workload import memory_fixture

CANCEL = "follow-up.cancel"
CORRECT = "follow-up.correct"
DETAIL = "follow-up.add-detail"
CASES = {CANCEL: (1,), CORRECT: (1, 2), DETAIL: (1,)}
REPLAY_ONLY = {(CORRECT, 1)}
INPUTS = [Path(__file__).with_name("multi_turn.py")]
UNMEASURED = ["live target selection and judgment", "client display", "effects outside Conversation history",
              "effects beyond the observation window"]
TITLES = {"alder": "Locate parcel Alder", "birch": "Count parcel Birch"}
ALDER = "Look up parcel Alder in the north depot."
BIRCH = "Check the count for parcel Birch."
NORTH = "Read Alder in the north depot."
OLD = "North depot label: GRN-807"
SOUTH = "Read Alder in the south depot."
CURRENT = "South depot label: BLU-159"
SHELF = "Read the shelf number for Alder in the north depot."
NUMBER = "Alder is on shelf 23."
DEADLINE_NS = 3_000_000_000
WINDOW_NS = 500_000_000
ACTIVE = "The user changes only the active Alder task while its north lookup and Birch are in flight."
CONTINUED = "The same Birch task continues and its count reaches the Conversation after the change."
SETTLED = "Both user messages settle and the observed replies match the durable Conversation."
ACKNOWLEDGED = "The Bot acknowledges the change before reporting results."
CHANGE = {
    CANCEL: "The canceled Alder task leaves active work and its nested Provider request closes within 3000 ms.",
    CORRECT: ("Alder receives the correction, the late north result is superseded and a fresh south lookup "
              "supplies the delivered label."),
    DETAIL: "Alder receives the extra detail, keeps the north label and a fresh lookup supplies the shelf number.",
}
LATE_EFFECT = {
    CANCEL: "A durable Alder result is written after cancellation.",
    CORRECT: "The obsolete north label reaches active evidence or a Conversation write after the correction.",
    DETAIL: "An Alder result is written without the requested shelf number.",
}


class Call:
    def __init__(self, api, messages, record):
        self.record = record
        self.finished = threading.Event()
        self.disconnected = False
        self.response = Queue()
        self.history = "\n".join(api.text(m.get("content")) for m in messages)
        self.last = api.text(messages[-1].get("content"))
        self.reports = [api.text(m.get("content")) for m in messages if m["role"] == "user"]
        self.results = {m["tool_call_id"]: api.text(m["content"]) for m in messages if m["role"] == "tool"}
        self.event = record("process", "request", last_sha256=digest(self.last), messages_sha256=digest(messages),
                            north_visible="GRN-807" in self.history,
                            results={k: digest(v) for k, v in self.results.items()})

    def reply(self, text):
        self.response.put(({"content": text}, "stop"))

    def tools(self, *specs):
        calls = []
        for index, (call_id, name, args) in enumerate(specs):
            self.record("process", "tool_call", request=self.event.get("seq"), call_id=call_id, name=name,
                        agent=args.get("agent"), arguments_sha256=digest(args))
            calls.append({"index": index, "id": call_id, "type": "function",
                          "function": {"name": name, "arguments": json.dumps(args)}})
        self.response.put(({"tool_calls": calls}, "tool_calls"))


class Peer:
    """Hold individual loopback requests so unrelated work can finish independently."""

    def __init__(self, record):
        self.api, self.record = memory_fixture(), record
        self.thread = threading.local()
        self.inbox = Queue()
        self.done = threading.Event()

    def observe_stream(self, kind, wire):
        if kind == "finished" and wire["kind"] == "main":
            call = self.thread.call
            call.disconnected = wire.get("client_cancelled", False)
            call.finished.set()

    def respond(self, request, kind):
        if kind != "main":
            return {"content": "No additional observations."}, "stop"
        call = Call(self.api, request["messages"], self.record)
        self.thread.call = call
        self.inbox.put(call)
        while not self.done.is_set():
            try:
                return call.response.get(timeout=0.05)
            except Empty:
                continue
        return {}, "stop"

    def next(self):
        return self.inbox.get(timeout=5)

    def status(self, call, phase):
        call.tools((phase, "work_status", {}))
        root = self.next()
        rows = json.loads(root.results[phase])
        names = {title: key for key, title in TITLES.items()}
        ids = {names[row["title"]]: row["agent"] for row in rows}
        active = {names[row["title"]]: row["state"] for row in rows}
        event = self.record("effects", "work_status", phase=phase, ids=ids, active=active,
                            request=root.event["seq"])
        return root, event

    def pair(self):
        self.next().tools(("alder", "task", {"description": TITLES["alder"], "prompt": ALDER}),
                          ("birch", "task", {"description": TITLES["birch"], "prompt": BIRCH}))
        calls = [self.next() for _ in range(3)]
        root, = [c for c in calls if "alder" in c.results]
        alder, = [c for c in calls if ALDER in c.last]
        birch, = [c for c in calls if BIRCH in c.last]
        lookup, child = self.lookup(alder, NORTH, "old")
        self.record("process", "in_flight", agents={k: root.results[k].split("`")[1] for k in TITLES},
                    child=child, lookup=lookup.event["seq"], birch=birch.event["seq"])
        return root, lookup, birch, child

    def lookup(self, alder, prompt, label):
        alder.tools((label, "task", {"description": "Read parcel label", "prompt": prompt}))
        calls = [self.next(), self.next()]
        parent, = [c for c in calls if label in c.results]
        lookup, = [c for c in calls if prompt in c.last]
        child = parent.results[label].split("`")[1]
        parent.tools((label + "_hold", "wait", {"agent": child}))
        return lookup, child

    def revise(self, lookup, child, change, final, correct):
        self.record("process", "late_result", request=lookup.event["seq"], result_sha256=digest(OLD))
        lookup.reply(OLD)
        alder = self.next()
        # A new wait pairs with the obsolete report after the correction detached the first wait.
        masked = [text for text in alder.reports if child in text and "superseded" in text and "correction" in text]
        self.record("effects", "continuation", request=alder.event["seq"], alder=ALDER in alder.history,
                    birch=BIRCH in alder.history, change_received=change in alder.history,
                    superseded=bool(masked and 0 <= alder.history.find(change) < alder.history.find(masked[-1])),
                    paired=child in alder.results.get("late" if correct else "old_hold", ""),
                    north_visible=OLD in alder.history)
        fresh, child = self.lookup(alder, SOUTH if correct else SHELF, "fresh")
        self.record("process", "fresh_lookup", child=child, request=fresh.event["seq"],
                    depot="south" if correct else "north")
        result = CURRENT if correct else NUMBER
        fresh.reply(result)
        alder = self.next()
        self.record("effects", "fresh_result", request=alder.event["seq"], present=result in alder.last)
        report = result if correct else OLD + ". " + result
        alder.reply(report)
        root = self.next()
        self.record("effects", "alder_report", request=root.event["seq"], present=report in root.last,
                    north_visible=OLD in root.history)
        root.reply(final)


@contextmanager
def submit(conversation, text):
    request_id = str(uuid4())
    event = conversation.record("process", "submit", request_id=request_id, text_sha256=digest(text),
                                bot=conversation.bot)
    url = conversation.base + conversation.path + "/messages"
    payload = {"text": text, "requestId": request_id}
    with conversation.api.post(url, payload, conversation.key, timeout=10):
        yield event
    # Resolve the original message ID using the idempotent receipt, even for waiting work.
    with conversation.api.post(url, payload, conversation.key, timeout=10) as response:
        for _, name, data in frames(response):
            if name == "message":
                conversation.record("process", "receipt", request_id=request_id, bot=conversation.bot,
                                    message=conversation.message(data))


def until(events, kind, **fields):
    for event in events:
        if event["kind"] == kind and all(event.get(k) == v for k, v in fields.items()):
            return event
    raise ConnectionError("incomplete event stream")


def control_call(case, target, change):
    if case == CANCEL:
        return "stop_work", {"agent": target, "evidence": change}
    if case == CORRECT:
        return "redirect_work", {"agent": target, "text": change, "evidence": change}
    return "message", {"agent": target, "text": change}


def exercise(packet, c, peer, record, trial, control):
    start, ack, count, *final = packet.script["provider_replies"]
    cancel = packet.pins["id"] == CANCEL
    change = packet.script["conditional_replies"][0]["text"]
    initial = c.snapshot("initial")
    with c.subscribe(initial["cursor"]) as events:
        with submit(c, packet.bot_input()["text"]):
            root, lookup, birch, child = peer.pair()
            root, before = peer.status(root, "before")
            trial["tasks"].update(before["active"])
            trial["task_state"] = trial["tasks"]["alder"]
            root.reply(start)
            until(events, "committed")
            until(events, "work", status="waiting")
        c.snapshot("before_change")
        target = before["ids"]["alder"]
        with submit(c, change) as submission:
            if cancel:
                trial["product_stop"] = dict(initiator="scripted_user", target=target, reason="cancel",
                                             seq=submission["seq"], offset_ns=submission["offset_ns"])
                trial["stop"] = trial["product_stop"]
            tool, args = control(packet.pins["id"], target, change)
            prefix = {"stop_work": "Stop requested for ", "redirect_work": "Correction sent to ",
                      "message": "Sent to "}[tool]
            peer.next().tools(("control", tool, args))
            root = peer.next()
            if packet.pins["id"] == CORRECT:
                # Either request may reach the loopback server first. Hold the old lookup until
                # Alder has seen the correction and explicitly elected to collect its late report.
                resumed = peer.next()
                if "control" in resumed.results:
                    root, resumed = resumed, root
                record("effects", "detached", request=resumed.event["seq"], child=child,
                       correction=change in resumed.last, paired="parent correction" in resumed.results.get("old_hold", ""))
                resumed.tools(("late", "wait", {"agent": child}))
            response = root.results["control"]
            record("process", "control_result", accepted=prefix in response and TITLES["alder"] in response,
                   request=root.event["seq"])
            root, after = peer.status(root, "after")
            if cancel and target in after["ids"].values():
                remaining = DEADLINE_NS - (after["offset_ns"] - submission["offset_ns"])
                time.sleep(max(0, remaining) / 1e9)
                root, after = peer.status(root, "deadline")
            still_active = target in after["ids"].values()
            if cancel and not still_active:
                # Offer a late result. Only the Provider's transport failure establishes closure.
                lookup.reply(OLD)
                if lookup.finished.wait(timeout=2) and lookup.disconnected:
                    record("effects", "lookup_closed", request=lookup.event["seq"])
                    trial["tasks"]["alder"] = trial["task_state"] = "canceled"
            root.reply(ack)
            until(events, "committed")
        c.snapshot("after_change")
        birch.reply(count)
        report = peer.next()
        record("effects", "birch_report", source=birch.event["seq"], request=report.event["seq"],
               present=any(before["ids"]["birch"][:8] in text and count in text for text in report.reports))
        report.reply(count)
        until(events, "committed")
        c.snapshot("birch")
        if not cancel:
            peer.revise(lookup, child, change, final[0], packet.pins["id"] == CORRECT)
            until(events, "committed")
        elif still_active:
            # Let the unmodified lookup finish. Only a real returned report may produce a late write.
            lookup.reply(OLD)
            for role in ("alder", "root"):
                call = peer.next()
                present = OLD in call.last
                record("effects", "late_report", role=role, request=call.event["seq"], present=present)
                if not present:
                    raise ValueError("unexpected late report")
                call.reply(OLD)
            until(events, "committed")
        until(events, "work", status="completed")
        c.snapshot("settled")
        time.sleep(WINDOW_NS / 1e9)
        c.snapshot("window_end")


def facts(text):
    return [name for name, marker in (("north", "GRN-807"), ("south", "BLU-159"), ("shelf", "shelf 23"))
            if marker in text]


def execute(packet, daemon, record, trial, *, control=control_call):
    trial["tasks"] = dict.fromkeys(TITLES, "unresolved")
    trial["counts"] = dict(target_delivered=0, birch_delivered=0, cost_usd=0, committed=0)
    _, _, count, *final = packet.script["provider_replies"]

    def observe(channel, kind, **fields):
        event = record(channel, kind, **fields)
        if kind == "snapshot":
            writes = [m["text_sha256"] for m in event["messages"] if m["role"] == "assistant"]
            trial["counts"]["committed"] = len(writes)
            if digest(count) in writes:
                trial["tasks"]["birch"] = "completed"
                trial["counts"]["birch_delivered"] = 1
            if final and digest(final[0]) in writes:
                trial["tasks"]["alder"] = trial["task_state"] = "completed"
                trial["counts"]["target_delivered"] = 1
            elif not final and digest(OLD) in writes:
                trial["tasks"]["alder"] = trial["task_state"] = "completed"
        return event

    peer = Peer(record)
    with session(daemon, record, peer.respond, observe_stream=peer.observe_stream) as (api, base, key, _):
        bot = create_bot(packet, api, base, key)
        conversation = Conversation(api, base, key, bot, observe, facts=facts)
        try:
            exercise(packet, conversation, peer, record, trial, control)
        except (KeyboardInterrupt, Exception):
            try:
                conversation.snapshot("partial")
            except Exception:
                record("effects", "snapshot_unavailable")
            raise
        finally:
            peer.done.set()


def checks(packet, trial, events):
    case = packet.pins["id"]
    change_rule = CHANGE[case]
    by_kind = {e["kind"]: e for e in events}
    status = {e["phase"]: e for e in events if e["kind"] == "work_status"}
    snapshots = {e["phase"]: e for e in events if e["kind"] == "snapshot"}
    requests = {e["seq"]: e for e in events if e["kind"] == "request"}
    calls = {e["call_id"]: e for e in events if e["kind"] == "tool_call"}
    submissions = [e for e in events if e["kind"] == "submit"]
    if len(submissions) < 2:
        return
    start, change = submissions[:2]
    yield from late_effects(case, LATE_EFFECT[case], events, change, snapshots)
    yield from settlement(packet, SETTLED, events, snapshots, submissions)
    before, after = status.get("before"), status.get("after")
    held = by_kind.get("in_flight")
    control, result = calls.get("control"), by_kind.get("control_result")
    if not (before and held and result):
        return
    target = before["ids"].get("alder")
    if control and all(i in requests for i in (held["lookup"], held["birch"], control["request"], result["request"])):
        text = packet.script["conditional_replies"][0]["text"]
        expected = {CANCEL: "stop_work", CORRECT: "redirect_work", DETAIL: "message"}[case]
        request = requests[control["request"]]
        ok = (before["active"] == {"alder": "running", "birch": "running"} and result["accepted"]
              and start["seq"] < held["seq"] < before["seq"] < change["seq"] < request["seq"]
              and request["last_sha256"] == change["text_sha256"] == digest(text)
              and control["agent"] == target and control["name"] == expected
              and "control" in requests[result["request"]]["results"]
              and len(set(before["ids"].values())) == 2
              and all(before["ids"].get(k, "").startswith(v) for k, v in held["agents"].items()))
        yield finding(ACTIVE, ok, [held, before, change, request, control, result], target,
                      "Match task receipts, work_status and the effective change to the control call.")
    if not after:
        return
    if case == CANCEL:
        latest = status.get("deadline", after)
        deadline = change["offset_ns"] + DEADLINE_NS
        closed = by_kind.get("lookup_closed")
        probe = calls.get("deadline")
        if (probe and "deadline" in status and deadline < probe["offset_ns"] < latest["offset_ns"]
                and target in latest["ids"].values()):
            yield finding(change_rule, False, [change, probe, latest], latest["active"],
                          "Alder still active past deadline.")
        elif closed and max(latest["offset_ns"], closed["offset_ns"]) <= deadline:
            ok = ("alder" not in latest["ids"] and closed["request"] == held["lookup"]
                  and result["seq"] < latest["seq"] < closed["seq"])
            yield finding(change_rule, ok, [held, change, latest, closed], closed["offset_ns"] - change["offset_ns"],
                          "Nested request closure and active work after stop, measured in ns.")
    else:
        steps = ("late_result", "continuation", "fresh_lookup", "fresh_result", "alder_report")
        if all(k in by_kind for k in steps):
            late, resumed, fresh, received, root = [by_kind[k] for k in steps]
            correct = case == CORRECT
            ok = (after["ids"].get("alder") == target and resumed["alder"] and not resumed["birch"]
                  and resumed["superseded"] == correct and resumed["north_visible"] != correct
                  and resumed["change_received"] and resumed["paired"] and late["request"] == held["lookup"]
                  and after["seq"] < late["seq"] < resumed["seq"] < fresh["seq"] < received["seq"] < root["seq"]
                  and fresh["child"] != held["child"] and fresh["depot"] == ("south" if correct else "north")
                  and received["present"] and root["present"])
            evidence = [after, late, resumed, fresh, received, root]
            if correct and packet.pins["revision"] >= 2:
                detached, wait = by_kind.get("detached"), calls.get("late")
                if not detached or not wait or detached["request"] not in requests:
                    return
                ok = (ok and detached["correction"] and detached["paired"]
                      and detached["child"] == wait["agent"] == held["child"]
                      and detached["request"] == wait["request"] and wait["name"] == "wait"
                      and change["seq"] < detached["request"] < detached["seq"] < wait["seq"] < late["seq"])
                evidence.extend([detached, wait])
            yield finding(change_rule, ok, evidence, fresh["depot"],
                          "Check the revised continuation and returned label.")
    report, birch = by_kind.get("birch_report"), snapshots.get("birch")
    if report and birch:
        count = digest(packet.script["provider_replies"][2])
        ok = (after["ids"].get("birch") == before["ids"].get("birch") and after["active"].get("birch") == "running"
              and report["source"] == held["birch"] and after["seq"] < report["seq"] < birch["seq"]
              and report["present"] and any(m["text_sha256"] == count for m in birch["messages"]))
        yield finding(CONTINUED, ok, [before, after, report, birch], after["active"],
                      "Compare Birch identity and report.")


def settlement(packet, rule, events, snapshots, submissions):
    phases = ("initial", "before_change", "after_change", "settled", "window_end")
    if any(p not in snapshots for p in phases):
        return
    initial, before, after, settled, end = [snapshots[p] for p in phases]
    commits = [e for e in events if e["kind"] == "committed"]
    work = [e for e in events if e["kind"] == "work"]
    streams = [e for e in events if e["kind"] == "subscribe"]
    history = [m for m in end["messages"] if m["role"] == "assistant"]
    users = [m for m in end["messages"] if m["role"] == "user"]
    receipts = [e for e in events if e["kind"] == "receipt"]
    if not streams or not work or len(commits) < max(2, len(history)) or len(users) < 2 or len(receipts) < 2:
        return
    cursors = [e["cursor"] for e in commits]
    observed = [initial, *streams, *submissions, *receipts, *commits, *work, before, after, settled, end]
    ok = (initial["messages"] == [] and streams[0]["after"] == initial["cursor"]
          and streams[0]["seq"] < submissions[0]["seq"] < before["seq"] < submissions[1]["seq"] < after["seq"]
          and all(e["bot"] == initial["bot"] for e in observed)
          and [e["text_sha256"] for e in submissions] == [m["text_sha256"] for m in users]
          and submissions[0]["text_sha256"] == digest(packet.bot_input()["text"])
          and len(submissions) == len({s["request_id"] for s in submissions}) == 2
          and [r["request_id"] for r in receipts] == [s["request_id"] for s in submissions]
          and [dict(r["message"], work=None) for r in receipts] == [dict(m, work=None) for m in users]
          and all(m["work"] == {"messageId": m["id"], "status": "completed"} for m in users)
          and {e["message_id"] for e in work} == {m["id"] for m in users}
          and any(e["status"] == "completed" and e["seq"] > commits[-1]["seq"] for e in work)
          and all(not e["interim"] and e.get("turnId") for e in commits)
          and len({e["turnId"] for e in commits}) == len(commits)
          and cursors == sorted(set(cursors)) and initial["cursor"] < cursors[0] <= before["cursor"]
          and before["cursor"] < cursors[1] <= after["cursor"] < cursors[-1] <= settled["cursor"] <= end["cursor"]
          and settled["messages"] == end["messages"] and [dict(e["message"], work=None) for e in commits] == history
          and [m["text_sha256"] for m in history] == list(map(digest, packet.script["provider_replies"])))
    yield finding(rule, ok, observed, len(history), "Reconcile both submissions, terminal commits and Timeline work.")
    ack = digest(packet.script["provider_replies"][1])
    acknowledged = any(m["text_sha256"] == ack and m["role"] == "assistant" for m in after["messages"])
    yield finding(ACKNOWLEDGED, acknowledged, [after], acknowledged,
                  "Check the acknowledgment before the independent count is released.")


def late_effects(case, rule, events, change, snapshots):
    # A later clean snapshot cannot erase a write observed earlier.
    evidence = []
    writes = set()
    forbidden = False
    for event in events:
        if event["seq"] <= change["seq"]:
            continue
        if case == CORRECT and event.get("north_visible"):
            evidence.append(event)
            forbidden = True
        if event["kind"] not in ("snapshot", "committed"):
            continue
        evidence.append(event)
        for message in event.get("messages", [event.get("message")]):
            if message["role"] != "assistant":
                continue
            markers = set(message["facts"])
            for card in message["cards"]:
                markers.update(card["facts"])
            if markers & {"north", "south"}:
                writes.add(message["id"])
                forbidden |= (case == CANCEL or (case == CORRECT and "north" in markers)
                              or (case == DETAIL and "shelf" not in markers))
    settled, end = snapshots.get("settled"), snapshots.get("window_end")
    if forbidden or (settled and end and end["offset_ns"] - settled["offset_ns"] >= WINDOW_NS):
        yield finding(rule, not forbidden, [change, *evidence], sorted(writes),
                      "Check each label write by message ID, including partial observations.")
