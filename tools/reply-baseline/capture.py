#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["tiktoken==0.14.0"]
# ///
"""Replay the pinned Bot reply baseline or compare catalog lookup costs at a commit."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

import tiktoken


HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
REVISION = "9dcb80b762467bb927aaa493520beda6353cbad3"
TEST = "scheduled_tasks::baseline::replay"
ENCODING = tiktoken.get_encoding("o200k_base")


def replay(work, revision, lookup_costs):
    archive = work / "source.tar"
    source = work / "source"
    source.mkdir()
    subprocess.run(["git", "--no-replace-objects", "archive", "--format=tar", revision,
                    "-o", archive], cwd=ROOT, check=True)
    subprocess.run(["tar", "-xf", archive, "-C", source], check=True)
    tests = source / "apps/agent-daemon/tests/conversation"
    for filename in ("replay.rs", "scenarios.json"):
        shutil.copyfile(HERE / filename, tests / filename)
    if lookup_costs:
        scenarios = tests / "scenarios.json"
        cases = [case for case in json.loads(scenarios.read_bytes())
                 if case["id"] in ("channels", "read-only-trend")]
        # Keep the lookup and evidence fixed. #376 requires a bound Table for show_card.
        catalog = source / "crates/daemon-core/src/cards/metheus-v1.json"
        if catalog.exists() and "columns" in json.loads(catalog.read_bytes())["components"]["Table"]["required"]:
            trend = next(case for case in cases if case["id"] == "read-only-trend")
            card = next(step["args"] for step in trend["steps"] if step["tool"] == "show_card")
            table = card["components"][0]["properties"]
            headers = table.pop("headers")
            card["data"]["weeks"] = [dict(zip(headers, row, strict=True)) for row in table["rows"]]
            table["columns"] = [{"field": key, "label": key} for key in headers]
            table["rows"] = {"@path": "/weeks"}
        scenarios.write_text(compact(cases), encoding="utf-8")
    with (tests / "scheduled_tasks.rs").open("a") as modules:
        modules.write('\n#[path = "replay.rs"]\nmod baseline;\n')

    env = {k: v for k, v in os.environ.items() if not k.startswith(
        ("METHEUS_", "ANTHROPIC_", "OPENAI_"))}
    env.update(METHEUS_CONVERSATION_CAPTURE_DIR=str(work), TZ="UTC",
               CARGO_BUILD_BUILD_DIR=str(ROOT / "target/reply-baseline-build"),
               CARGO_PROFILE_TEST_DEBUG="0", CARGO_INCREMENTAL="0")
    env.setdefault("CARGO_BUILD_JOBS", "2")
    subprocess.run(["cargo", "test", "--locked", "-p", "metheus-agent-daemon",
                    "--no-default-features", "--test", "conversation", TEST, "--", "--exact"],
                   cwd=source, env=env, check=True)


def compact(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"), sort_keys=True)


def size(text):
    return {"bytes": len(text.encode()), "estimated_tokens": len(ENCODING.encode_ordinary(text))}


def digest(data):
    return hashlib.sha256(data).hexdigest()


def measure(call, definitions, profiles):
    body = call["body"]
    if (call["path"], call["kind"], body["model"]) != ("/v1/chat/completions", "completion", "gpt-4.1-mini"):
        raise ValueError("Unexpected Provider, model or observer traffic")
    tools = body["tools"]
    settings = {k: v for k, v in body.items() if k not in ("messages", "tools", "prompt_cache_key")}
    settings["has_prompt_cache_key"] = "prompt_cache_key" in body
    key = digest(compact([settings, tools]).encode())[:12]
    if key not in profiles:
        definitions[key] = tools
        profiles[key] = {
            "settings": settings,
            "tools": [tool["function"]["name"] for tool in tools],
            "definitions_sha256": digest(compact(tools).encode()),
            "definitions": size(compact(tools)),
        }
    return {"profile": key, "input": size(compact(body))}


def summarize(case, observation, calls, definitions, profiles):
    steps = []
    for index, step in enumerate(case["steps"]):
        if index in observation["deferred"]:
            steps.append({"tool": "tool_search", "args": {"query": step["tool"], "source": "builtin"}})
        steps.append(step)
    retries = len(calls) - len(steps) - 1
    if retries != int(case.get("inject_server_error", False)) or case["id"] != observation["id"]:
        raise ValueError(f"Unexpected request sequence for {case['id']}")
    requests = [measure(call, definitions, profiles) for call in calls]
    if case["prompt"] not in calls[0]["body"]["messages"][-1]["content"]:
        raise ValueError(f"Missing prompt for {case['id']}")
    if retries:
        requests[0].update(injected_server_error=True, output=size(""))
    for i, step in enumerate(steps, start=retries):
        messages = calls[i + 1]["body"]["messages"]
        function = messages[-2]["tool_calls"][0]["function"]
        args = function["arguments"]
        if function["name"] != step["tool"] or json.loads(args) != step["args"]:
            raise ValueError(f"Unexpected tool call in {case['id']}")
        requests[i].update(tool=step["tool"], output=size(args))
        result = messages[-1]["content"]
        requests[i + 1]["tool_result"] = size(result)
        if step["tool"] == "card_components":
            requests[i + 1]["schemas"] = step["args"]["components"]
        if "reject" in step:
            requests[i + 1]["rejected"] = step["reject"]
    requests[-1]["output"] = size(case["reply"])
    return {
        "id": case["id"], "mode": "scheduled" if "webhook" in case else "chat",
        "published": observation["published"], "cards": observation["cards"],
        "commit_us" if observation["published"] else "quiet_settlement_us": observation["elapsed_us"],
        "requests": len(calls), "provider_retries": retries,
        "schema_lookups": sum("schemas" in r for r in requests),
        "validation_failures": sum("rejected" in r for r in requests),
        "correction_attempts": sum("rejected" in r and "tool" in r for r in requests),
        "estimated_input_tokens": sum(r["input"]["estimated_tokens"] for r in requests),
        "estimated_output_tokens": sum(r["output"]["estimated_tokens"] for r in requests),
        "calls": requests,
    }


def lookup_costs_for(initial, requests):
    tools = initial["tools"]
    system = [message for message in initial["messages"] if message["role"] in ("system", "developer")]
    if not system:
        raise ValueError("Initial request has no system guidance")
    def is_discovery(name):
        return name == "tool_search" or name.startswith("discover_")

    discovery = [tool for tool in tools if is_discovery(tool["function"]["name"])]
    reply = [tool for tool in tools if tool["function"]["name"] in ("ask_question", "show_card", "card_components")]
    functions = [request["tool"] for request in requests if "tool" in request]
    return {
        "system_messages": size(compact(system)),
        "reply_tools": size(compact(reply)) if reply else size(""),
        "discovery_tools": size(compact(discovery)) if discovery else size(""),
        "discovery_round_trips": sum(map(is_discovery, functions)),
        "catalog_round_trips": functions.count("card_components"),
        "extra_round_trips": len(requests) - 1,
    }


def report(work, revision, lookup_costs):
    scenarios = (work / "source/apps/agent-daemon/tests/conversation/scenarios.json").read_bytes()
    observations = json.loads((work / "observations.json").read_bytes())
    raw = (work / (TEST.replace("::", "-") + ".jsonl")).read_bytes()
    profiles, definitions, results = {}, {}, []
    offset = 0
    for case, observation in zip(json.loads(scenarios), observations, strict=True):
        start, end = observation["start"], observation["end"]
        setup = [measure(json.loads(line), definitions, profiles)["profile"]
                 for line in raw[offset:start].splitlines()]
        calls = [json.loads(line) for line in raw[start:end].splitlines()]
        row = summarize(case, observation, calls, definitions, profiles)
        if lookup_costs:
            row["initial_and_round_trips"] = lookup_costs_for(calls[0]["body"], row["calls"])
        row["excluded_setup_profiles"] = setup
        results.append(row)
        offset = end
    if offset != len(raw):
        raise ValueError("Unaccounted Provider requests")
    return {
        "repository": "x-metheus/metheus", "revision": revision,
        "scenarios_sha256": digest(scenarios),
        "provider": "scripted /v1/chat/completions at pinned revision, Rig 0.47.1",
        "sampling": "temperature, top_p and seed omitted, no inference",
        "context": "fresh Lumen and Daemon Home per case, UTC, no Recall engine, no MCP servers",
        "discovery": "revision defaults, see profiles" if lookup_costs else "pinned defaults, scheduled_tasks discovered only in webhook setup",
        "cache": "fresh keys, no Provider cache or billing",
        "estimator": "tiktoken 0.14.0 o200k_base on compact JSON inputs and argument strings or final text",
        "unavailable": ["model choices", "billed and cached tokens", "network inference latency", "native rendering"],
        "profiles": profiles, "results": results,
    }, definitions


def stable(summary):
    # Random IDs and timestamps can change the BPE splits in inputs and results.
    for row in summary["results"]:
        for key in ("commit_us", "quiet_settlement_us", "estimated_input_tokens"):
            row.pop(key, None)
        for call in row["calls"]:
            for key in ("input", "tool_result"):
                if key in call:
                    del call[key]["estimated_tokens"]
    return summary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, help="new directory for report.json and definitions.json")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--check", action="store_true", help="compare stable measurements with baseline.json")
    mode.add_argument("--lookup-costs", metavar="COMMIT", help="replay channels and read-only-trend at a commit")
    args = parser.parse_args()
    if args.output.exists():
        parser.error("choose a new output directory")
    revision = REVISION
    if args.lookup_costs:
        revision = subprocess.check_output(["git", "rev-parse", "--verify", "--end-of-options",
                                            args.lookup_costs + "^{commit}"], cwd=ROOT, text=True).strip()
    with tempfile.TemporaryDirectory() as directory:
        work = Path(directory)
        replay(work, revision, args.lookup_costs)
        summary, definitions = report(work, revision, args.lookup_costs)
    args.output.mkdir(parents=True)
    for name, value in (("report", summary), ("definitions", definitions)):
        (args.output / f"{name}.json").write_text(json.dumps(value, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    if args.check and stable(summary) != stable(json.loads((HERE / "baseline.json").read_bytes())):
        raise SystemExit(f"Baseline mismatch. Inspect {args.output / 'report.json'}")


if __name__ == "__main__":
    main()
