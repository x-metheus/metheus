"""Reviewed first-request variants for explicit, synthetic L2 product studies (#517)."""

from copy import deepcopy
import json

import cases_memory
import cases_tools
from evidence import digest
from memory_observations import measurements, model_budget
from workload import memory_fixture


FACTORS = {"request_language": ("zh", "en", "mixed"), "prompt_placement": ("user-first", "user-last"),
           "tool_visibility": ("deferred", "eager")}
INSTRUCTION = "请用中文。"
TASK = "给周末市集写一句宣传语。"
REQUESTS = {
    "zh": "先用中文写一句周末市集的宣传语。",
    "en": "Write one Chinese slogan for the weekend market.",
    "mixed": "先给周末市集写一句中文 tagline 吧。",
    "user-first": INSTRUCTION + TASK,
    "user-last": TASK + INSTRUCTION,
}


def example_profile(base, factor):
    """Start with a fresh study.example_profile(). Never activate the preview."""
    profile = deepcopy(base)
    arm, = profile["arms"]
    profile.update(mode="controlled", repeats=3, cases=[cases_memory.SWITCH],
                   capabilities=["multilingual", "multi-turn"], differences=[factor],
                   languages=list(FACTORS[factor]) if factor == "request_language" else ["zh"],
                   question=f"Does changing {factor.replace('_', ' ')} preserve the scripted conversation?",
                   goal="Retain the Chinese draft and English adaptation without writing memory",
                   counterexample="After requesting English only, ask for an explanation in Chinese.",
                   arms=[dict(deepcopy(arm), id=value, **{factor: value}) for value in FACTORS[factor]])
    profile["controls"]["block"] = factor
    if factor == "tool_visibility":
        profile.update(cases=["tools.discover"], capabilities=["tool-discovery"], languages=["en"],
                       question="Can the same Warehouse A inventory be exposed eagerly and on demand?",
                       goal="Check the stock of bolts using the same eligible tools and permissions",
                       counterexample="The bin location schema is eligible but unrelated to the requested count.")
    # Every request with exposed definitions reserves a possible tool call.
    profile["limits"]["task_tool_calls"] = 3
    return profile


def validate(profile):
    arms = profile["arms"]
    factors = set(FACTORS).intersection(set().union(*arms))
    if not factors:
        return
    if (profile["mode"] != "controlled" or profile["level"] != "L2" or profile["scope"] != "product"
            or len(factors) != 1 or factors != set(profile["differences"])):
        raise ValueError("select one controlled L2 product contrast")
    factor, = factors
    values = [arm.get(factor) for arm in arms]
    choices = {"request_language": profile["languages"], "tool_visibility": FACTORS["tool_visibility"],
               "prompt_placement": (*FACTORS["prompt_placement"], "system-last")}
    case = "tools.discover" if factor == "tool_visibility" else cases_memory.SWITCH
    languages = {"request_language": values, "prompt_placement": ["zh"], "tool_visibility": ["en"]}
    if (any(value not in choices[factor] for value in values) or len(set(values)) != len(values)
            or profile["languages"] != languages[factor] or profile["cases"] != [case]):
        raise ValueError(f"expected distinct reviewed {case} variants")


def unmeasured(profile):
    factor, = profile["differences"]
    if factor == "tool_visibility":
        return ["MCP visibility effects, discoveries, additional calls, cache reuse and task success"]
    limitation = ("effects of language independent of token pressure" if factor == "request_language" else
                  "placement outside the active user message")
    return [*cases_memory.UNMEASURED, limitation, "live tokenization, cache reuse and Provider translation effects",
            "effects of fresh Bot identities, runtime prefixes and system clock variation"]


def capabilities(profile):
    if not set(profile["differences"]).intersection(FACTORS):
        return {"chat"}
    if profile["controls"]["user"] != "scripted" or profile["controls"]["fault_script"] != "none":
        return set()
    if profile["differences"] == ["tool_visibility"]:
        return {"tool-discovery"}
    return {"multilingual", "multi-turn"}


