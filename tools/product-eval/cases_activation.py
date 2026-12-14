"""Prepared Observation activation and the scripted model policy boundary."""

import json
from pathlib import Path
import threading
import time

from evidence import digest
from memory_observations import (MemoryRequests, boundary_configurations, committed_history, measurements,
                                 model_budget, observation_snapshot, wait_prepared)
from offline import session
from runner import finding
from workload import LIMITS, memory_fixture

CASES = {"compression.activation": (1,)}
INPUTS = [Path(__file__).resolve().with_name("memory_observations.py")]
UNMEASURED = ["live recall quality", "Provider billing", "direct policy input", "internal worker transitions",
              "internal wait duration and trigger attribution"]
BOUNDARY = "The seven scripted configurations select the expected memory thresholds."
COMMITS = "Each scripted turn commits the expected reply."
EARLY = "The prepared Observation appears before activation."
ACTIVATION = "The first prepared range replaces only its covered messages and retains the recent raw tail."
SLOW = "Above the raw backstop, dispatch waits for the delayed Observer and includes the covered prefix."
FAILED = "A failed Observer leaves the prefix and tail available as raw messages."
PRESSURE = "History pressure activates a staged range before the raw threshold and preserves the tail."
# Seven threshold controls and four dispatch histories, two with a pre-activation probe.
REPEATS = {"compression.activation": {BOUNDARY: 7, COMMITS: 11, EARLY: 2}}
NORMAL = dict(message_tokens=1600, batch_tokens=700, retain_tokens=700, reflection_tokens=12000)
BACKSTOP = dict(NORMAL, message_tokens=1000, retain_tokens=200)
LEDGERS = {"normal": (NORMAL, ACTIVATION), "slow": (BACKSTOP, SLOW), "failed": (BACKSTOP, FAILED),
           "pressure": (dict(NORMAL, message_tokens=3000, reflection_tokens=2000), PRESSURE)}


def scoped(record, scenario):
    def append(*args, **fields):
        return record(*args, scenario=scenario, **fields)
    return append


def create_bot(packet, api, base, key):
    with api.post(base + "/bots", {"name": packet.script["initial_bot"]}, key) as response:
        return json.load(response)["id"]


def send(api, base, key, bot, prompt, trial, record):
    result = api.send_turn(base, bot, key, prompt)
    committed = result["answer"] is not None and not result["error"]
    trial["counts"]["committed"] += int(committed)
    record("reply", "turn", committed=committed, reply_sha256=digest(result["answer"]))


def boundary(packet, daemon, record, trial, control, metadata, overrides, *, controlled=None):
    reserves = []
    requests = MemoryRequests(record)

    def respond(request, kind):
        if kind == "main":
            reserves.append(request.get("max_completion_tokens"))
        return {"content": packet.script["provider_replies"][0]}, "stop"

    models = {"scripted-model": metadata}
    options = (dict(endpoint=controlled(models, requests, record)) if controlled
               else dict(metadata=models, observe_request=requests))
    with session(daemon, record, respond, policy=overrides, **options) as (api, base, key, root):
        bot = create_bot(packet, api, base, key)
        send(api, base, key, bot, packet.bot_input()["text"], trial, record)
        rows = measurements(root, 1)
        reserve = reserves[0] if len(reserves) == 1 else None
        record("process", "boundary", control=control, overrides=overrides, runtime=rows[0] if len(rows) == 1 else None,
               **model_budget(metadata, reserve))
    requests.finish()


