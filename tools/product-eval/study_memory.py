"""Opt-in synthetic notebook treatments for the controlled study dispatcher."""

from collections import Counter
from copy import deepcopy
from functools import partial
import re
import time
from uuid import uuid4

import budget
import cases_activation as activation
import cases_compression as notebook
from evidence import digest
from memory_observations import boundary_configurations, model_budget
import metering
import runner
from workload import LIMITS, memory_fixture


CAPABILITIES = {"observation", "reflection", "model-switch"}
PERMISSIONS = {
    "main": (["synthetic-messages", "synthetic-memory"], ["test-home-writes"]),
    "observation": (["synthetic-messages", "synthetic-memory"], []),
    "reflection": (["synthetic-memory"], []),
}


def example_profile():
    """Return a model-free paired batch comparison. Activation stays with study.run."""
    import study
    profile = study.example_profile()
    profile.update(run_id="notebook-" + uuid4().hex, cases=[notebook.SMALLER],
                   capabilities=sorted(CAPABILITIES), mode="controlled", repeats=3,
                   question="Does a larger Observation batch preserve coverage at a smaller context switch?",
                   goal="Preserve the corrected station, source ranges and recent raw tail",
                   counterexample="A marked prefix is lost or duplicated after switching",
                   differences=["memory_policy.batch_tokens"])
    profile["controls"].update(block="notebook", memory="notebook-switch")
    arm = profile["arms"][0]
    arm["memory_policy"] = notebook.SWITCH_POLICY.copy()
    main = arm["roles"]["main"]
    main["output_tokens"] = LIMITS["max_output_tokens"]
    profile["recipients"] = {}
    for role, (data, effects) in PERMISSIONS.items():
        arm["roles"][role] = dict(main, recipient=role)
        profile["recipients"][role] = dict(endpoint="https://simulator.invalid/v1", account="synthetic",
                                           data=data.copy(), effects=effects.copy())
    other = deepcopy(arm)
    other["id"] = "B"
    other["memory_policy"]["batch_tokens"] = 600
    profile["arms"].append(other)
    profile["limits"].update(spend_nanos=10_000_000_000, requests=700, tokens=5_000_000,
                             input_tokens=4_500_000, output_tokens=500_000, turns=350,
                             tool_calls=350, retries=600, concurrency=3, task_turns=60, task_tool_calls=60)
    return profile


def matrix_profile():
    """One diagnostic row, including the pinned five-probe switch and matched controls."""
    profile = example_profile()
    profile.update(mode="diagnostic", repeats=1, arms=profile["arms"][:1], differences=[], counterexample=None,
                   question="Which sources and facts reach dispatch across context and policy controls?")
    profile["controls"]["memory"] = "notebook-matrix"
    profile["limits"].update(task_turns=200, task_tool_calls=200, task_seconds=300)
    return profile


def authorize(profile):
    controls = profile["controls"]
    if controls["memory"] == "notebook-matrix" and (profile["mode"] != "diagnostic"
            or profile["arms"][0]["memory_policy"] != notebook.SWITCH_POLICY):
        raise budget.Refused("the diagnostic matrix requires the pinned switch policy")
    if (set(profile["capabilities"]) != CAPABILITIES
            or controls["memory"] not in ("notebook-switch", "notebook-matrix") or controls["user"] != "scripted"
            or controls["fault_script"] != "none" or "wire_limits" in controls
            or any(not field.startswith("memory_policy.") for field in profile["differences"])):
        raise budget.Refused("unsupported notebook combination")
    for arm in profile["arms"]:
        roles = arm["roles"]
        if (roles.keys() != PERMISSIONS.keys() or len({r["recipient"] for r in roles.values()}) != len(roles)
                or any(r["output_tokens"] != LIMITS["max_output_tokens"] for r in roles.values())):
            raise budget.Refused("expected distinct notebook recipients and pinned output ceilings")


def unavailable(row):
    if row["case_id"] != notebook.SMALLER or row["language"] != "en":
        return ["missing reviewed notebook case or language"]
    policy = row["memory_policy"]
    if policy not in (notebook.SWITCH_POLICY, dict(notebook.SWITCH_POLICY, batch_tokens=600)):
        return ["unsupported notebook thresholds"]
    return []


