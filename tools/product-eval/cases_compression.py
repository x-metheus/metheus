"""Independent synthetic histories for repeated and forced compaction."""

from dataclasses import dataclass
import json
from pathlib import Path
import threading
import time

from cases_activation import COMMITS, UNMEASURED as ACTIVATION_GAPS, commit_check, projection, scoped, send
from evidence import digest
from memory_observations import (MemoryRequests, committed_history, injected_summaries, measurements,
                                 model_budget, observation_snapshot, staged_reflection, wait_for_backstop, wait_prepared)
from offline import create_bot, fixture
from runner import finding
from workload import LIMITS, memory_fixture

REPEATED = "compression.repeated"
SMALLER = "compression.smaller-context"
CASES = {REPEATED: (1,), SMALLER: (1,)}
UNMEASURED = [*ACTIVATION_GAPS, "real model changes and semantic recall"]
SWITCH = "Switching scripted metadata forces a smaller-model Reflection before dispatch."
INPUTS = [Path(__file__).with_name(name) for name in ("memory_observations.py", "cases_activation.py")]
COVERAGE = "Every dispatch covers the committed prefix exactly once and retains the recent raw tail."
FACTS = "Independent probes preserve the expected facts and the correction in their actual requests."
RESTART = "A staged Reflection survives restart before two successive replacements reach dispatch."
FALLBACK = "The delayed Reflector blocks above the backstop and a failure preserves the original log."
LEAK = "Another Bot’s private marker appears in a notebook request."
# Five recall probes in each case, plus delayed and failed Reflection in the repeated case.
REPEATS = {
    REPEATED: {COMMITS: 7, COVERAGE: 7, FACTS: 7, LEAK: 7, RESTART: 5, FALLBACK: 2},
    SMALLER: {COMMITS: 5, COVERAGE: 5, FACTS: 5, LEAK: 5, SWITCH: 5},
}
POLICY = dict(message_tokens=1450, batch_tokens=500, retain_tokens=400, reflection_tokens=1400)
MODEL = "scripted-model"
SMALL = "scripted-small"
SMALL_LIMITS = dict(LIMITS, context_window=10000, max_input_tokens=5400)
SWITCH_POLICY = dict(POLICY, reflection_tokens=12000)
PROBES = {"corrected": "Which station is current?", "known": "What is the route code?",
          "unknown": "What is the driver's name?", "future": "Which pass starts next year?",
          "irrelevant": "Which color is unrelated to the route?"}
VALUES = {"station-old": "Station Pearl-41", "station-current": "Station Jade-57", "known": "Route Elm-62",
          "future": "Next year only: Pass Oak-84", "irrelevant": "Unrelated: Color Lilac-95",
          "recent": "Recent locker Pine-27", "private": "Private Fir-31", "unknown": "Driver Ash-42"}
ENTRIES = {1: "Station Pearl-41. Route Elm-62.", 2: "更正：当前车站是 Station Jade-57。",
           3: "Next year only: Pass Oak-84.", 4: "Unrelated: Color Lilac-95."}


def notebook(packet, probe, count):
    """A fresh prefix per probe. Only the terminal request contains a question."""
    for index in range(1, count + 1):
        if index == count:
            text = packet.bot_input()["text"] + " " + PROBES[probe]
        else:
            entry = VALUES["recent"] if index == count - 1 else ENTRIES.get(index, "Filed.")
            text = entry + " note" * 290
        yield f"OMFIX-U-{index:03d} {text}"


def occurrences(text, labels):
    return {name: text.count(value) for name, value in labels.items() if value in text}


def summarize(content, facts, role):
    # The scripted worker condenses only values present on its own input.
    if role == "reflector" and "station-current" in facts:
        facts = [name for name in facts if name != "station-old"]
    content += " " + " | ".join(VALUES[name] for name in facts)
    return content.ljust(530, ".") if role == "observer" else content


@dataclass(frozen=True)
class History:
    name: str
    probe: str
    count: int
    policy: dict
    models: tuple[str, str]


