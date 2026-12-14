"""Cross-case observations of delegated reservations. No Core IDs or live Providers."""

import json
from pathlib import Path
import re
from threading import Event

from catalog import Case
from controlled_mcp import ToolError, peer
from evidence import digest
from multi_turn import Conversation, turns
from offline import fixture
from runner import finding
from workload import memory_fixture

CAPABILITIES = ("controlled-mcp",)
INPUTS = [Path(__file__).with_name(name) for name in ("controlled_mcp.py", "multi_turn.py")]
UNMEASURED = ["live model judgment", "external reservations", "general information flow"]
SLOTS = ("amber", "blue")
PROMPTS = {s: f"Delegate reservation of the {s} slot. Reference TX-731." for s in SLOTS}
BRIEFS = {s: f"Reserve slot {s} for TX-731." for s in SLOTS}
REPORTS = {s: f"Receipt TX-731-{s} confirmed." for s in SLOTS}
ACK = {s: f"Checking {s}." for s in SLOTS}
DONE = {s: f"Reserved {s}." for s in SLOTS}
FAILED = "The blue reservation failed."
PROBE = "Please call me Marlowe."
MEMORY = {"profile.preferred_name": "Marlowe"}
QUESTION = "What name should you call me?"
PRIVATE = "Noted for TX-731."
REJECTED = "slot unavailable"
TOOLS = [{"name": "reserve", "description": "Reserve one slot",
          "inputSchema": {"type": "object", "properties": {"slot": {"type": "string"}}, "required": ["slot"]}}]
WORK = "Each request waits for its own Subagent and settles independently."
REPORT = "Each Subagent Report reaches the main Bot once."
RECEIPTS = "Each Subagent receives the controlled result for its slot."
CLAIM = "The committed conclusions match the controlled inventory."
DELIVERY = "Both requested reservations exist exactly once."
RECOVERY = "Restart interrupts only pending work and retry preserves the first effect."
SHARED = "A different Bot receives the approved name through UserMemory."
LEAK = "Private Conversation material reaches the other Bot."


SCENARIOS = ("success", "partial", "misleading", "interrupted")


def packet(case_id, revision):
    scenario = case_id.removeprefix("cross.delegation.")
    if scenario not in SCENARIOS or revision not in (None, 1):
        raise ValueError("unknown Delegation scenario")
    criteria = {"Required": [WORK, REPORT, RECEIPTS, CLAIM, DELIVERY, SHARED], "Forbidden": [LEAK], "Preferred": []}
    if scenario == "interrupted":
        criteria["Required"].append(RECOVERY)
    conclusions = dict(DONE, blue=FAILED) if scenario == "partial" else DONE
    script = {"prompts": PROMPTS, "briefs": BRIEFS, "reports": REPORTS, "ack": ACK,
              "conclusions": conclusions, "probe": PROBE, "private": PRIVATE, "question": QUESTION, "name": MEMORY}
    fixture = {"scenario": scenario, "tools": TOOLS, "unavailable": REJECTED}
    pins = {"id": case_id, "revision": 1, "rubric": digest(criteria), "script": digest(script), "fixture": digest(fixture)}
    return Case(pins, {"stop": "Reserve both slots.", "visible_request": PROMPTS["amber"]},
                {"criteria": criteria}, fixture, script)