def endpoint(context, metadata, requests, record):
    """Capture only admitted requests, with the same source markers as the offline Provider."""
    meter = metering.Meter(context.ledger, context.planned["trial_id"])
    meter.workload = dict(model=next(iter(metadata)), advertised_model_metadata=metadata)
    api = memory_fixture()

    def observe(wire, request, kind, attempt_id):
        messages = request["messages"]
        transcript = [api.text(m.get("content")) for m in messages]
        system = "\n".join(line for line, msg in zip(transcript, messages) if msg["role"] == "system")
        sections = re.findall(r"<observational_memory(?:\s[^>]*)?>.*?</observational_memory>", system, re.S)
        index = api.active_user(messages)
        role = {"main": "main", "observer": "observation", "reflector": "reflection"}[kind]
        settings, _ = context.ledger.route(meter.trial_id, role)
        record("process", "recipient", attempt_id=attempt_id, role=role, recipient=settings["recipient"],
               model=wire["model"], output_tokens=wire["max_output_tokens"], temperature=wire.get("temperature"))
        call = dict(kind=kind, turn=api.active_marker(messages), model=wire["model"], attempt_id=attempt_id,
                    started=time.monotonic(), finished=None,
                    observation_ranges=[[int(a or 0), int(b)] for b, a in api.COVERAGE.findall(system)],
                    raw=dict(api.raw_sources("offline", transcript, messages)),
                    observations=dict(Counter(api.SOURCE.findall(system))),
                    raw_history_bytes=sum(len(line.encode()) for line, msg in
                                          zip(transcript[:index], messages[:index]) if msg["role"] != "system"),
                    observation_section_bytes=sum(len(section.encode()) for section in sections),
                    wire_input_tokens_estimate=api.estimated_tokens(wire))
        requests("request", call)
        return call

    meter.observe_memory = observe
    return meter


def execute(context, module, packet, daemon, record, trial):
    if module is not notebook or unavailable(context.planned):
        raise runner.Unavailable("unsupported controlled memory case")
    controlled = partial(endpoint, context)
    notebook.execute(packet, daemon, record, trial, controlled=controlled)
    if context.controls["memory"] != "notebook-matrix":
        return
    trial["task_state"] = "unresolved"
    extras = list(controls())
    boundaries = list(boundary_configurations())
    trial["counts"]["planned"] += len(boundaries) + sum(count + 1 for _, _, _, _, count in extras)
    for name, metadata, overrides, _ in boundaries:
        scoped = activation.scoped(record, f"{name}-{metadata['max_input_tokens']}")
        activation.boundary(packet, daemon, scoped, trial, name, metadata, overrides, controlled=controlled)
    for name, policy, models, probe, count in extras:
        # Truncate the same nine-turn fixture. Never shift a recent entry forward to fill a short prefix.
        full = list(notebook.notebook(packet, probe, 9))
        prompts = full[:count - 1] + [full[-1].replace("OMFIX-U-009", f"OMFIX-U-{count:03d}", 1)]
        notebook.history(packet, daemon, activation.scoped(record, name), trial, name, probe, count,
                         controlled=controlled, policy=policy, models=models, prompts=prompts)
    if trial["counts"]["planned"] == trial["counts"]["committed"]:
        trial["task_state"] = "committed"


def controls():
    large, small = notebook.MODEL, notebook.SMALL
    fixed = (large, large)
    for name, models in (("large", fixed), ("small", (small, small)), ("down", (large, small)), ("up", (small, large))):
        yield name, notebook.POLICY, models, "corrected", 9
    for name, setting in (("raw", dict(message_tokens=1500)), ("batch", dict(batch_tokens=600)),
                          ("tail", dict(retain_tokens=450)), ("reflection", dict(reflection_tokens=12000))):
        yield name, dict(notebook.POLICY, **setting), fixed, "corrected", 9
    # Place the raw threshold between two and three full entries so preparation precedes inclusion.
    for name, count in (("before-preparation", 2), ("prepared", 3), ("included", 4), ("restarted", 5)):
        yield name, dict(notebook.SWITCH_POLICY, message_tokens=1800), fixed, "known", count


def _policy(runtime):
    return {key: runtime.get(key) for key in notebook.POLICY}


