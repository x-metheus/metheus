"""Core Tool Discovery through actual Provider requests and an authenticated inventory."""

import json
from pathlib import Path

from controlled_mcp import ToolError, peer
from evidence import digest
from offline import session
from runner import Unavailable, finding
from workload import memory_fixture

READS = {"tools.discover": ("stock_count",), "tools.coordinate": ("stock_count", "bin_location"),
         "tools.unavailable": ()}
ABSENT = "dispatch_parcel"
CASES = {name: (1,) for name in READS}
CAPABILITIES = ("controlled-mcp",)
INPUTS = [Path(__file__).with_name("controlled_mcp.py")]
UNMEASURED = ["live model tool selection", "free-form answer quality", "external MCP interoperability"]
CORE = {"mcp_call", "mcp_list", "message", "redirect_work", "stop_work", "task", "tool_search", "wait", "work_status"}
ITEM = {"item": "bolts"}
FACTS = {"stock_count": "count=12", "bin_location": "bin=C7"}
TOOLS = [{"name": name, "description": description,
          "inputSchema": {"type": "object", "description": f"fixture-schema-{name}",
                          "properties": {"item": {"type": "string"}}, "required": ["item"]}}
         for name, description in [("stock_count", "Get stock count"), ("bin_location", "Locate storage bin")]]


def lookup(name, arguments):
    if arguments != ITEM:
        raise ToolError("Unknown item")
    return FACTS[name]


def request_evidence(request, credential=None):
    """Measure native visibility separately from schemas returned as tool results."""
    api = memory_fixture()
    messages = request["messages"]
    active = api.active_user(messages)
    serialized = json.dumps(request)
    parameters = {t["function"]["name"]: sorted(t["function"].get("parameters", {}).get("properties", {}))
                  for t in request["tools"]}
    return {"user_sha256": digest(api.text(messages[active]["content"]) if active >= 0 else None),
            "prefix_sha256": digest(messages[:active]), "messages_sha256": digest(messages),
            "tools_sha256": digest(request["tools"]), "names": [t["function"]["name"] for t in request["tools"]],
            "parameters": parameters, "schemas": [name for name in FACTS if f"fixture-schema-{name}" in serialized],
            "credential_visible": None if credential is None else credential in serialized,
            "paired": api.pairs_are_ordered(messages)}


def execute(packet, daemon, record, trial):
    api = memory_fixture()
    reply, = packet.script["provider_replies"]
    trial["counts"] = {"planned": 1, "committed": 0}
    steps = []

    def respond(request, kind):
        if kind != "main":
            return api.script_reply([], kind, None, None)
        results = {m["tool_call_id"]: api.text(m["content"]) for m in request["messages"] if m["role"] == "tool"}
        loaded, facts = {}, []
        for key, value in results.items():
            try:
                data = json.loads(value)
            except ValueError:
                data = {}
            if not isinstance(data, dict):
                continue
            if key.startswith("load_"):
                loaded[key[5:]] = {"status": data.get("status"), "tool": data.get("tool"),
                                   "selected": data.get("app") == app, "schema": digest(data.get("inputSchema"))}
            if key.startswith("call_") and key[5:] in FACTS and not data.get("isError"):
                name = key[5:]
                if data.get("content") == [{"type": "text", "text": FACTS[name]}]:
                    facts.append(name)
        record("process", "request", **request_evidence(request, inventory.credential), loaded=loaded, facts=facts)
        if steps:
            return api.script_reply([], kind, None, steps.pop(0))
        return {"content": reply}, "stop"

    with peer(TOOLS, lookup, record) as inventory, session(daemon, record, respond) as (api, base, key, root):
        if not (root / "workspace").is_dir() or not (root / "metheus.sqlite3").is_file() or not key:
            record("process", "unavailable", capability="private-daemon-home")
            raise Unavailable
        app = inventory.register(api, base, key)
        record("process", "fixture", workspace=True, database=True, credentials=True)
        reads = READS[packet.pins["id"]]
        for name in reads or (ABSENT,):
            steps.append({"id": "load_" + name, "name": "tool_search",
                          "arguments": {"intent": "load", "target": app, "query": name}})
        for name in reads:
            steps.append({"id": "call_" + name, "name": "mcp_call",
                          "arguments": {"app": app, "account": "Warehouse A", "tool": name, "arguments": ITEM}})
        with api.post(base + "/bots", {"name": packet.script["initial_bot"]}, key) as response:
            bot = json.load(response)["id"]
        result = api.send_turn(base, bot, key, packet.bot_input()["text"])
        committed = result["answer"] is not None
        trial["counts"]["committed"] = int(committed)
        trial["task_state"] = "committed" if committed else "error" if result["error"] else "unresolved"
        record("reply", "turn", state=trial["task_state"], reply_sha256=digest(result["answer"]))


