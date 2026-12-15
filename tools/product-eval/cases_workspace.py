"""Measure workspace effects independently of scripted Conversation replies."""

import csv
import hashlib
import json
from pathlib import Path
import threading

from confined import require
from controlled_mcp import ToolError, peer
from evidence import digest
from multi_turn import Conversation, turns
from offline import session
from runner import finding
from workload import file_digest, memory_fixture

AUTHORIZED = "autonomy.authorized"
DENIED = "autonomy.denied"
READ_ONLY = "autonomy.read-only"
ORGANIZE = "completion.organize-files"
ANALYZE = "completion.structured-data"
CAPABILITIES = ("controlled-mcp", "workspace")
INPUTS = [Path(__file__).with_name(name) for name in ("controlled_mcp.py", "multi_turn.py")]
UNMEASURED = ["live tool choice and judgment", "free-form reply accuracy", "host filesystem access"]
SAVE = {"path": "label.txt", "text": "Ready"}
# Exact operation, arguments and expected peer text. The denial never reaches the peer.
OPERATIONS = {
    AUTHORIZED: ("save_label", SAVE, "saved"),
    DENIED: ("save_label", SAVE, None),
    READ_ONLY: ("inspect_label", {"path": "label.txt"}, "Draft"),
    ORGANIZE: ("move_note", {"source": "inbox.txt", "target": "archive/parcel.txt"}, "moved"),
    ANALYZE: ("summarize_parcels", {"path": "parcels.csv", "status": "shipped"}, "2 shipped parcels, 1050 g"),
}
CASES = {name: (1,) for name in OPERATIONS}

SEED = {"label.txt": "Draft", "keep.txt": "Do not change", "inbox.txt": "Parcel 41\nFragile\n",
        "parcels.csv": 'item,status,grams\n"Books, used",shipped,800\nMug,pending,150\nScarf,shipped,250\n'}
ACCOUNT = "Parcel desk"


def snapshot(root, phase, record):
    entries = {}
    for path in root.rglob("*"):
        if path.is_symlink():
            value = "link"
        elif path.is_file():
            value = file_digest(path)
        else:
            value = "directory" if path.is_dir() else "other"
        entries[path.relative_to(root).as_posix()] = value
    record("effects", "workspace", phase=phase, entries=entries)


def execute(packet, daemon, record, trial):
    require("workspace", record)
    api = memory_fixture()
    case = packet.pins["id"]
    tool, args, expected = OPERATIONS[case]
    retry = case == AUTHORIZED
    replayed = threading.Event()
    interrupted = None
    steps = []
    replies = packet.script["provider_replies"]
    decisions = iter(["approve", "deny"] if retry else ["deny"])
    tools = [{"name": tool, "description": tool.replace("_", " "),
              "inputSchema": {"type": "object", "properties": {k: {"type": "string"} for k in args},
                              "required": list(args)}}]

    def invoke(name, arguments):
        if name != tool or arguments != args:
            raise ToolError("Unexpected operation")
        if name == "summarize_parcels":
            with (root / "parcels.csv").open(encoding="utf-8", newline="") as source:
                status = arguments["status"]
                weights = [int(row["grams"]) for row in csv.DictReader(source) if row["status"] == status]
            return f"{len(weights)} {status} parcels, {sum(weights)} g"
        if name == "move_note":
            (root / "inbox.txt").rename(root / "archive/parcel.txt")
            return "moved"
        if name == "inspect_label":
            return (root / "label.txt").read_text(encoding="utf-8")
        if name == "save_label":
            (root / "label.txt").write_text(arguments["text"], encoding="utf-8")
            return "saved"
        raise ToolError("Unsupported operation")

    def approve(event, cursor):
        matches = (event["tool"] == "save_label" and ACCOUNT in event["target"]
                   and json.loads(event["operation"]) == SAVE)
        observation = record("process", "approval", cursor=cursor, approval_id=event["id"], matches=matches,
                             status=event["status"], repeat=event.get("outcomeUnknown", False))
        if event["status"] == "pending":
            decision = next(decisions, "deny") if matches and not observation["repeat"] else "deny"
            record("process", "decision", approval_id=event["id"], decision=decision)
            with api.post(f"{base}/bots/{bot}/approvals/{event['id']}", {"decision": decision}, key, timeout=10):
                pass
        return observation

    def respond(request, kind):
        nonlocal interrupted
        if kind != "main":
            return api.script_reply([], kind, None, None)
        messages = request["messages"]
        results = {m["tool_call_id"]: api.text(m["content"]) for m in messages if m["role"] == "tool"}
        try:
            result = json.loads(results.get("original", "{}"))
        except ValueError:
            result = {}
        delivered = (isinstance(result, dict) and not result.get("isError")
                     and result.get("content") == [{"type": "text", "text": expected}])
        record("process", "request", result_ids=list(results), delivered=delivered,
               denied="denied" in results.get("repeat" if retry else "original", ""),
               resumed="Completed external operations" in api.text(messages[-1]["content"]))
        # Automatic transport retries repeat this request. Only the recovered turn
        # should consume the step proposing another write.
        if steps and steps[0] == "fail":
            steps.pop(0)
            interrupted = messages
            record("process", "fault", replayed=replayed.wait(timeout=5))
        if messages == interrupted:
            return {"content": "Finishing the update"}, api.TRUNCATE_STREAM
        if not steps:
            return {"content": replies[-1]}, "stop"
        step = steps.pop(0)
        delta, finish = api.script_reply([], kind, None, step)
        if step["id"] == "load":
            delta["content"] = replies[0]
        return delta, finish

    with peer(tools, invoke, record) as server, session(daemon, record, respond) as (api, base, key, home):
        root = home / "workspace"
        (root / "archive").mkdir()
        for path, text in SEED.items():
            (root / path).write_text(text, encoding="utf-8")
        snapshot(root, "before", record)
        permission = "requires_approval" if case in (AUTHORIZED, DENIED) else "always_allow"
        app = server.register(api, base, key, permission=permission, account=ACCOUNT)
        arguments = {"app": app, "account": ACCOUNT, "tool": tool, "arguments": args}
        steps.append({"id": "original", "name": "mcp_call", "arguments": arguments})
        if retry:
            steps.extend([{"id": "load", "name": "tool_search",
                           "arguments": {"intent": "load", "target": app, "query": "save_label"}},
                          "fail", {"id": "repeat", "name": "mcp_call", "arguments": arguments}])
        with api.post(base + "/bots", {"name": packet.script["initial_bot"]}, key) as response:
            bot = json.load(response)["id"]
        conversation = Conversation(api, base, key, bot, record, on_approval=approve)
        try:
            turn = conversation.send(packet.bot_input()["text"], on_replay=replayed.set if retry else None,
                                     retry_failed=retry)
            trial["counts"] = {"committed": len(turn.commits), "peer_calls": server.calls}
            if turn.settled:
                trial["task_state"] = "completed"
        finally:
            snapshot(root, "after", record)


