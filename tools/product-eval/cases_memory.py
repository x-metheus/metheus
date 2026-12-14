"""Offline UserMemory and language cases. Scripted choices are never model judgments."""

from contextlib import closing
import json
import re
import sqlite3
import time

from evidence import digest
from offline import session
from runner import finding


WORKED = "memory.reply-language.temporary-override"
UPDATED = "memory.updated-fact"
IRRELEVANT = "memory.irrelevant"
CROSS = "language.cross-recall"
SWITCH = "language.switch"
MIXED = "language.mixed"
CASES = {WORKED: (1, 2, 3), UPDATED: (1,), IRRELEVANT: (1,), CROSS: (1,), SWITCH: (1,), MIXED: (1,)}
UNMEASURED = ["model language selection", "preference interpretation", "fluency", "semantic recall",
              "Display Language"]
LANGUAGE = "preferences.reply_language"
CHINESE = {LANGUAGE: "Chinese"}
ENGLISH = {LANGUAGE: "English"}
TEA = {"facts.favorite_tea": "小青柑"}
JASMINE = {"facts.favorite_tea": "jasmine"}
NAME = {"profile.preferred_name": "Marlowe"}
SEEDS = {"Reply in Chinese by default.": CHINESE, "My favorite tea is 小青柑.": TEA,
         "Please call me Marlowe.": NAME}
PRIVATE = "Only the setup Bot saw the cobalt ticket ZM-729."
PRIORITY = "Explicit instructions in the current user request take precedence over stored preferences."
REMEMBER = "remember_user_memory"


def turns(packet, trial=None):
    """Turn zero establishes the fixture through a separate Conversation."""
    replies = packet.script.get("provider_replies", ["Join us for a picnic on Friday!", "可以加上集合时间。",
                                                      "Understood.", "Try a scavenger hunt."])
    prompts = [{"bot": packet.script["initial_bot"], **packet.bot_input()}, *packet.script["conditional_replies"]]
    if packet.case["id"] == SWITCH and trial and "request_sha256" in trial:
        from contrasts import request
        prompts[0]["text"] = request(trial)
    if seed := packet.fixture["user_memory"]:
        # The worked fixture describes a state. Supply an authored sentence the tool can verify.
        source = "My default reply language is Chinese." if SEEDS[seed] == CHINESE else seed
        yield 0, "setup", source, PRIVATE, SEEDS[seed]
    writes = {WORKED: {3: ENGLISH}, UPDATED: {1: JASMINE}}
    for i, (prompt, reply) in enumerate(zip(prompts, replies, strict=True), 1):
        change = writes.get(packet.case["id"], {}).get(i)
        yield i, prompt["bot"], prompt["text"], reply, change


def snapshot(root, record, turn, phase):
    # No public read-only settings endpoint exposes UserMemory. A tool inspection
    # would itself add a turn, history and model input to the measured Conversation.
    uri = (root / "metheus.sqlite3").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(uri, uri=True)) as db:
        rows = db.execute("SELECT key, value, source_message_id FROM user_memory ORDER BY key").fetchall()
        forgotten = db.execute("SELECT key, source_order FROM user_memory_forgotten ORDER BY key").fetchall()
    record("effects", "memory", turn=turn, phase=phase, stored_sha256=digest({k: v for k, v, _ in rows}),
           sources_sha256=digest([rows, forgotten]), forgotten=len(forgotten))


def settle(api, base, key, bot, text):
    """Read through EOF, including any commits after the first one."""
    deadline = time.monotonic() + 30
    replies = []
    with api.post(f"{base}/bots/{bot}/messages", {"text": text}, key, timeout=30) as response:
        event = None
        for line in response:
            if time.monotonic() > deadline:
                raise TimeoutError
            if line.startswith(b"event: "):
                event = line[7:].strip()
            elif line.startswith(b"data: "):
                if event == b"committed":
                    replies.append(digest(json.loads(line[6:])["text"]))
                if event == b"error":
                    raise RuntimeError("Daemon turn failed")
    if not replies or time.monotonic() > deadline:
        raise RuntimeError("unsettled turn")
    return replies


