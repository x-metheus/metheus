"""Prepare and summarize redacted reply trials offline, one Provider snapshot at a time."""

import argparse
from collections import Counter, defaultdict
import hashlib
import json
from math import ceil
from pathlib import Path
import re


HERE = Path(__file__).resolve().parent
PIN = json.loads((HERE / "baseline.json").read_bytes())
SCENARIOS = (HERE / "scenarios.json").read_bytes()
RUBRIC = (HERE / "routing.md").read_bytes()
CASES = {case["id"]: case for case in json.loads(SCENARIOS)}
EXTRA = re.findall(r"^\| `([a-z-]+)` \|", RUBRIC.decode().split("## Additional chat prompts\n")[1], re.M)


ROUTES = ("ordinary", "question", "read-only", "interactive", "mixed", "silent")
LABELS = {
    "first_route": ROUTES, "final_route": ROUTES,
    "routing": ("accepted", "incorrect", "missing", "hidden"),
    "action": ("success", "failure", "inapplicable"),
}
FLAGS = ("first_valid", "fallback", "factual", "quiet")
COUNTS = ("missed", "unnecessary", "duplicates", "corrections", "requests", "retries",
          "discovery_calls", "schema_calls", "example_calls", "lookup_tokens",
          "uncached_input_tokens", "cached_input_tokens", "output_tokens", "cost_nusd")
TIMES = ("settled_ms", "usable_ms")
MULTIPLE = {name for name, case in CASES.items() if len(case["accept"]) > 1}
FAULTS = {"invalid-table": "invalid-table", "quiet-after-retry": "server-error"}


def prepare(provider, model, settings_sha256, repeats=3):
    if not all(re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,63}", label) for label in (provider, model)):
        raise ValueError("use short public Provider and model labels")
    if not re.fullmatch(r"[a-f0-9]{64}", settings_sha256):
        raise ValueError("expected SHA-256 of frozen settings")
    if type(repeats) is not int or repeats < 3:
        raise ValueError("need at least three repetitions")
    if hashlib.sha256(SCENARIOS).hexdigest() != PIN["scenarios_sha256"]:
        raise ValueError("workload differs from #369")
    return {
        "revision": PIN["revision"], "scenarios_sha256": PIN["scenarios_sha256"],
        "routing_sha256": hashlib.sha256(RUBRIC).hexdigest(),
        "provider": provider, "model": model, "settings_sha256": settings_sha256,
        "repeats": repeats,
        "trials": [
            {"case": case, "repeat": repeat, "status": None,
             **dict.fromkeys((*LABELS, *FLAGS, *COUNTS, *TIMES))}
            for repeat in range(1, repeats + 1) for case in [*CASES, *EXTRA]
        ],
    }


def check(packet, expected):
    if type(packet["repeats"]) is not int or packet.keys() != expected.keys() or any(
        packet[k] != expected[k] for k in expected if k != "trials"
    ):
        raise ValueError("revision, settings or workload mismatch")
    if len(packet["trials"]) != len(expected["trials"]):
        raise ValueError("incomplete or extra trials")
    for row, blank in zip(packet["trials"], expected["trials"]):
        where = f"{blank['case']} repeat {blank['repeat']}"
        if (row.keys() != blank.keys() or row["case"] != blank["case"]
                or type(row["repeat"]) is not int or row["repeat"] != blank["repeat"]):
            raise ValueError(f"{where}: unexpected fields or trial order")
        if row["status"] not in ("completed", "failed", "unavailable"):
            raise ValueError(f"{where}: every trial needs a terminal status")
        if blank["status"] == "unavailable" and row["status"] != "unavailable":
            raise ValueError(f"{where}: no matching baseline trial")
        if row["status"] == "unavailable" and row != {**blank, "status": "unavailable"}:
            raise ValueError(f"{where}: record attempted trials as completed or failed")
        if row["case"] in FAULTS and row["first_valid"] is not None:
            raise ValueError(f"{where}: omit first-attempt validity for forced faults")
        for key, choices in LABELS.items():
            if row[key] is not None and row[key] not in choices:
                raise ValueError(f"{where}: invalid {key} label")
        for key in FLAGS:
            if row[key] is not None and type(row[key]) is not bool:
                raise ValueError(f"{where}: expected boolean {key}")
        for key in (*COUNTS, *TIMES):
            if row[key] is not None and (type(row[key]) is not int or row[key] < 0):
                raise ValueError(f"{where}: expected nonnegative integer {key}")