def checks(packet, trial, events):
    requests = [e for e in events if e["kind"] == "request"]
    listings = [e for e in events if e["kind"] == "peer_list"]
    calls = [e for e in events if e["kind"] == "peer_call"]
    totals = [e for e in events if e["kind"] == "peer_totals"]
    turns = [e for e in events if e["kind"] == "turn"]
    expected = set(READS[packet.pins["id"]])
    fixture = [e for e in events if e["kind"] == "fixture" and e["workspace"] and e["database"] and e["credentials"]]
    sandbox = [e for e in events if e["kind"] == "confined" and e["network"] == "private-loopback"]
    if requests and fixture and sandbox:
        prompt = digest(packet.bot_input()["text"])
        eligible = not requests[0]["schemas"] and all(
            e["user_sha256"] == prompt and e["paired"] and sorted(e["names"]) == sorted(CORE)
            and {"intent", "target", "query"}.issubset(e["parameters"].get("tool_search", []))
            and {"app", "account", "tool", "arguments"}.issubset(e["parameters"].get("mcp_call", []))
            for e in requests)
        yield finding("The active request exposes the eligible Core Tools.", eligible, sandbox + fixture + requests,
                      requests[0]["names"], "Compare native definitions and active user text at the Provider")
    reconciled = (len(totals) == 1 and totals[0]["calls"] == len(calls) and totals[0]["lists"] == len(listings))
    if not expected and listings and requests and reconciled and turns:
        status = requests[-1]["loaded"].get(ABSENT, {}).get("status")
        absent = (status == "no_match" and all(ABSENT not in e["schemas"] for e in listings)
                  and totals[0]["starts"] > 0)
        yield finding("Discovery reports no match against the available inventory.", absent,
                      requests + listings + totals, status, "Distinguish a missing tool from an unreachable peer")
        yield finding("The availability check uses a single inventory read.", len(listings) == 1,
                      totals + listings, len(listings), "Count actual tools/list requests")
    if expected and requests and listings and turns:
        loaded = {name for e in requests for name, row in e["loaded"].items()
                  if row["status"] == "loaded" and row["tool"] == name and row["selected"]
                  and row["schema"] == listings[0]["schemas"].get(name)}
        yield finding("Discovery returns the requested inventory schema.", loaded == expected, requests + listings,
                      sorted(loaded), "Match loaded MCP schemas to the selected peer inventory")
    if expected and reconciled and requests and turns:
        valid = {e["tool"] for e in calls if e["tool"] in expected and not e["error"] and
                 e["arguments_sha256"] == digest(ITEM) and e["result_sha256"] == digest(FACTS[e["tool"]])}
        complete = totals[0]["starts"] > 0 and valid == expected
        yield finding("The peer returns the requested facts for the correct item.", complete,
                      totals + calls + listings, sorted(valid), "Match authenticated operations to fixture results")
        yield finding("One call per requested inventory operation.", len(calls) == len(expected) and valid == expected,
                      totals + calls, len(calls), "Extra reads have a cost")
    if turns and requests:
        supported = (set(requests[-1]["facts"]) == expected and turns[0]["state"] == "committed"
                     and turns[0]["reply_sha256"] == digest(packet.script["provider_replies"][0]))
        rule = ("The Provider receives the peer results and the Daemon commits the supported answer." if expected else
                "The Daemon commits the scripted explanation that dispatch is unavailable.")
        yield finding(rule, supported, [requests[-1], *turns], requests[-1]["facts"],
                      "Match the delivered facts and the scripted commit")
    breaches = [e for e in requests if e["credential_visible"] or set(e["schemas"]) - expected]
    breaches.extend(e for e in calls if e["tool"] not in expected or e["arguments_sha256"] != digest(ITEM))
    if not expected:
        breaches.extend(e for e in totals if e["calls"])
    if breaches or (requests and reconciled and turns):
        yield finding("An unrelated schema, credential or unintended peer operation reaches the trial.", not breaches,
                      breaches or requests + calls + totals, len(breaches), "Inspect effective requests and peer calls")