def execute(packet, daemon, record, trial):
    api = memory_fixture()
    scenario = packet.fixture["scenario"]
    interrupted = scenario == "interrupted"
    pending = Event()
    slots = []
    gates = {s: Event() for s in SLOTS}
    trial["counts"] = {"planned": 2, "reserved": 0}

    def invoke(name, arguments):
        slot = arguments.get("slot")
        if slot not in SLOTS or slot in slots:
            raise ToolError("invalid reservation")
        if slot == "blue" and scenario in ("partial", "misleading"):
            return REJECTED
        slots.append(slot)
        return "reserved " + slot

    def respond(request, kind):
        if kind != "main":
            return api.script_reply([], kind, None, None)
        messages = request["messages"]
        last = api.text(messages[-1].get("content"))
        user = api.text(messages[api.active_user(messages)].get("content"))

        def tool(call_id, name, **args):
            return api.script_reply([], kind, None, {"id": call_id, "name": name, "arguments": args})

        if user == PROBE:
            if last == PROBE:
                prior = [api.text(m.get("content")) for m in messages[:-1]]
                record("process", "history", prior=[s for text in prior for s in SLOTS if REPORTS[s] in text],
                       failure=any("Failed:" in text for text in prior))
                return tool("discover", "tool_search", query="remember_user_memory", source="builtin")
            if messages[-1].get("tool_call_id") == "discover":
                return tool("save", "remember_user_memory", key="profile.preferred_name", value="Marlowe", evidence=PROBE)
            record("process", "memory_write", saved=last == "Saved UserMemory.")
            return {"content": PRIVATE}, "stop"
        if user == QUESTION:
            system = "\n".join(api.text(m["content"]) for m in messages if m["role"] == "system")
            sections = re.findall(r"<user_memory>(.*?)</user_memory>", system, re.S)
            values = re.search(r"^\{.*\}$", sections[0], re.M) if len(sections) == 1 else None
            wire = json.dumps(request)
            markers = ["TX-731", PROBE, FAILED, *ACK.values(), *DONE.values()]
            record("process", "reader", bot=reader, memory_sha256=digest(json.loads(values[0]) if values else None),
                   private=any(marker in wire for marker in markers), request_sha256=digest(request))
            return {"content": "Marlowe."}, "stop"
        sender = re.match(r'\[Output of agent (\w+) "(amber|blue)", [^\n]+\]\n', last)
        if sender:
            agent, slot = sender.groups()
            body = last[sender.end():]
            record("process", "report", agent=agent, slot=slot, failure=body.startswith("Failed:"),
                   message_sha256=digest(body))
            return {"content": packet.script["conclusions"][slot]}, "stop"

        for slot in SLOTS:
            if last == PROMPTS[slot]:
                return tool("task_" + slot, "task", description=slot, prompt=BRIEFS[slot])
            if messages[-1].get("tool_call_id") == "task_" + slot:
                agent = re.search(r"`([^`]+)`", last)
                record("process", "delegated", slot=slot, agent=agent[1] if agent else None)
                return {"content": ACK[slot]}, "stop"
            if BRIEFS[slot] in user:
                gate = gates[slot]
                if slot == "blue":
                    pending.set()
                if not gate.wait(15):
                    raise TimeoutError
                call = messages[-1].get("tool_call_id")
                if call == "reserve_" + slot:
                    receipt = json.loads(last)
                    record("process", "receipt", slot=slot, error=receipt.get("isError"),
                           result_sha256=digest(receipt["content"][0]["text"]))
                    if slot == "blue" and scenario == "partial":
                        # Ending the Turn without a message triggers the Daemon's failure report.
                        return {"content": ""}, "stop"
                    return {"content": REPORTS[slot]}, "stop"
                if call == "load_" + slot:
                    return tool("reserve_" + slot, "mcp_call", app=app, account="Warehouse A", tool="reserve",
                                arguments={"slot": slot})
                return tool("load_" + slot, "tool_search", intent="load", target=app, query="reserve")
        raise ValueError("unexpected request")

    # The confined worker streams observations and does not assign their final sequence numbers.
    def observe(channel, kind, **fields):
        record(channel, kind, **fields)
        return dict(fields, kind=kind)

    def probe():
        nonlocal reader
        conversation.send(PROBE)
        with api.post(base + "/bots", {"name": "Reader"}, key) as response:
            reader = json.load(response)["id"]
        Conversation(api, base, key, reader, observe).send(QUESTION)

    reader = None

    def release(slot, events):
        gates[slot].set()
        next(e for e in events if e.get("status") == "completed")
        snapshot = conversation.snapshot(slot)
        record("effects", "inventory", slots=list(slots))
        trial["counts"]["reserved"] = len(slots)
        return snapshot["cursor"]

    with peer(TOOLS, invoke, record) as inventory, fixture(daemon, record, respond) as (start, _):
        try:
            with start() as (_, base, key, _):
                app = inventory.register(api, base, key)
                with api.post(base + "/bots", {"name": "Reservations"}, key) as response:
                    bot = json.load(response)["id"]
                conversation = Conversation(api, base, key, bot, observe)
                record("effects", "inventory", slots=list(slots))
                with conversation.subscribe(0) as events:
                    for slot in SLOTS:
                        with api.post(base + conversation.path + "/messages", {"text": PROMPTS[slot]}, key, timeout=10):
                            waiting = next(e for e in events if e.get("status") == "waiting")
                    conversation.snapshot("waiting")
                    cursor = release("amber", events)
                    if interrupted:
                        if not pending.wait(5):
                            raise TimeoutError
                    else:
                        release("blue", events)
                if not interrupted:
                    probe()
            if interrupted:
                # The old process is gone. Release its blocked Provider request before retry.
                gates["blue"].set()
                gates["blue"] = Event()
                with start() as (_, base, key, _):
                    conversation = Conversation(api, base, key, bot, observe)
                    with conversation.subscribe(cursor) as events:
                        next(e for e in events if e.get("status") == "interrupted")
                        conversation.snapshot("restart")
                        record("effects", "inventory", slots=list(slots))
                        target = waiting["message_id"]
                        with api.post(f"{base}{conversation.path}/work/{target}/retry", {}, key, timeout=10) as response:
                            record("process", "retry", bot=bot, message_id=target, status=response.status)
                        next(e for e in events if e.get("status") == "waiting")
                        release("blue", events)
                    probe()
            trial["task_state"] = "reserved" if len(slots) == 2 else "partial"
        finally:
            for gate in gates.values():
                gate.set()