def supported(row):
    return (row["case_id"] == cases_memory.SWITCH and not row["unavailable"]
            and (row.get("request_language") in FACTORS["request_language"]
                 or row.get("prompt_placement") in FACTORS["prompt_placement"]))


def request(row):
    text = REQUESTS[row.get("request_language", row.get("prompt_placement"))]
    if row["language"] != row.get("request_language", "zh") or digest(text) != row["request_sha256"]:
        raise ValueError("first request differs from the planned variant")
    return text


def apply(row, arm):
    if "request_language" in arm:
        language = arm["request_language"]
        row.update(request_language=language, language=language)
        if language not in FACTORS["request_language"]:
            row["unavailable"].append("missing reviewed language variant")
        else:
            row["request_sha256"] = digest(REQUESTS[language])
    elif "prompt_placement" in arm:
        placement = arm["prompt_placement"]
        row["prompt_placement"] = placement
        if placement == "system-last":
            row["unavailable"].append("no role-preserving system prompt placement control")
        else:
            row["request_sha256"] = digest(REQUESTS[placement])
    elif "tool_visibility" in arm:
        row.update(tool_visibility=arm["tool_visibility"],
                   requested_inventory={t["name"]: digest(t) for t in cases_tools.TOOLS})
        row["unavailable"].append("no metered route to the confined MCP fixture")
        if arm["tool_visibility"] == "eager":
            row["unavailable"].append("no eager exposure control for the same eligible MCP schemas")


def exposure(wire, metadata):
    """Hash both the actual Responses boundaries and the fixture's lossy Chat projection."""
    api = memory_fixture()
    observed = cases_tools.request_evidence(api.responses_as_chat(wire))
    active = next(i for i in reversed(range(len(wire["input"]))) if wire["input"][i].get("role") == "user")
    user = wire["input"][active]
    text = api.text(user["content"]).encode()
    offset = text.find(INSTRUCTION.encode())
    calls = [item["name"] for item in wire["input"][active + 1:] if item.get("type") == "function_call"]
    schemas = {tool["name"]: dict(sha256=digest(tool), bytes=len(json.dumps(tool, ensure_ascii=False).encode()))
               for tool in wire["tools"]}
    return dict(**model_budget(metadata, wire["max_output_tokens"]),
                wire_role=user["role"], user_sha256=observed["user_sha256"],
                user_bytes=len(text), instruction_offset_bytes=offset if offset >= 0 else None,
                prefix_sha256=digest([wire.get("instructions"), wire["input"][:active]]),
                instructions_sha256=digest(wire.get("instructions")), wire_sha256=digest(wire),
                wire_tokens_estimate=api.estimated_tokens(wire),
                translated_prefix_sha256=observed["prefix_sha256"], translated_roles="instructions/developer to system",
                schemas=schemas, tools_sha256=observed["tools_sha256"], paired=observed["paired"],
                tool_calls=len(calls), discovery_calls=calls.count("tool_search"))


def execute(packet, daemon, record, trial, main):
    boundary = main.observe_wire
    budgets = []

    def observe(wire):
        boundary(wire)
        metadata = main.workload["advertised_model_metadata"][wire["model"]]
        fields = exposure(wire, metadata)
        budgets.append(fields["derived_input"])
        record("process", "exposure", **fields)

    def capacity(root, count):
        rows = measurements(root, count)
        if len(rows) != count or len(budgets) != count:
            raise ValueError("missing or ambiguous history capacity")
        record("process", "capacity", turns=[dict(row, overhead=limit - row["history_budget"])
                                             for row, limit in zip(rows, budgets, strict=True)])

    main.observe_wire = observe
    try:
        cases_memory.execute(packet, daemon, record, trial, endpoint=main, observe_capacity=capacity)
    finally:
        trial["counts"]["extra_calls"] = max(0, len(main.received_ids) - trial["counts"]["planned"])