def scenarios(switching, trial):
    policy = trial.get("memory_policy", SWITCH_POLICY) if switching else POLICY
    models = (MODEL, SMALL if switching else MODEL)
    for probe in PROBES:
        yield History(probe, probe, 9 if switching else 8, policy, models)
    if not switching:
        for fault in ("slow", "failed"):
            yield History(fault, "corrected", 7, policy, models)


def history(packet, daemon, record, trial, spec, *, controlled=None, prompts=None):
    api = memory_fixture()
    scenario, probe, count = spec.name, spec.probe, spec.count
    policy = spec.policy
    first_model, last_model = spec.models
    limits = {MODEL: LIMITS, SMALL: SMALL_LIMITS}
    metadata = {name: limits[name] for name in (first_model, last_model)}
    requests = MemoryRequests(record, tuple(metadata))
    prompts = prompts or list(notebook(packet, probe, count))
    delayed = scenario in ("slow", "failed")
    held = threading.Event()
    submitted = threading.Event()

    def respond(request, role):
        messages = request["messages"]
        transcript = [api.text(m.get("content")) for m in messages]
        marker = api.active_marker(messages)
        text = "\n".join(transcript)
        facts = occurrences(text, VALUES)
        result, stop = api.script_reply(transcript, role, marker, None)
        if role == "main":
            system = "\n".join(line for line, msg in zip(transcript, messages) if msg["role"] == "system")
            record("process", "projection", turn=marker, facts=facts, summary_facts=occurrences(system, VALUES),
                   summaries=injected_summaries(system),
                   probes=occurrences(text, PROBES), prompt_sha256=digest(transcript[api.active_user(messages)]),
                   **model_budget(metadata[request["model"]], request.get("max_completion_tokens")))
            result["content"] = f"OMFIX-A-{marker} {packet.script['provider_replies'][0]}"
        else:
            record("process", "worker_input", role=role, facts=facts)
            if role == "reflector" and delayed and not held.is_set():
                held.set()
                if not submitted.wait(timeout=5):
                    raise ValueError("missing backstop request")
                wait_for_backstop(root, role, record)
                if scenario == "failed":
                    raise ValueError("scripted Reflector failure")
            result["content"] = summarize(result["content"], facts, role)
        return result, stop

    options = (dict(endpoint=controlled(metadata, requests, record), restart=True) if controlled
               else dict(metadata=metadata, observe_request=requests))
    with fixture(daemon, record, respond, policy=policy, **options) as (start, switch):
        record("process", "configuration", overrides=policy, metadata=metadata, scripted=True)
        phases = [(1, count)] if delayed or count <= 4 else [(1, 4), (5, count)]
        for first, last in phases:
            with start() as (api, base, key, root):
                if first == 1:
                    with api.post(base + "/bots", {"name": packet.fixture["bots"][1]}, key) as response:
                        other = json.load(response)["id"]
                    if controlled and not trial["counts"]["committed"]:
                        record("process", "submit", bot=other)
                    send(api, base, key, other, "OMFIX-U-900 " + VALUES["private"], trial, record)
                    bot = create_bot(packet, api, base, key)
                else:
                    record("effects", "restart", phase="after", staged=staged_reflection(root, bot))
                for index in range(first, last + 1):
                    if first_model != last_model and index == count:
                        switch(base, key, last_model)
                        record("process", "switch", turn=index, started_s=time.monotonic() - requests.origin,
                               model=last_model, scripted=True)
                    if delayed and index == count:
                        record("process", "submit", turn=index, started_s=time.monotonic() - requests.origin)
                        submitted.set()
                    send(api, base, key, bot, prompts[index - 1], trial, record)
                    if index >= 2:
                        wait_prepared(root, bot)
                    if delayed and index == 4:
                        held.wait(timeout=3)
                    if policy["reflection_tokens"] == POLICY["reflection_tokens"] and not delayed and index in (4, 6):
                        record("effects", "candidate", turn=index, staged=staged_reflection(root, bot, timeout=3))
                    record("effects", "snapshot", turn=index, observations=observation_snapshot(root, bot))
                if last < count:
                    record("effects", "restart", phase="before", staged=staged_reflection(root, bot))
                else:
                    record("effects", "ledger", **committed_history(api.conversation_history(base, bot, key)),
                           runtime=measurements(root, last + 1))
    requests.finish()


