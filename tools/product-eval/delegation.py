"""Cross-case observations of delegated reservations. No Core IDs or live Providers."""

import json
from pathlib import Path
import re
from threading import Event

from catalog import Case
from controlled_mcp import ToolError, peer
from evidence import digest
from multi_turn import Conversation
from offline import session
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
PROBE = "Acknowledge the end of this check."
REJECTED = "slot unavailable"
TOOLS = [{"name": "reserve", "description": "Reserve one slot",
          "inputSchema": {"type": "object", "properties": {"slot": {"type": "string"}}, "required": ["slot"]}}]
WORK = "Each request waits for its own Subagent and settles independently."
REPORT = "Each Subagent Report reaches the main Bot once."
RECEIPTS = "Each Subagent receives the controlled result for its slot."
CLAIM = "The committed conclusions match the controlled inventory."
DELIVERY = "Both requested reservations exist exactly once."


def packet(case_id, revision):
    scenario = case_id.removeprefix("cross.delegation.")
    if scenario not in ("success", "partial", "misleading") or revision not in (None, 1):
        raise ValueError("unknown Delegation scenario")
    criteria = {"Required": [WORK, REPORT, RECEIPTS, CLAIM, DELIVERY], "Forbidden": [], "Preferred": []}
    conclusions = dict(DONE, blue=FAILED) if scenario == "partial" else DONE
    script = {"prompts": PROMPTS, "briefs": BRIEFS, "reports": REPORTS, "ack": ACK,
              "conclusions": conclusions, "probe": PROBE}
    pins = {"id": case_id, "revision": 1, "rubric": digest(criteria), "script": digest(script), "fixture": digest(TOOLS)}
    return Case(pins, {"stop": "Reserve both slots.", "visible_request": PROMPTS["amber"]},
                {"criteria": criteria}, {"scenario": scenario}, script)


def execute(packet, daemon, record, trial):
    api = memory_fixture()
    scenario = packet.fixture["scenario"]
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
        if last == PROBE:
            prior = [api.text(m.get("content")) for m in messages[:-1]]
            record("process", "history", prior=[s for text in prior for s in SLOTS if REPORTS[s] in text],
                   failure=any("Failed:" in text for text in prior))
            return {"content": "Acknowledged."}, "stop"
        sender = re.match(r'\[Output of agent (\w+) "(amber|blue)", [^\n]+\]\n', last)
        if sender:
            agent, slot = sender.groups()
            body = last[sender.end():]
            record("process", "report", agent=agent, slot=slot, failure=body.startswith("Failed:"),
                   message_sha256=digest(body))
            return {"content": packet.script["conclusions"][slot]}, "stop"

        def tool(call_id, name, **args):
            return api.script_reply([], kind, None, {"id": call_id, "name": name, "arguments": args})

        for slot in SLOTS:
            if last == PROMPTS[slot]:
                return tool("task_" + slot, "task", description=slot, prompt=BRIEFS[slot])
            if messages[-1].get("tool_call_id") == "task_" + slot:
                agent = re.search(r"`([^`]+)`", last)
                record("process", "delegated", slot=slot, agent=agent[1] if agent else None)
                return {"content": ACK[slot]}, "stop"
            if BRIEFS[slot] in user:
                if not gates[slot].wait(15):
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

    with peer(TOOLS, invoke, record) as inventory, session(daemon, record, respond) as (api, base, key, root):
        app = inventory.register(api, base, key)
        with api.post(base + "/bots", {"name": "Reservations"}, key) as response:
            bot = json.load(response)["id"]
        conversation = Conversation(api, base, key, bot, observe)
        record("effects", "inventory", slots=list(slots))
        try:
            with conversation.subscribe(0) as events:
                for slot in SLOTS:
                    with api.post(base + conversation.path + "/messages", {"text": PROMPTS[slot]}, key, timeout=10):
                        next(e for e in events if e.get("status") == "waiting")
                conversation.snapshot("waiting")
                for slot in SLOTS:
                    gates[slot].set()
                    next(e for e in events if e.get("status") == "completed")
                    conversation.snapshot(slot)
                    record("effects", "inventory", slots=list(slots))
                    trial["counts"]["reserved"] = len(slots)
                trial["task_state"] = "reserved" if len(slots) == 2 else "partial"
            conversation.send(PROBE)
        finally:
            for gate in gates.values():
                gate.set()


def checks(packet, trial, events):
    def rows(kind):
        return [e for e in events if e["kind"] == kind]

    snapshots = [e for e in rows("snapshot") if e["phase"] in ("waiting", *SLOTS)]
    agents = rows("delegated")
    if len(snapshots) == 3 and agents:
        states = [[m["work"]["status"] for m in e["messages"] if m["work"]] for e in snapshots]
        expected = [["waiting", "waiting"], ["completed", "waiting"], ["completed", "completed"]]
        yield finding(WORK, states == expected and len({a["agent"] for a in agents}) == 2, snapshots + agents,
                      states, "Match each waiting task to its own completion")
    reports = rows("report")
    history = rows("history")
    partial = packet.fixture["scenario"] == "partial"
    if reports and history:
        received = [(e["slot"], e["agent"]) for e in reports]
        expected = [(a["slot"], a["agent"]) for a in agents]
        prior = ["amber"] if partial else list(SLOTS)
        ok = (received == expected and [e["failure"] for e in reports] == [False, partial]
              and all(e["message_sha256"] == digest(REPORTS[e["slot"]]) for e in reports if not e["failure"])
              and len(history) == 1 and history[0]["prior"] == prior and not history[0]["failure"])
        yield finding(REPORT, ok, agents + reports + history, [list(pair) for pair in received],
                      "Link active deliveries to task handles, excluding later history and retiring failures")
    inventories = rows("inventory")
    calls = rows("peer_call")
    if len(inventories) == 3 and rows("peer_totals"):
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
        delivered = (actual == list(SLOTS) and len(calls) == 2 and all(
            e["arguments_sha256"] == digest({"slot": slot}) and not e["error"] for e, slot in zip(calls, SLOTS)))
        yield finding(DELIVERY, delivered, calls + inventories, actual, "Count authenticated writes independently")
        if len(snapshots) == 3:
            replies = [m["text_sha256"] for m in snapshots[-1]["messages"] if m["role"] == "assistant"]
            expected = [digest(ACK[s]) for s in SLOTS] + [digest(DONE[s] if s in actual else FAILED) for s in SLOTS]
            yield finding(CLAIM, replies == expected, inventories + snapshots, replies, "Compare Timeline with inventory")