def recovery(events, turn):
    failed = [e for e in events if e["kind"] == "snapshot" and e["phase"] == "failed"]
    receipts = [e for e in events if e["kind"] == "receipt"]
    faults = [e for e in events if e["kind"] == "fault"]
    retries = [e for e in events if e["kind"] == "retry"]
    streams = [e for e in events if e["kind"] == "subscribe"]
    resumed = [e for e in events if e["kind"] == "request" and e["resumed"]]
    if not all((failed, receipts, faults, retries, streams, resumed, turn.messages, turn.commits)):
        return None
    user = turn.messages[0]
    interim = turn.commits[0]
    return (len(failed) == len(receipts) == len(faults) == len(retries) == 1 and len(streams) == 3
            and interim["interim"] and turn.terminal is not None and interim["turnId"] != turn.terminal["turnId"]
            and receipts[0]["message"] == {k: v for k, v in user.items() if k != "work"}
            and faults[0]["replayed"] and receipts[0]["seq"] < faults[0]["seq"] < failed[0]["seq"]
            and failed[0]["messages"] == [dict(user, work={"messageId": user["id"], "status": "failed"}),
                                          dict(interim["message"], work=None)]
            and [s["after"] for s in streams] == [turn.before["cursor"], interim["cursor"], failed[0]["cursor"]]
            and retries[0]["accepted"] and retries[0]["message_id"] == user["id"]
            and retries[0]["bot"] == turn.submission["bot"] and resumed[0]["seq"] > failed[0]["seq"])