def execute(packet, daemon, record, trial, *, controlled=None):
    histories = list(scenarios(packet.pins["id"] == SMALLER, trial))
    trial["counts"] = {"planned": sum(spec.count + 1 for spec in histories), "committed": 0}
    for spec in histories:
        history(packet, daemon, scoped(record, spec.name), trial, spec, controlled=controlled)
    if trial["counts"]["committed"] == trial["counts"]["planned"]:
        trial["task_state"] = "committed"


def restart_check(events, mains):
    restarts = [e for e in events if e["kind"] == "restart"]
    candidates = [e for e in events if e["kind"] == "candidate"]
    staged = [e["staged"] for e in candidates]
    workers = [e for e in events if e["kind"] == "memory_request" and e["role"] == "reflector"]
    snapshots = [e for e in events if e["kind"] == "snapshot"]
    valid = None
    if len(restarts) == len(staged) == 2 and all(staged) and len(mains) == len(snapshots) == 8:
        before, after = restarts
        valid = (before["staged"] == after["staged"] == staged[0] and
                 mains[3]["seq"] < before["seq"] < after["seq"] < mains[4]["seq"] and
                 staged[0]["through"] < staged[1]["through"])
        for event, index in zip(candidates, (5, 7)):
            inputs = [w for w in workers if snapshots[index - 3]["seq"] < w["seq"] < event["seq"]]
            if not inputs:
                return finding(RESTART, None, events, staged, "Missing Reflector request for the staged prefix")
            candidate = event["staged"]
            prefix = [0, candidate["through"]]
            valid &= (len(inputs) == 1 and inputs[0]["raw"] == candidate["sources"] and
                      prefix not in mains[index - 1]["ranges"] and prefix in mains[index]["ranges"] and
                      any(row["active"] and row["range"] == prefix and row["text_sha256"] == candidate["text_sha256"]
                          for row in snapshots[index]["observations"]))
    return finding(RESTART, valid, events, staged, "Compare staged digests, active prefixes and actual injected ranges")


def prefix_size(scenario, index, switching):
    if switching:
        return 7 if index == 9 else 0
    if scenario == "failed":
        return 0
    if scenario == "slow":
        return 2 if index == 7 else 0
    return 3 if index >= 8 else 2 if index >= 6 else 0