def _history(rows, policy, models, probe, count):
    """Join actual requests to earlier staging, committed sources and effective settings."""
    mains = [e for e in rows if e["kind"] == "memory_request" and e["role"] == "main" and e["turn"] != "900"]
    projections = [e for e in rows if e["kind"] == "projection" and e["turn"] != "900"]
    snapshots = [e for e in rows if e["kind"] == "snapshot"]
    ledgers = [e for e in rows if e["kind"] == "ledger"]
    replies = [e for e in rows if e["kind"] == "turn"]
    if (len(ledgers) != 1 or len(ledgers[0]["runtime"]) != count + 1 or len(replies) != count + 1
            or any(len(items) != count for items in (mains, projections, snapshots))):
        return None
    ledger, = ledgers
    runtime = ledger["runtime"][1:]  # The private Bot is measured separately.
    loss, duplicates, drift, failures = [], [], [], []
    if not all(r["committed"] for r in replies) or ledger["messages"] != count * 2:
        failures.append("commits")
    if any("private" in e["facts"] for e in rows if e["kind"] == "worker_input"):
        failures.append("private worker input")
    prepared = {}
    for turn, (main, projection, snapshot, log) in enumerate(zip(mains, projections, snapshots, runtime), 1):
        model = models[1] if turn == count else models[0]
        small = model == notebook.SMALL
        expected = model_budget(notebook.SMALL_LIMITS if small else LIMITS, 2500 if small else 4096)
        effective = dict(policy, reflection_tokens=min(policy["reflection_tokens"], expected["derived_input"] // 2))
        if (not log["complete"] or effective != _policy(log) or main["model"] != model
                or not expected.items() <= projection.items()):
            drift.append(turn)
        markers = {f"OMFIX-{role}-{index:03d}" for index in range(1, turn + 1)
                   for role in ("UA" if index < turn else "U")}
        actual = Counter(main["raw"]) + Counter(main["observations"])
        loss.extend([turn, m] for m in sorted(markers - actual.keys()))
        duplicates.extend([turn, m] for m in sorted(actual) if actual[m] > 1)
        active = [o for o in snapshot["observations"] if o["active"]]
        if (actual.keys() - markers or not markers <= ledger["sources"].keys()
                or main["ranges"] != [o["range"] for o in active]
                or [s["text_sha256"] for s in projection["summaries"]] != [o["text_sha256"] for o in active]):
            failures.append(f"source projection {turn}")
        for entry in active:
            after, through = entry["range"]
            sources = {m: 1 for m, key in ledger["sources"].items() if after < key <= through}
            if sources != entry["sources"]:
                failures.append(f"source range {turn}")
        for entry in snapshot["observations"]:
            if not entry["active"] and turn < count:
                prepared[entry["text_sha256"]] = entry["range"]
        if (projection["probes"] != ({probe: 1} if turn == count else {})
                or {"unknown", "private"} & projection["facts"].keys()):
            failures.append(f"probe isolation {turn}")
    final = projections[-1]
    expected_facts = {name: 1 for start, name in ((2, "known"), (3, "station-current"),
                                                 (4, "future"), (5, "irrelevant"), (9, "recent")) if count >= start}
    # The Observer retains the obsolete value until a scripted Reflection replaces it.
    if count < 9 or (policy == notebook.SWITCH_POLICY and models[1] == notebook.MODEL):
        expected_facts["station-old"] = 1
    if final["facts"] != expected_facts:
        failures.append("fact retention")
    switched = [e["turn"] for e in rows if e["kind"] == "switch"]
    restarted = any(e["kind"] == "restart" and e["phase"] == "after" for e in rows)
    if switched != ([count] if models[0] != models[1] else []) or restarted != (count > 4):
        failures.append("checkpoint")
    if count < 9:
        matched = any(prepared.get(s["text_sha256"]) in mains[-1]["ranges"] for s in final["summaries"])
        if (bool(prepared) != (count >= 3) or bool(mains[-1]["ranges"]) != (count >= 4)
                or matched != (count >= 4) or any(m["ranges"] for m in mains[:3])):
            failures.append("preparation or activation")
    return dict(history_sha256=digest([p["prompt_sha256"] for p in projections[:-1]]),
                policy=_policy(runtime[0]), final_policy=_policy(runtime[-1]),
                capacities=[p["derived_input"] for p in projections[-2:]], switched=switched,
                prepared=bool(prepared), injected=bool(mains[-1]["ranges"]), restarted=restarted,
                waits=[i for i, log in enumerate(runtime, 1) if log["waited"]],
                evidence=mains[-1]["seq"], facts=final["facts"], loss=loss, duplicates=duplicates,
                drift=drift, failures=failures)


def observations(row, events, matrix):
    """Report controls separately from the unchanged five-probe Core rubric."""
    scenarios, missing, failed = {}, [], []
    histories = [(probe, row["memory_policy"], (notebook.MODEL, notebook.SMALL), probe, 9)
                 for probe in notebook.PROBES]
    if matrix:
        histories.extend(controls())
        for label, metadata, overrides, expected in boundary_configurations():
            name = f"{label}-{metadata['max_input_tokens']}"
            entries = [e for e in events if e.get("scenario") == name and e["kind"] == "boundary"]
            if len(entries) != 1 or not entries[0]["runtime"]:
                missing.append(name)
                continue
            entry, = entries
            policy = _policy(entry["runtime"])
            if (policy != expected or entry["overrides"] != overrides or not entry["runtime"]["complete"]
                    or not model_budget(metadata, 4096).items() <= entry.items()):
                failed.append(name)
            scenarios[name] = dict(policy=policy, derived_input=entry["derived_input"], evidence=entry["seq"])
    for name, policy, models, probe, count in histories:
        details = _history([e for e in events if e.get("scenario") == name], policy, models, probe, count)
        if details is None:
            missing.append(name)
            continue
        scenarios[name] = details
        if any(details[k] for k in ("loss", "duplicates", "drift", "failures")):
            failed.append(name)
    if len({s["history_sha256"] for s in scenarios.values() if s.get("capacities") and "recent" in s["facts"]}) > 1:
        failed.append("mismatched notebook prefixes")
    attempts = [e for e in events if e["kind"] == "attempt"]
    settled = [e for e in attempts if e["status"] == "settled"]
    received = Counter(e["attempt_id"] for e in events if e["kind"] == "memory_request")
    if len(settled) != len(attempts) or Counter(e["attempt_id"] for e in settled) != received:
        missing.append("simulated billing coverage")
    return dict(scenarios=scenarios, missing=missing, failed=failed, causal_attribution=False,
                billing=dict(simulated=True, attempts=len(attempts), settled=len(settled),
                             roles=dict(Counter(e["role"] for e in settled)),
                             known_nanos=sum(e["known_nanos"] for e in settled)),
                unknown=["direct policy input", "worker internals", "wait duration and trigger", "live quality and billing"])