def baseline(packet):
    if type(packet["repeats"]) is not int or len(packet["trials"]) != packet["repeats"] * (len(CASES) + len(EXTRA)):
        raise ValueError("incomplete or extra baseline trials")
    plan = prepare(packet["provider"], packet["model"], packet["settings_sha256"], packet["repeats"])
    check(packet, plan)
    return plan


def candidate(before, revision):
    plan = baseline(before)
    if not re.fullmatch(r"[a-f0-9]{40}", revision) or revision == plan["revision"]:
        raise ValueError("expected a distinct full candidate commit")
    if all(row["status"] == "unavailable" for row in before["trials"]):
        raise ValueError("no baseline trials available to match")
    for row, blank in zip(before["trials"], plan["trials"]):
        if row["status"] == "unavailable":
            blank["status"] = "unavailable"
    plan["revision"] = revision
    plan["baseline_sha256"] = hashlib.sha256(json.dumps(before, sort_keys=True).encode()).hexdigest()
    return plan


def summarize(rows):
    result = {"trials": len(rows)}
    for key in ("status", *LABELS, *FLAGS):
        names = {None: "unknown", True: "yes", False: "no"}
        result[key] = dict(Counter(names.get(row[key], row[key]) for row in rows))
    for key in (*COUNTS, *TIMES):
        values = sorted(row[key] for row in rows if row[key] is not None)
        stats = {"unknown": len(rows) - len(values)}
        if key in TIMES:
            for p in (50, 95):
                stats[f"p{p}"] = values[ceil(len(values) * p / 100) - 1] if values else None
        else:
            stats["sum"] = sum(values) if values else None
        if key == "requests":
            result["extra_round_trips"] = {
                "sum": sum(max(0, n - 1) for n in values) if values else None,
                "unknown": stats["unknown"],
            }
        result[key] = stats
    return result


def breakdown(packet, excluded):
    groups = defaultdict(list)
    for i, row in enumerate(packet["trials"]):
        if i in excluded:
            continue
        case = row["case"]
        cached = row["cached_input_tokens"]
        key = ("pinned" if case in CASES else "additional",
               "scheduled" if "webhook" in CASES.get(case, {}) else "chat",
               FAULTS.get(case, "none"), "multiple" if case in MULTIPLE else "single",
               "unknown" if cached is None else "hit" if cached else "miss")
        groups[key].append(row)
    dimensions = ("workload", "mode", "fault", "choices", "cache")
    return {"revision": packet["revision"], "groups": [
        {**dict(zip(dimensions, key)), **summarize(rows)} for key, rows in sorted(groups.items())
    ]}


def report(before, after=None):
    result = {}
    excluded = {}
    if after is None:
        baseline(before)
    else:
        check(after, candidate(before, after["revision"]))
        for i, (left, right) in enumerate(zip(before["trials"], after["trials"])):
            if "unavailable" in (left["status"], right["status"]):
                excluded[i] = {"case": left["case"], "repeat": left["repeat"],
                               "baseline": left["status"], "candidate": right["status"]}
        result["unpaired"] = list(excluded.values())
        result["baseline_sha256"] = after["baseline_sha256"]
        result["candidate"] = breakdown(after, excluded)
    result["baseline"] = breakdown(before, excluded)
    return {**{k: v for k, v in before.items() if k not in ("trials", "revision")}, **result}


def load(path):
    data = json.loads(path.read_bytes())
    if not isinstance(data, dict) or not isinstance(data.get("trials"), list):
        raise ValueError("expected a trial worksheet")
    return data


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    start = commands.add_parser("prepare", help="emit a blank #369 baseline worksheet")
    start.add_argument("provider")
    start.add_argument("model")
    start.add_argument("settings_sha256")
    start.add_argument("--repeats", type=int, default=3)
    next_arm = commands.add_parser("candidate", help="prepare a matched worksheet after baseline")
    next_arm.add_argument("before", type=Path)
    next_arm.add_argument("revision")
    summary = commands.add_parser("report", help="check and summarize one or both worksheets")
    summary.add_argument("before", type=Path)
    summary.add_argument("after", type=Path, nargs="?")
    args = parser.parse_args()
    try:
        if args.command == "prepare":
            result = prepare(args.provider, args.model, args.settings_sha256, args.repeats)
        elif args.command == "candidate":
            result = candidate(load(args.before), args.revision)
        else:
            result = report(load(args.before), load(args.after) if args.after else None)
    except (OSError, KeyError, AttributeError, TypeError, UnicodeError, json.JSONDecodeError):
        parser.error("unreadable or malformed worksheet")
    except ValueError as exc:
        parser.error(str(exc))
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