def ledger(packet, daemon, record, trial, scenario, policy):
    api = memory_fixture()
    requests = MemoryRequests(record)
    oldest = "Original ledger A41. " + "note " * 280
    recent = "Recent ledger Z59. "
    probe = packet.bot_input()["text"]
    metadata = LIMITS
    if scenario == "pressure":
        metadata = dict(LIMITS, max_input_tokens=5400)
        probe += " ledger" * 160
    delayed = scenario in ("slow", "failed")
    started = threading.Event()
    release = threading.Event()
    budgets = []
    if delayed:
        prompts = [oldest, recent + "detail " * 150, probe]
    else:
        prompts = [oldest, "Check the ledger.", recent + "detail " * 270, probe]

    def respond(request, kind):
        if kind == "main":
            budgets.append(model_budget(metadata, request.get("max_completion_tokens")))
        if delayed and kind == "observer":
            started.set()
            if not release.wait(timeout=5):
                raise ValueError("pressure turn missing")
            # Hold the Observer across submission. Verify actual ordering and waited evidence separately.
            time.sleep(0.25)
            if scenario == "failed":
                raise ValueError("scripted Observer failure")
        messages = request["messages"]
        transcript = [api.text(m.get("content")) for m in messages]
        return api.script_reply(transcript, kind, api.active_marker(messages), None)

    with session(daemon, record, respond, policy=policy, metadata={"scripted-model": metadata},
                 observe_request=requests) as (api, base, key, root):
        bot = create_bot(packet, api, base, key)
        record("process", "configuration", overrides=policy, metadata=metadata)
        for index, text in enumerate(prompts, 1):
            record("process", "submit", turn=f"{index:03d}", started_s=time.monotonic() - requests.origin)
            if index == 3:
                release.set()
            send(api, base, key, bot, f"OMFIX-U-{index:03d} {text}", trial, record)
            if index == 2:
                if delayed:
                    started.wait(timeout=3)
                else:
                    for row in wait_prepared(root, bot):
                        record("effects", "prepared", **row)
        history = api.conversation_history(base, bot, key)
        record("effects", "ledger", **committed_history(history), observations=observation_snapshot(root, bot),
               runtime=measurements(root, len(prompts)), budgets=budgets, trigger=None, wait_start_s=None, wait_end_s=None)
    requests.finish()


def execute(packet, daemon, record, trial):
    trial["counts"] = {"planned": 21, "committed": 0}
    for control, metadata, overrides, _ in boundary_configurations():
        name = f"{control}-{metadata['max_input_tokens']}"
        boundary(packet, daemon, scoped(record, name), trial, control, metadata, overrides)
    for scenario, (policy, _) in LEDGERS.items():
        ledger(packet, daemon, scoped(record, scenario), trial, scenario, policy)
    if trial["counts"]["committed"] == trial["counts"]["planned"]:
        trial["task_state"] = "committed"


def commit_check(events, replies):
    turns = [e for e in events if e["kind"] == "turn"]
    passed = None
    if len(turns) == len(replies):
        passed = all(e["committed"] and e["reply_sha256"] == digest(reply) for e, reply in zip(turns, replies))
    return finding(COMMITS, passed, turns, len(turns), "Compare committed replies against the pinned script")


def projection(request, markers, covered, ranges, model="scripted-model"):
    return (request["model"] == model and request["ranges"] == ranges
            and request["observations"] == dict.fromkeys(covered, 1)
            and request["raw"] == dict.fromkeys(markers - covered, 1))