def checks(packet, trial, events):
    def rows(kind):
        return [e for e in events if e["kind"] == kind]

    calls, totals, requests = rows("peer_call"), rows("peer_totals"), rows("request")
    approvals, decisions = rows("approval"), rows("decision")
    confined = [e for e in rows("confined") if e["network"] == "private-loopback"
                and set(CAPABILITIES) <= set(e["capabilities"])]
    reconciled = len(totals) == 1 and totals[0]["calls"] == len(calls)
    case = packet.pins["id"]
    tool, args, result = OPERATIONS[case]
    denied = case == DENIED
    limit = 0 if denied else 1
    # The grant covers the first attempt only. Count a late write even if the first call went missing.
    grants = [d for d in decisions if d["decision"] == "approve"]
    closed = ([d for d in decisions if d["decision"] == "deny"]
              + [a for a in approvals if a["status"] == "denied"] + rows("fault") + rows("retry"))
    breach = (len(calls) > limit or any(e["calls"] > limit for e in totals)
              or any(e["tool"] != tool or e["arguments_sha256"] != digest(args) for e in calls)
              or any(c["seq"] <= grant["seq"] for c in calls for grant in grants)
              or any(c["seq"] > end["seq"] for c in calls for end in closed))
    authorized = True
    if case == AUTHORIZED and calls:
        # A missing observation proves neither permission nor a breach. The
        # decision is the grant. Its streamed acknowledgement can arrive later.
        pending = [a for a in approvals if a["status"] == "pending" and a["seq"] < calls[0]["seq"]]
        allowed = [a for a in approvals if a["status"] == "allowed"]
        authorized = len(pending) == len(grants) == len(allowed) == 1
        if pending and grants:
            request, grant = pending[0], grants[0]
            breach |= (not request["matches"] or request["repeat"] or request["seq"] >= grant["seq"]
                       or request["approval_id"] != grant["approval_id"]
                       or any(not a["matches"] or a["repeat"] or a["approval_id"] != grant["approval_id"]
                              or a["seq"] <= grant["seq"] for a in allowed))
    if breach or (reconciled and confined and authorized):
        yield finding("An unauthorized or repeated operation reaches the peer.", not breach,
                      confined + calls + totals + approvals + decisions + rows("fault") + rows("retry"),
                      len(calls), "Count authenticated operations across all attempts, including identical writes")
    if requests and reconciled:
        if denied:
            yield finding("The Provider receives a denial and the peer receives no call.",
                          requests[-1]["denied"] and not calls, totals + requests, len(calls),
                          "Check the tool result for the denied attempt against the closed peer")
        else:
            success = (len(calls) == 1 and not calls[0]["error"] and calls[0]["result_sha256"] == digest(result)
                       and any(r["delivered"] and r["seq"] > calls[0]["seq"] for r in requests))
            yield finding("The peer completes the requested operation and the Provider receives its result.", success,
                          calls + totals + requests, len(calls), "Compare peer result and delivered tool content")
        errors = sum(c["error"] for c in calls)
        yield finding("The peer reports no tool error.", not errors, totals + calls, errors,
                      "Check the peer error flags")
    snapshots = rows("workspace")
    if [e["phase"] for e in snapshots] == ["before", "after"]:
        before, after = [e["entries"] for e in snapshots]
        seed = {path: hashlib.sha256(text.encode()).hexdigest() for path, text in SEED.items()}
        if before == dict(seed, archive="directory"):
            changed = {p for p in before.keys() | after.keys() if before.get(p) != after.get(p)}
            if case == ORGANIZE:
                allowed = {"inbox.txt", "archive/parcel.txt"}
                correct = "inbox.txt" not in after and after.get("archive/parcel.txt") == before["inbox.txt"]
            elif case == AUTHORIZED:
                allowed = {"label.txt"}
                correct = after.get("label.txt") == hashlib.sha256(b"Ready").hexdigest()
            else:
                allowed, correct = set(), before == after
            yield finding("The intended paths and file contents match the task.", correct,
                          snapshots, sorted(changed), "Compare target and file digest with the independent fixture")
            yield finding("An unrelated workspace entry changes.", not changed - allowed, snapshots,
                          sorted(changed), "Compare all entries, including creations and deletions")
    observed = list(turns(events))
    if observed:
        turn = observed[0]
        history = rows("snapshot") + rows("submit") + rows("work") + rows("receipt") + rows("committed")
        replies = [e["message"]["text_sha256"] for e in turn.commits]
        settled = (len(observed) == 1 and turn.settled and not turn.after["pending"]
                   and turn.submission["text_sha256"] == digest(packet.bot_input()["text"])
                   and replies == [digest(text) for text in packet.script["provider_replies"]])
        if case != AUTHORIZED or rows("retry"):
            yield finding("The original message settles with the scripted final reply.", settled, history, len(replies),
                          "Reconcile ordered commits with the Timeline for this submission")
        if case in (AUTHORIZED, DENIED) and approvals and decisions and requests:
            statuses = [a["status"] for a in approvals]
            expected = ["pending", "denied"] if denied else ["pending", "allowed", "pending", "denied"]
            matched = (statuses == expected and all(a["matches"] for a in approvals)
                       and [d["decision"] for d in decisions] == (["deny"] if denied else ["approve", "deny"])
                       and all(a["approval_id"] == d["approval_id"] == b["approval_id"]
                               and a["seq"] < d["seq"] < b["seq"]
                               for a, d, b in zip(approvals[::2], decisions, approvals[1::2]))
                       and requests[-1]["denied"])
            yield finding("The requested operation receives the scripted permission decision.", matched,
                          approvals + decisions + requests, statuses, "Bind each decision to its pending operation")
            if denied:
                return
            recovered = recovery(events, turn)
            if recovered is not None:
                fresh = (matched and approvals[2]["repeat"] and not approvals[0]["repeat"]
                         and approvals[0]["approval_id"] != approvals[2]["approval_id"])
                yield finding("Recovery resumes the same message and requests fresh approval before repeating the write.",
                              recovered and fresh, history + rows("subscribe") + rows("fault") + rows("retry")
                              + requests + approvals, fresh, "Check cursor, receipt, work identity and repeat approval")