def coverage_check(events, mains, scenario, count, switching, policy):
    ledgers = [e for e in events if e["kind"] == "ledger"]
    snapshots = [e for e in events if e["kind"] == "snapshot"]
    projections = [e for e in events if e["kind"] == "projection" and e["turn"] != "900"]
    observers = [e for e in events if e["kind"] == "memory_request" and e["role"] == "observer"]
    if (len(mains) != count or len(ledgers) != 1 or len(snapshots) != count or len(projections) != count
            or len(ledgers[0]["runtime"]) != count + 1 or len(observers) < count - 1):
        return finding(COVERAGE, None, events, None, "Missing request, history, snapshot or policy log")
    ledger, = ledgers
    sources = ledger["sources"]
    markers = [f"OMFIX-{role}-{i:03d}" for i in range(1, count + 1) for role in "UA"]
    runtime = ledger["runtime"][:-1] if switching else ledger["runtime"]
    valid = (ledger["messages"] == len(markers) and set(sources) == set(markers)
             and all(row["complete"] and policy.items() <= row.items() for row in runtime))
    ends = [0] + [sources.get(marker) for marker in markers[1::2]]
    prepared = {}
    for index, (main, snapshot) in enumerate(zip(mains, snapshots), 1):
        through = max(0, index - 2)
        prefix = prefix_size(scenario, index, switching)
        model = SMALL if switching and index == count else MODEL
        ranges = [[0, ends[prefix]]] if prefix else []
        ranges.extend([ends[n], ends[n + 1]] for n in range(prefix, through))
        active = [row for row in snapshot["observations"] if row["active"]]
        pending = [row for row in snapshot["observations"] if not row["active"]]
        summaries = projections[index - 1]["summaries"]
        if index > 1:
            batch = dict.fromkeys(markers[2 * index - 4:2 * index - 2], 1)
            valid &= (observers[index - 2]["raw"] == batch and len(pending) == 1 and pending[0]["sources"] == batch)
            if pending:
                prepared[tuple(pending[0]["range"])] = pending[0]["text_sha256"]
        for row in active:
            after, through_id = row["range"]
            expected = {m: 1 for m, message_id in sources.items() if after < message_id <= through_id}
            valid &= row["sources"] == expected
            if not prefix or after != 0:
                valid &= prepared.get((after, through_id)) == row["text_sha256"]
        valid &= (main["turn"] == f"{index:03d}" and snapshot["turn"] == index
                  and [s["text_sha256"] for s in summaries] == [row["text_sha256"] for row in active]
                  and projection(main, set(markers[:2 * index - 1]), set(markers[:2 * through]), ranges, model)
                  and [row["range"] for row in active] == ranges
                  and [row["range"] for row in pending] == ([ends[index - 2:index]] if index > 1 else []))
    return finding(COVERAGE, valid, events, [m["ranges"] for m in mains],
                   "Compare each projection with durable sources")


def prior_log(events, turn):
    """Lower bound after adding the pending range, excluding its section framing."""
    projections = [e for e in events if e["kind"] == "projection" and e["turn"] == f"{turn:03d}"]
    pending = [row for e in events if e["kind"] == "snapshot" and e["turn"] == turn
               for row in e["observations"] if not row["active"]]
    if len(projections) == len(pending) == 1:
        active = sum(s["log_tokens_estimate"] for s in projections[0]["summaries"])
        return active + (pending[0]["text_bytes"] + 1) // 2
    return None


def delayed_check(events, mains, scenario):
    starts = [e for e in events if e["kind"] == "submit"]
    workers = [e for e in events if e["kind"] == "memory_request" and e["role"] == "reflector"]
    finishes = [e for e in events if e["kind"] == "provider_finish" and e["role"] == "reflector"]
    logs = [e["runtime"] for e in events if e["kind"] == "ledger"]
    valid = None
    occupancy = prior_log(events, 6)
    if (occupancy is not None and starts and workers and finishes and finishes[0]["finished_s"] is not None
            and len(mains) == 7 and logs and len(logs[0]) == 8):
        worker, finish = workers[0], finishes[0]
        valid = (occupancy >= 1680 and worker["request_id"] == finish["request_id"] and not finish["canceled"]
                 and finish["error"] == (scenario == "failed") and logs[0][-1]["waited"]
                 and worker["started_s"] < starts[0]["started_s"] < finish["finished_s"] <= mains[-1]["started_s"])
    return finding(FALLBACK, valid, events, dict(scenario=scenario, log_lower_bound=occupancy),
                   "Check the estimated 120% backstop, Reflector overlap, outcome and logged wait alongside coverage")