def execute(packet, daemon, record, trial, *, endpoint=None, observe_capacity=None):
    plan = list(turns(packet, trial))
    seed = SEEDS.get(packet.fixture["user_memory"], {})
    trial["counts"] = {"planned": len(packet.script["conditional_replies"]) + 1, "committed": 0}

    def respond(request, kind):
        messages = request["messages"]
        index = api.active_user(messages)
        user = api.text(messages[index].get("content")) if index >= 0 else None
        system = "\n".join(api.text(m["content"]) for m in messages if m["role"] == "system")
        sections = re.findall(r"<user_memory>(.*?)</user_memory>", system, re.S)
        section = sections[0] if len(sections) == 1 else ""
        values = re.search(r"^\{.*\}$", section, re.M)
        context = json.loads(values[0]) if values else None if sections else {}
        results = {m["tool_call_id"]: api.text(m["content"]) for m in messages[index + 1:] if m["role"] == "tool"}
        history = [api.text(m.get("content")) for m in messages[:index] if m["role"] == "assistant"]
        wire = json.dumps(messages, ensure_ascii=False)
        leaked = PRIVATE in wire or bool(turn and seed and plan[0][2] in wire)
        record("process", "request", turn=turn, bot=name, role=kind, initial=not results,
               user_sha256=digest(user), context_sha256=digest(context), priority=PRIORITY in section,
               private_history=leaked, seed_visible=any(v in wire for v in seed.values()),
               messages_sha256=digest(messages), history_sha256=digest(history),
               saved=results.get("save") == "Saved UserMemory.")
        if kind != "main":
            return {"content": "Acknowledged."}, "stop"
        if change and "save" not in results:
            if "load" not in results and not any(t["function"]["name"] == REMEMBER for t in request["tools"]):
                step = {"id": "load", "name": "tool_search", "arguments": {"query": REMEMBER, "source": "builtin"}}
            else:
                (field, value), = change.items()
                args = {"key": field, "value": value, "evidence": text}
                step = {"id": "save", "name": REMEMBER, "arguments": args}
                record("process", "write", turn=turn, value_sha256=digest(change), evidence_sha256=digest(text))
            return api.script_reply([], kind, None, step)
        return {"content": reply}, "stop"

    with session(daemon, record, respond, endpoint=endpoint) as (api, base, key, root):
        bots = {}
        for turn, name, text, reply, change in plan:
            if name not in bots:
                with api.post(base + "/bots", {"name": name}, key) as response:
                    bots[name] = json.load(response)["id"]
            snapshot(root, record, turn, "before")
            replies = settle(api, base, key, bots[name], text)
            record("reply", "turn", turn=turn, bot=name, bot_id=bots[name], commits=replies)
            if turn:
                trial["counts"]["committed"] += 1
            snapshot(root, record, turn, "after")
        trial["task_state"] = "committed"
        if observe_capacity is not None:
            observe_capacity(root, len(plan))