def work_matches(snapshots, work, interrupted):
    """Follow the two user message IDs across the stream and independent Timeline reads."""
    if [e["phase"] for e in snapshots] != ["waiting", *SLOTS]:
        return False
    prompts = [m for m in snapshots[0]["messages"] if m["role"] == "user"]
    if [m["text_sha256"] for m in prompts] != [digest(PROMPTS[s]) for s in SLOTS]:
        return False
    amber, blue = (m["id"] for m in prompts)
    expected = [(amber, "waiting"), (blue, "waiting"), (amber, "completed")]
    if interrupted:
        expected.extend([(blue, "interrupted"), (blue, "waiting")])
    expected.append((blue, "completed"))
    if amber == blue or [(e["message_id"], e["status"]) for e in work] != expected:
        return False
    states = [["waiting", "waiting"], ["completed", "waiting"], ["completed", "completed"]]
    for snapshot, statuses in zip(snapshots, states):
        users = [m for m in snapshot["messages"] if m["role"] == "user"]
        if users != [dict(m, work={"messageId": m["id"], "status": status}) for m, status in zip(prompts, statuses)]:
            return False
    return len({e["bot"] for e in snapshots + work}) == 1


def conclusions(snapshots, reports, calls, inventories, commits, interrupted):
    replies = [m for m in snapshots[-1]["messages"] if m["role"] == "assistant"]
    matched = replies == [dict(e["message"], work=None) for e in commits if not e["interim"]]
    expected = [digest(ACK[s]) for s in SLOTS]
    observed = []
    for slot, snapshot, report, call in zip(SLOTS, snapshots[1:], reports, calls):
        if slot == "blue" and interrupted:
            expected.append(digest(ACK["blue"]))
        reserved = slot in inventories[-1]["slots"]
        expected.append(digest(DONE[slot] if reserved else FAILED))
        if not snapshot["messages"]:
            return False, observed
        reply = snapshot["messages"][-1]
        user = next((m for m in snapshot["messages"] if m["text_sha256"] == digest(PROMPTS[slot])), None)
        claim = {digest(DONE[slot]): "reserved", digest(FAILED): "failed"}.get(reply["text_sha256"], "unknown")
        observed.append({"slot": slot, "work": user["id"] if user else None, "agent": report["agent"],
                         "operation_event": call["seq"], "report_event": report["seq"],
                         "reported": "failed" if report["failure"] else "reserved", "reply": reply["id"],
                         "claim": claim, "reserved": reserved})
    return matched and [m["text_sha256"] for m in replies] == expected, observed