def ledger_checks(events, scenario, policy, rule):
    delayed = scenario in ("slow", "failed")
    count = 3 if delayed else 4
    turns = [f"{i:03d}" for i in range(1, count + 1)]
    yield commit_check(events, [f"OMFIX-A-{turn} Acknowledged." for turn in turns])
    mains = [e for e in events if e["kind"] == "memory_request" and e["role"] == "main"]
    ledgers = [e for e in events if e["kind"] == "ledger"]
    staged = [e for e in events if e["kind"] == "prepared"]
    if not delayed:
        early = [e for e in mains if e["turn"] in turns[:-1]]
        breach = any(e["observations"] or e["ranges"] for e in early)
        passed = False if breach else True if len(early) == count - 1 else None
        yield finding(EARLY, passed, early, [e["ranges"] for e in early],
                      "Check for a summary on each pre-activation request, including interrupted runs")
    if len(mains) != count or len(ledgers) != 1 or len(ledgers[0]["runtime"]) != count:
        yield finding(rule, None, events, None, "Missing dispatch, history or runtime measurement")
        return
    ledger, = ledgers
    final = mains[-1]
    runtime = ledger["runtime"]
    prefix = {"OMFIX-U-001", "OMFIX-A-001"}
    markers = set()
    raw_before = True
    for turn, request in zip(turns, mains):
        markers.add(f"OMFIX-U-{turn}")
        if request is not final:
            raw_before &= projection(request, markers, set(), [])
        markers.add(f"OMFIX-A-{turn}")
    sources = ledger["sources"]
    source_range = [0, sources.get("OMFIX-A-001")]
    valid = (raw_before and ledger["messages"] == len(markers) and set(sources) == markers
             and [e["turn"] for e in mains] == turns
             and all(row["complete"] and policy.items() <= row.items() for row in runtime))
    prior = markers - {f"OMFIX-{role}-{turns[-1]}" for role in "UA"}
    raw = sum(ledger["raw_tokens"].get(marker, 0) for marker in prior)
    threshold = policy["message_tokens"]
    backstop = threshold + (threshold + 4) // 5
    failed = scenario == "failed"
    covered = set() if failed else prefix
    ranges = [] if failed else [source_range]
    active = [row for row in ledger["observations"] if row["active"]]
    projected = projection(final, prior | {f"OMFIX-U-{turns[-1]}"}, covered, ranges)
    valid &= projected and [row["range"] for row in active] == ranges
    observed = dict(turn=final["turn"], request_id=final["request_id"], ranges=final["ranges"],
                    prior_raw_estimate=raw, history_budget=runtime[-1]["history_budget"], waited=runtime[-1]["waited"])
    if delayed:
        starts = [e for e in events if e["kind"] == "submit" and e["turn"] == turns[-1]]
        workers = [e for e in events if e["kind"] == "memory_request" and e["role"] == "observer"]
        finishes = [e for e in events if e["kind"] == "provider_finish" and e["role"] == "observer"]
        if not starts or not workers or not finishes or finishes[0]["finished_s"] is None:
            yield finding(rule, None, events, observed, "Unknown Observer completion or submission")
            return
        worker, finish = workers[0], finishes[0]
        valid &= (runtime[-1]["waited"] and backstop <= raw < runtime[-1]["history_budget"]
                  and worker["raw"] == dict.fromkeys(prefix, 1) and worker["request_id"] == finish["request_id"]
                  and worker["started_s"] < starts[0]["started_s"] < finish["finished_s"] <= final["started_s"]
                  and finish["error"] == failed and not finish["canceled"])
        yield finding(rule, valid, events, observed, "Check the delayed Provider outcome and the next actual projection")
    else:
        if len(staged) != 1:
            yield finding(rule, None, events, observed, "No unique staged range observed before the next request")
            return
        stage, = staged
        valid &= (not stage["active"] and stage["seq"] < mains[-2]["seq"] and stage["range"] == source_range
                  and stage["sources"] == dict.fromkeys(prefix, 1) and len(active) == 1
                  and active[0]["text_sha256"] == stage["text_sha256"])
        if scenario == "pressure":
            valid &= runtime[-1]["history_budget"] < raw < threshold
        else:
            valid &= threshold <= raw < backstop < runtime[-1]["history_budget"]
        yield finding(rule, valid, events, observed, "Compare the staged range to durable sources and actual dispatch")


def checks(packet, trial, events):
    for control, metadata, overrides, expected in boundary_configurations():
        name = f"{control}-{metadata['max_input_tokens']}"
        rows = [e for e in events if e.get("scenario") == name]
        yield commit_check(rows, packet.script["provider_replies"])
        measurements = [e for e in rows if e["kind"] == "boundary"]
        requests = [e for e in rows if e["kind"] == "memory_request"]
        row = measurements[0] if len(measurements) == 1 else None
        runtime = row and row["runtime"]
        passed = None
        if runtime and expected.keys() <= runtime.keys() and row["output_reserve"] is not None and requests:
            passed = (len(requests) == 1 and requests[0]["model"] == "scripted-model" and requests[0]["role"] == "main"
                      and row["control"] == control and row["overrides"] == overrides and runtime["complete"]
                      and model_budget(metadata, 4096).items() <= row.items()
                      and 0 < runtime["history_budget"] < row["derived_input"] and expected.items() <= runtime.items())
        yield finding(BOUNDARY, passed, rows, runtime, f"{control} at advertised input {metadata['max_input_tokens']}")
    for scenario, (policy, rule) in LEDGERS.items():
        yield from ledger_checks([e for e in events if e.get("scenario") == scenario], scenario, policy, rule)