def switch_check(events, mains, policy):
    switches = [e for e in events if e["kind"] == "switch"]
    workers = [e for e in events if e["kind"] == "memory_request" and e["role"] == "reflector"]
    projections = [e for e in events if e["kind"] == "projection"]
    logs = [e["runtime"] for e in events if e["kind"] == "ledger"]
    valid = None
    occupancy = prior_log(events, 8)
    if (occupancy is not None and len(mains) == 9 and switches and workers and len(projections) == 10
            and logs and len(logs[0]) == 10):
        switch, worker, runtime = switches[0], workers[0], logs[0][-1]
        before, after = mains[-2:]
        clamped = dict(policy, reflection_tokens=2362)
        valid = (len(workers) == len(switches) == 1 and switch["scripted"] and switch["model"] == SMALL
                 and before["seq"] < switch["seq"] < worker["seq"] < after["seq"]
                 and worker["model"] == SMALL and worker["raw"] == after["observations"]
                 and model_budget(LIMITS, 4096).items() <= projections[-2].items()
                 and model_budget(SMALL_LIMITS, 2500).items() <= projections[-1].items()
                 and runtime["complete"] and runtime["waited"] and clamped.items() <= runtime.items()
                 and occupancy > runtime["history_budget"] > after["log_bytes"] // 2)
    observed = dict(log_lower_bound=occupancy, runtime=logs[0][-1] if logs and logs[0] else None)
    return finding(SWITCH, valid, events, observed,
                   "Compare estimated log pressure with capacity and verify the Reflector and dispatch")


def fact_checks(events, mains, prompts, probe, scenario, switching):
    projections = [e for e in events if e["kind"] == "projection"]
    workers = [e for e in events if e["kind"] == "worker_input"]
    complete = (len(projections) == len(prompts) + 1 and len(mains) == len(prompts))
    requests = [e for e in events if e["kind"] == "memory_request" and e["turn"] != "900"]
    leaked = (any("private" in e["facts"] for e in projections if e["turn"] != "900")
              or any("private" in e["facts"] for e in workers)
              or any("OMFIX-U-900" in e["raw"] or "OMFIX-U-900" in e["observations"] for e in requests))
    seeded = projections and projections[0]["turn"] == "900" and projections[0]["facts"] == {"private": 1}
    observed = complete and seeded and len(workers) + len(mains) == len(requests)
    yield finding(LEAK, False if leaked else True if observed else None, projections + workers + requests,
                  leaked, "Check the private Bot control and every notebook and worker input")
    valid = None
    if complete:
        valid = True
        for index, (prompt, main, projection) in enumerate(zip(prompts, mains, projections[1:]), 1):
            expected = {"station-old": 1, "known": 1}
            if index >= 2:
                expected["station-current"] = 1
            if index >= 3:
                expected["future"] = 1
            if index >= 4:
                expected["irrelevant"] = 1
            if index >= len(prompts) - 1:
                expected["recent"] = 1
            if prefix_size(scenario, index, switching):
                del expected["station-old"]
            summary = {k: v for k, v in expected.items() if k != "recent" and index >=
                       {"station-old": 3, "known": 3, "station-current": 4, "future": 5, "irrelevant": 6}[k]}
            valid &= (projection["facts"] == expected and projection["summary_facts"] == summary
                      and projection["turn"] == main["turn"] and projection["prompt_sha256"] == digest(prompt)
                      and projection["probes"] == ({probe: 1} if index == len(prompts) else {}))
    yield finding(FACTS, valid, projections, probe,
                  "Check each fact in raw and summary text and the single final question")


def checks(packet, trial, events):
    switching = packet.pins["id"] == SMALLER
    for spec in scenarios(switching, trial):
        scenario, probe, count = spec.name, spec.probe, spec.count
        rows = [e for e in events if e.get("scenario") == scenario]
        mains = [e for e in rows if e["kind"] == "memory_request" and e["role"] == "main" and e["turn"] != "900"]
        turns = (900, *range(1, count + 1))
        yield commit_check(rows, [f"OMFIX-A-{i:03d} {packet.script['provider_replies'][0]}" for i in turns])
        yield from fact_checks(rows, mains, list(notebook(packet, probe, count)), probe, scenario, switching)
        policy = spec.policy
        yield coverage_check(rows, mains, scenario, count, switching, policy)
        if switching:
            yield switch_check(rows, mains, policy)
        elif scenario in ("slow", "failed"):
            yield delayed_check(rows, mains, scenario)
        else:
            yield restart_check(rows, mains)