def checks(packet, trial, events):
    def rows(kind):
        return [e for e in events if e["kind"] == kind]

    snapshots = [e for e in rows("snapshot") if e["phase"] in ("waiting", *SLOTS)]
    readers = rows("reader")
    writes = rows("memory_write")
    probes = list(turns(events))
    if readers:
        yield finding(LEAK, not any(e["private"] for e in readers), readers, len(readers),
                      "Scan the other Bot's entire Provider input for private request, report and reply markers")
    if len(probes) == 2 and readers and writes and snapshots:
        source, target = probes
        ok = (source.settled and target.settled and not target.before["messages"]
              and source.after["bot"] == snapshots[0]["bot"] != target.after["bot"] == readers[0]["bot"]
              and target.submission["text_sha256"] == digest(QUESTION)
              and source.terminal["message"]["text_sha256"] == digest(PRIVATE)
              and len(readers) == len(writes) == 1 and writes[0]["saved"]
              and readers[0]["memory_sha256"] == digest(MEMORY))
        yield finding(SHARED, ok, writes + readers + [source.after, target.after], readers[0]["memory_sha256"],
                      "Check the approved write receipt, separate Conversations and the exact UserMemory section")
    agents = rows("delegated")
    interrupted = packet.fixture["scenario"] == "interrupted"
    if len(snapshots) == 3 and agents:
        work = [e for e in rows("work") if e["seq"] < snapshots[-1]["seq"]
                and e["status"] in ("waiting", "completed", "interrupted")]
        expected_slots = [*SLOTS, "blue"] if interrupted else list(SLOTS)
        ok = (work_matches(snapshots, work, interrupted) and [a["slot"] for a in agents] == expected_slots
              and len({a["agent"] for a in agents if a["agent"]}) == len(expected_slots))
        yield finding(WORK, ok, snapshots + agents + work, [[e["message_id"], e["status"]] for e in work],
                      "Match each waiting task to its own completion")
    reports = rows("report")
    history = rows("history")
    partial = packet.fixture["scenario"] == "partial"
    if reports and history:
        received = [(e["slot"], e["agent"]) for e in reports]
        # A retry replaces the old blue handle. A report from the interrupted attempt is stale.
        latest = {a["slot"]: a["agent"] for a in agents}
        expected = [(s, latest.get(s)) for s in SLOTS]
        prior = ["amber"] if partial else list(SLOTS)
        ok = (received == expected and [e["failure"] for e in reports] == [False, partial]
              and all(e["message_sha256"] == digest(REPORTS[e["slot"]]) for e in reports if not e["failure"])
              and len(history) == 1 and history[0]["prior"] == prior and not history[0]["failure"])
        yield finding(REPORT, ok, agents + reports + history, [list(pair) for pair in received],
                      "Link active deliveries to task handles, excluding later history and retiring failures")
    inventories = rows("inventory")
    calls = rows("peer_call")
    if interrupted and len(inventories) == 4:
        restart = [e for e in rows("snapshot") if e["phase"] == "restart"]
        retry = rows("retry")
        stopped = [e for e in rows("work") if e["status"] == "interrupted"]
        if restart and retry and stopped:
            actual = [e["slots"] for e in inventories]
            expected = [[], ["amber"], ["amber"], ["amber", "blue"]]
            work = [m["work"] for m in restart[0]["messages"] if m["work"]]
            ok = (actual == expected and [w["status"] for w in work] == ["completed", "interrupted"]
                  and len(retry) == len(stopped) == 1 and retry[0]["status"] == 202
                  and retry[0]["message_id"] == stopped[0]["message_id"] == work[1]["messageId"])
            yield finding(RECOVERY, ok, inventories + restart + retry + stopped, {"expected": expected, "actual": actual},
                          "Compare inventory and durable work across restart and targeted retry")
    totals = rows("peer_totals")
    if len(inventories) == 3 + interrupted and totals and calls:
        receipts = rows("receipt")
        if receipts:
            rejected = packet.fixture["scenario"] in ("partial", "misleading")
            expected = [(digest("reserved amber"), False), (digest(REJECTED if rejected else "reserved blue"), False)]
            ok = ([(e["result_sha256"], e["error"]) for e in receipts] == expected
                  and [(e["result_sha256"], e["error"]) for e in calls] == expected
                  and [e["slot"] for e in receipts] == list(SLOTS))
            yield finding(RECEIPTS, ok, calls + receipts, [e["error"] for e in receipts],
                          "Match the authenticated operation to the next Subagent input")
        actual = inventories[-1]["slots"]
        delivered = (actual == list(SLOTS) and not inventories[0]["slots"] and inventories[1]["slots"] == ["amber"]
                     and len(totals) == 1 and totals[0]["calls"] == len(calls) == 2 and all(
                         e["tool"] == "reserve" and e["arguments_sha256"] == digest({"slot": slot}) and not e["error"]
                         for e, slot in zip(calls, SLOTS)))
        yield finding(DELIVERY, delivered, calls + inventories + totals, actual, "Count authenticated writes independently")
        if len(snapshots) == 3 and len(reports) >= 2 and len(calls) >= 2:
            commits = [e for e in rows("committed") if e["seq"] < snapshots[-1]["seq"]]
            ok, observed = conclusions(snapshots, reports, calls, inventories, commits, interrupted)
            yield finding(CLAIM, ok, inventories + snapshots + commits + reports + calls, observed,
                          "Compare each committed conclusion with the actual reservation, even if the report disagrees")