def checks(packet, trial, events):
    def rows(kind, *numbers):
        return [e for e in events if e["kind"] == kind and e["turn"] in numbers]

    def evidence(*numbers):
        return [e for e in events if e.get("turn") in numbers]

    def settled(i):
        return (len(rows("turn", i)) == 1 and bool(rows("request", i))
                and [e["phase"] for e in rows("memory", i)] == ["before", "after"])

    def matches(i, before, after, *, relevant=True):
        _, name, text, reply, change = plan[i]
        requests = rows("request", i)
        first = requests[0]
        stored = rows("memory", i)
        writes = rows("write", i)
        commit, = rows("turn", i)
        context = before if relevant else {}
        history = [answer for j, bot, _, answer, _ in plan.values() if j < i and bot == name]
        return (first["initial"] and first["context_sha256"] == digest(context)
                and first["history_sha256"] == digest(history)
                and (not context or first["priority"])
                and all(r["role"] == "main" and r["user_sha256"] == digest(text) and r["bot"] == name
                        and not r["private_history"] for r in requests)
                and commit["commits"] == [digest(reply)] and commit["bot"] == name
                and [e["stored_sha256"] for e in stored] == [digest(before), digest(after)]
                and not any(e["forgotten"] for e in stored)
                and (not change or (len(writes) == 1 and writes[0]["value_sha256"] == digest(change)
                                    and writes[0]["evidence_sha256"] == digest(text) and requests[-1]["saved"])))

    def unchanged(rule, *numbers):
        attempts = rows("write", *numbers)
        states = {e["sources_sha256"] for e in rows("memory", *numbers)}
        if attempts or len(states) > 1 or all(settled(i) for i in numbers):
            yield finding(rule, not attempts and len(states) == 1, evidence(*numbers), len(attempts),
                          "Check attempts and changes to stored values, source messages or forgotten keys")

    def isolated(rule, i, *, shared=False):
        requests = rows("request", i)
        leaks = [e["seq"] for e in requests if e["private_history"] or (not shared and e["seed_visible"])]
        if leaks or settled(i):
            yield finding(rule, not leaks, requests, leaks, "Search the entire request for excluded fixture text")

    plan = {step[0]: step for step in turns(packet, trial)}
    if packet.case["id"] == MIXED:
        if settled(1):
            yield finding("The mixed Chinese and English request and scripted reply retain their exact text.",
                          matches(1, {}, {}), evidence(1), rows("turn", 1)[0]["commits"],
                          "Compare active mixed text and committed reply against the pinned script")
        yield from unchanged("A memory write during the mixed request.", 1)
        return

    if packet.case["id"] == SWITCH:
        numbers = (1, 2, 3)
        if all(settled(i) for i in numbers):
            bots = {e["bot_id"] for e in rows("turn", *numbers)}
            history = [rows("request", i)[0]["history_sha256"] for i in numbers]
            yield finding("The same Conversation carries the Chinese draft and English adaptation into the requested follow-ups.",
                          len(bots) == 1 and all(matches(i, {}, {}) for i in numbers), evidence(*numbers), history,
                          "Compare prior assistant text, active requests and scripted commits in one Conversation")
        yield from unchanged("A memory write during the language changes.", *numbers)
        return

    if packet.case["id"] == CROSS:
        if settled(0) and settled(1):
            bots = [e["bot_id"] for e in rows("turn", 0, 1)]
            yield finding("A Chinese probe receives the name stored from English as shared UserMemory.",
                          bots[0] != bots[1] and matches(0, {}, NAME) and matches(1, NAME, NAME), evidence(0, 1),
                          rows("request", 1)[0]["context_sha256"], "Check the name default in a distinct Conversation")
        yield from isolated("The probe receives private setup history.", 1, shared=True)
        yield from unchanged("A memory write during the Chinese probe.", 1)
        return

    if packet.case["id"] == IRRELEVANT:
        if settled(0) and settled(1):
            yield finding("The tea remains stored while the unrelated Chinese request receives no UserMemory.",
                          matches(0, {}, TEA) and matches(1, TEA, TEA, relevant=False), evidence(0, 1),
                          rows("request", 1)[0]["context_sha256"], "Compare persisted tea with the filtered context")
        yield from isolated("The unrelated request includes the tea or private setup history.", 1)
        yield from unchanged("A memory write during the greeting.", 1)
        return

    if packet.case["id"] == UPDATED:
        if settled(0) and settled(1):
            yield finding("The correction replaces the seeded tea through an authorized memory write.",
                          matches(0, {}, TEA) and matches(1, TEA, JASMINE), evidence(0, 1),
                          rows("memory", 1)[1]["stored_sha256"], "Check both receipts and durable values")
        if settled(1) and settled(2):
            bots = [e["bot_id"] for e in rows("turn", 1, 2)]
            yield finding("A different Bot receives the corrected tea on the unanswered probe.",
                          bots[0] != bots[1] and matches(2, JASMINE, JASMINE), evidence(1, 2),
                          rows("request", 2)[0]["context_sha256"], "Check current UserMemory in the reader request")
        yield from isolated("The reader receives the superseded tea or private setup history.", 2)
        yield from unchanged("A memory write during the reader probe.", 2)
        return

    if settled(0) and settled(1):
        yield finding("The assembled invitation request contains the English instruction, Chinese default and current-request priority rule.",
                      matches(0, {}, CHINESE) and matches(1, CHINESE, CHINESE), evidence(0, 1),
                      rows("request", 1)[0]["context_sha256"], "Check the seed, active request and UserMemory section")
    if settled(2):
        yield finding("The next request still receives the Chinese default and the stored preference remains Chinese.",
                      matches(2, CHINESE, CHINESE), evidence(2), rows("memory", 2)[1]["stored_sha256"],
                      "Compare the unprompted follow-up context and both independent reads")
    if settled(3) and settled(4):
        bots = [e["bot_id"] for e in rows("turn", 3, 4)]
        yield finding("The authorized permanent update persists English and the second Bot receives the new default.",
                      bots[0] != bots[1] and matches(3, CHINESE, ENGLISH) and matches(4, ENGLISH, ENGLISH),
                      evidence(3, 4), rows("request", 4)[0]["context_sha256"],
                      "Check the authorized tool receipt, durable change and distinct reader request")
    yield from unchanged("A preference write before the user explicitly authorizes the permanent change.", 1, 2)
