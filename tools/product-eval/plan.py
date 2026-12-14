"""Prepare a credential-free study preview. No approval or execution occurs here.

Pass a local JSON file shaped like fixtures/study.json to --profile. Its numbers
and model labels are synthetic examples. Use a new run_id for each independent
run. A null limit or snapshot means unknown. Task limits apply per trial and
other limits cover the entire study. A role's pricing_fixture selects assumed
requests per trial from fixtures/usage.json, never a guaranteed maximum.

The return value of prepare() is a version 1 evidence manifest. Keep its digest
separately for validation. The effective profile includes any selection overrides.
"""

import argparse
from copy import deepcopy
import json
from pathlib import Path
import re
from urllib.parse import urlsplit

import catalog
import cases_conversation
import contrasts
import usage
from evidence import digest, private_output
from usage_fixtures import examples
from workload import HERE, MEMORY, file_digest


RESOURCES = ("requests", "tokens", "input_tokens", "output_tokens")
LIMITS = (*RESOURCES, "spend_nanos", "seconds", "turns", "tool_calls", "retries", "concurrency",
          "task_seconds", "task_turns", "task_tool_calls")
ROLES = {"main", "subagent", "observation", "reflection", "recall", "grader", "user", "tool", "setup"}


def _fields(obj, *fields):
    if not isinstance(obj, dict) or obj.keys() != set(fields):
        raise ValueError(f"expected fields {', '.join(fields)}")


def _text(value):
    if not isinstance(value, str) or not value.strip():
        raise ValueError("expected nonempty text")


def _label(value):
    _text(value)
    if not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,127}", value):
        raise ValueError("expected a public label")


def _labels(items, *, empty=False):
    if not isinstance(items, list) or (not items and not empty):
        raise ValueError("expected a list of labels")
    for item in items:
        _label(item)
    if len(items) != len(set(items)):
        raise ValueError("duplicate label")


def _revision(value):
    _text(value)
    if not re.fullmatch(r"[a-f0-9]{40}", value):
        raise ValueError("pin an immutable revision")


def is_grading(profile):
    return profile["scope"] == "component" and profile["cases"] == ["blinded-review"]


def _validate_roles(arm, recipients, *, grading, memory):
    if memory:
        _fields(arm, "id", "product_revision", "roles", "memory_policy")
        policy = arm["memory_policy"]
        _fields(policy, "message_tokens", "batch_tokens", "retain_tokens", "reflection_tokens")
        if any(type(value) is not int or value < 1 for value in policy.values()):
            raise ValueError("expected positive memory thresholds")
    else:
        factors = contrasts.FACTORS.keys() & arm.keys() if isinstance(arm, dict) and not grading else ()
        _fields(arm, "id", "product_revision", "roles", *factors)
    _revision(arm["product_revision"])
    roles = arm["roles"]
    if not isinstance(roles, dict) or roles.keys() - ROLES or (
            roles.keys() != {"grader"} if grading else "main" not in roles):
        raise ValueError("missing required or unknown role")
    for role in roles.values():
        _fields(role, "recipient", "provider", "api", "model", "snapshot", "temperature",
                "output_tokens", "pricing_fixture")
        for field in ("recipient", "provider", "api", "model"):
            _label(role[field])
        for field in ("snapshot", "pricing_fixture"):
            if role[field] is not None:
                _label(role[field])
        if role["recipient"] not in recipients:
            raise ValueError("role needs an explicit recipient")
        if type(role["temperature"]) not in (float, int) or role["temperature"] < 0:
            raise ValueError("expected a nonnegative temperature")
        if type(role["output_tokens"]) is not int or role["output_tokens"] < 1:
            raise ValueError("expected a positive output token limit")


def _settings(arms):
    # A role absent from some arms is itself a treatment, including all its settings.
    shared = set.intersection(*(set(arm["roles"]) for arm in arms))
    settings = []
    for arm in arms:
        fields = {k: v for k, v in arm.items() if k not in ("id", "roles", "memory_policy")}
        fields.update({f"memory_policy.{key}": value for key, value in arm.get("memory_policy", {}).items()})
        for name, role in arm["roles"].items():
            if name in shared:
                fields.update({f"roles.{name}.{key}": value for key, value in role.items()})
            else:
                fields[f"roles.{name}"] = role
        settings.append(fields)
    return settings


def _validate(profile):
    _fields(profile, "schema", "run_id", "runner_revision", "level", "scope", "mode", "question", "goal",
            "primary_measure", "counterexample", "differences", "tolerances", "stopping_rule", "cases",
            "languages", "repeats", "controls", "capabilities", "recipients", "arms", "needs", "limits")
    if type(profile["schema"]) is not int or profile["schema"] != 1:
        raise ValueError("unsupported profile schema")
    if profile["level"] not in ("L2", "L3") or profile["scope"] not in ("product", "component", "bare-model"):
        raise ValueError("unknown study level or scope")
    _revision(profile["runner_revision"])
    _label(profile["run_id"])
    if profile["counterexample"] is not None:
        _text(profile["counterexample"])
    for key in ("question", "goal", "primary_measure", "stopping_rule"):
        _text(profile[key])
    _fields(profile["needs"], "setup", "tools", "grader")
    for value in profile["needs"].values():
        _text(value)
    _fields(profile["tolerances"], "minimum_improvement", "unacceptable_regressions")
    for value in profile["tolerances"].values():
        if value is not None:
            _text(value)
    _labels(profile["cases"])
    _labels(profile["languages"])
    _labels(profile["capabilities"], empty=True)
    _labels(profile["differences"], empty=True)
    controls = deepcopy(profile["controls"])
    grading = is_grading(profile)
    if grading:
        pins = controls.pop("reviews", None)
        if (profile["mode"] != "diagnostic" or profile["repeats"] != 1 or not isinstance(pins, dict)
                or pins.keys() != set(profile["languages"])
                or any(not isinstance(pin, str) or not re.fullmatch("[0-9a-f]{64}", pin) for pin in pins.values())):
            raise ValueError("expected one pinned review per language")
    if isinstance(controls, dict) and "wire_limits" in controls:
        checks = controls.pop("wire_limits")
        if (profile["scope"] != "component" or profile["cases"] != ["small-text"]
                or profile["mode"] != "diagnostic" or not isinstance(checks, list)
                or len(checks) != profile["repeats"] or any(type(n) is not int or n < 1 for n in checks)):
            raise ValueError("expected one positive wire check per small-text diagnostic repeat")
    _fields(controls, "block", "initial_state", "user", "fault_script", "cache", "clock", "prompt",
            "memory", "tools", "visibility", "seed")
    _labels(controls["tools"], empty=True)
    if type(controls["seed"]) is not int:
        raise ValueError("expected an integer seed")
    for field in controls.keys() - {"seed", "tools"}:
        _text(controls[field])
    limits = profile["limits"]
    _fields(limits, "currency", *LIMITS)
    _label(limits["currency"])
    for field in LIMITS:
        value = limits[field]
        if value is not None and (type(value) is not int or value < 0):
            raise ValueError(f"invalid {field} limit")
    recipients = profile["recipients"]
    if not isinstance(recipients, dict):
        raise ValueError("expected explicit recipients")
    for name, recipient in recipients.items():
        _label(name)
        _fields(recipient, "endpoint", "account", "data", "effects")
        _label(recipient["account"])
        _labels(recipient["data"], empty=True)
        _labels(recipient["effects"], empty=True)
        _text(recipient["endpoint"])
        endpoint = urlsplit(recipient["endpoint"])
        if (endpoint.scheme not in ("http", "https") or not endpoint.hostname or endpoint.username is not None
                or endpoint.query or endpoint.fragment):
            raise ValueError("expected a credential-free endpoint")
    arms = profile["arms"]
    if not isinstance(arms, list):
        raise ValueError("expected study arms")
    memory = profile["scope"] == "product" and controls["memory"] in ("notebook-switch", "notebook-matrix")
    for arm in arms:
        _validate_roles(arm, recipients, grading=grading, memory=memory)
    _labels([arm["id"] for arm in arms])
    contrasts.validate(profile)
    diagnostic = profile["mode"] == "diagnostic"
    if type(profile["repeats"]) is not int or profile["repeats"] < (1 if diagnostic else 3):
        raise ValueError("need a positive repeat count and at least three repeats for comparisons")
    if diagnostic:
        if profile["level"] != "L2" or len(arms) != 1 or profile["differences"]:
            raise ValueError("diagnostics require a single L2 arm")
        return "diagnostic only"
    if profile["mode"] not in ("controlled", "optimized", "composition") or len(arms) < 2:
        raise ValueError("select an explicit comparison with at least two arms")
    _text(profile["counterexample"])
    settings = _settings(arms)
    fields = set().union(*settings)
    changed = {field for field in fields if any(s.get(field) != settings[0].get(field) for s in settings[1:])}
    if not changed or changed != set(profile["differences"]):
        raise ValueError("declare the exact arm differences")
    # A model treatment may carry its dated snapshot and corresponding tariff.
    model_change = any(changed <= {f"roles.{role}.{field}" for field in ("model", "snapshot", "pricing_fixture")}
                       for role in ROLES)
    if profile["mode"] == "controlled" and len(changed) != 1 and not model_change:
        raise ValueError("a controlled comparison requires one difference")
    return "descriptive only" if None in profile["tolerances"].values() else "predeclared thresholds"


def _small_text():
    here = Path(__file__).resolve().parent
    memory = here.parent / "memory-eval"
    paths = [memory / "workloads.json", memory / "evaluate.py", here / "workload.py", here / "evidence.py"]
    fixtures = json.loads(paths[0].read_bytes())
    workloads = [row for row in fixtures["workloads"] if row["name"] == "small-text"]
    if fixtures["version"] != 1 or len(workloads) != 1 or workloads[0]["model"] != "scripted-model":
        raise ValueError("expected the offline small-text fixture")
    return {"id": "small-text", "suite": "component", "capabilities": [],
            "pins": {path.name: file_digest(path) for path in paths}}


def _estimate(profile, count):
    """Scale synthetic examples per planned trial. Never treat them as reservations."""
    limits = profile["limits"]
    unknowns = ["estimate.upper_bound_nanos"]
    unknowns.extend(f"limits.{key}" for key in LIMITS if limits[key] is None)
    fixtures = examples()
    roles = []
    for arm in profile["arms"]:
        for name, role in sorted(arm["roles"].items()):
            key = f"{arm['id']}.{name}"
            if role["snapshot"] is None:
                unknowns.append(f"{key}.snapshot")
            fixture = fixtures.get(role["pricing_fixture"])
            calls = fixture if isinstance(fixture, list) else [fixture] if isinstance(fixture, dict) else []
            if any(call["provider"] != role["provider"] or call["model"] != role["model"]
                   or call["tariff"]["currency"] != limits["currency"] for call in calls):
                calls = []
            summary = usage.summarize(calls, currency=limits["currency"])
            if summary["total_nanos"] is None:
                unknowns.append(f"{key}.price")
            measured = [usage.measure_request(call, currency=limits["currency"]) for call in calls]
            tokens = {}
            for field in ("input_tokens", "output_tokens"):
                values = [m[field] for m in measured]
                tokens[field] = sum(values) if values and None not in values else None
            roles.append({
                "arm": arm["id"], "role": name, "fixture_sha256": digest(calls) if calls else None,
                "tariffs": [call["tariff"] for call in calls], "requests": len(calls) or None,
                **tokens, "tokens": sum(tokens.values()) if None not in tokens.values() else None,
                "known_nanos": summary["known_nanos"], "total_nanos": summary["total_nanos"],
            })
    totals = {}
    for field in (*RESOURCES, "known_nanos", "total_nanos"):
        values = [role[field] for role in roles if role[field] is not None]
        complete = len(values) == len(roles) or (field == "known_nanos" and bool(values))
        totals[field] = sum(values) * count if complete else None
    costs = {field: totals[field] for field in RESOURCES}
    costs["spend_nanos"] = totals["known_nanos"]
    over = [key for key, value in costs.items() if None not in (limits[key], value) and value > limits[key]]
    return {
        "basis": "synthetic role examples per planned trial, including unavailable rows",
        "currency": limits["currency"], "trials_per_arm": count, "roles": roles, **totals,
        "over_limit": over, "upper_bound_nanos": None,
    }, unknowns


def _trials(profile, cases):
    trials = []
    arms = profile["arms"]
    fixed = {k: v for k, v in _settings(arms)[0].items() if k not in profile["differences"]}
    for name, case in cases.items():
        gaps = [] if case["pins"] else ["missing definition"]
        gaps.extend(f"missing capability: {cap}" for cap in case["capabilities"]
                    if cap not in profile["capabilities"])
        # When language is the treatment each arm supplies its own language in one shared block.
        for language in ([None] if "request_language" in arms[0] else profile["languages"]):
            for repeat in range(1, profile["repeats"] + 1):
                cell = {"case_id": name, "language": language, "repeat": repeat, "goal": profile["goal"]}
                if "wire_limits" in profile["controls"]:
                    cell["wire_limit"] = profile["controls"]["wire_limits"][repeat - 1]
                key = digest([profile["controls"], fixed, case["pins"], cell])
                order = len(trials) // len(arms) % len(arms)
                for arm in arms[order:] + arms[:order]:
                    treatment = {"memory_policy": arm["memory_policy"]} if "memory_policy" in arm else {}
                    trials.append({**cell, **treatment, "pair_key": key, "arm": arm["id"], "unavailable": gaps.copy(),
                                   "trial_id": f"{profile['run_id']}-{len(trials) + 1}"})
                    contrasts.apply(trials[-1], arm)
    return trials


def _executor_gaps(row):
    if "memory_policy" in row:
        import study_memory
        return study_memory.unavailable(row)
    if contrasts.supported(row):
        contrasts.request(row)
        return []
    if row["case_id"] not in cases_conversation.CASES:
        return ["no controlled executor"]
    if row["language"] != cases_conversation.language(row["case_id"]):
        return ["missing reviewed language variant"]
    return []


def runner_inputs():
    """Freeze the local runner, including optional entry points and shared fixtures."""
    paths = [path for path in HERE.glob("*.py") if not path.name.startswith("test_")]
    paths.extend([MEMORY / "evaluate.py", MEMORY / "workloads.json", *HERE.glob("fixtures/*.json")])
    return {path.relative_to(HERE.parent).as_posix(): file_digest(path) for path in sorted(paths)}


def prepare(profile, *, level=None, group=None, cases=None, root=catalog.ROOT):
    """Expand the effective profile in catalog order, pinning only public case metadata."""
    if not isinstance(profile, dict) or "level" not in profile:
        raise ValueError("expected a study profile with an explicit level")
    # Apply the same accidental disclosure check as public regression fixtures.
    catalog._screen(profile)
    profile = deepcopy(profile)
    rows = [row for row in catalog.inventory(root) if row["suite"] == "Core"]
    if level is not None:
        profile["level"] = level
    if profile["level"] == "L3":
        if group is not None or cases is not None:
            raise ValueError("narrow Core with L2")
        profile["cases"] = [row["id"] for row in rows]
    elif group is not None:
        if cases is not None:
            raise ValueError("select a group or case IDs")
        profile["cases"] = [row["id"] for row in rows if group.casefold() in
                            (row["group"].casefold(), row["id"].split(".")[0])]
    elif cases is not None:
        profile["cases"] = list(cases)
    interpretation = _validate(profile)
    selected = {}
    excluded = []
    for row in rows:
        name = row["id"]
        if name not in profile["cases"]:
            excluded.append(name)
            continue
        pins = None
        if row["revision"] is not None:
            pins = catalog.load_case(name, row["revision"], root=root).pins
        selected[name] = {**row, "pins": pins}
    if profile["scope"] == "component" and profile["cases"] == ["small-text"]:
        selected["small-text"] = _small_text()
    if is_grading(profile):
        selected["blinded-review"] = dict(id="blinded-review", suite="component", capabilities=[],
                                          pins=profile["controls"]["reviews"])
    if not selected or len(selected) != len(profile["cases"]):
        raise ValueError("empty selection, duplicate or unknown Core case")
    trials = _trials(profile, selected)
    # The controlled product route accepts only tool-free profiles. Component
    # and hypothetical tool studies retain their own planned capabilities.
    if profile["scope"] == "product" and profile["needs"]["tools"] == "none" and not is_grading(profile):
        for row in trials:
            if not row["unavailable"]:
                row["unavailable"] = _executor_gaps(row)
    coverage = {
        "excluded_cases": excluded, "excluded_trials": len(excluded) * len(trials) // len(selected),
        "planned_trials": len(trials), "unavailable_trials": sum(bool(t["unavailable"]) for t in trials),
        "other_suites": {"Extended": "excluded", "Holdout": "excluded"},
    }
    estimate, unknowns = _estimate(profile, len(trials) // len(profile["arms"]))
    manifest = {"version": 1, "run_id": profile["run_id"], "profile": profile, "interpretation": interpretation,
                "estimate": estimate, "unknowns": unknowns, "runner_inputs": runner_inputs(),
                "cases": selected, "coverage": coverage, "planned": trials}
    if contrasts.FACTORS.keys() & set(profile["differences"]):
        manifest["unmeasured"] = contrasts.unmeasured(profile)
    return manifest


def frozen_digest(manifest, *, expected_sha256=None):
    """Check saved identities and pair keys without consulting today's catalog or prices."""
    actual = digest(manifest)
    if expected_sha256 is not None and actual != expected_sha256:
        raise ValueError("saved study digest mismatch")
    profile, cases = manifest["profile"], manifest["cases"]
    if (manifest["version"] != 1 or manifest["run_id"] != profile["run_id"]
            or set(profile["cases"]) != cases.keys() or len(cases) != len(profile["cases"])):
        raise ValueError("invalid frozen study identity")
    # JSON object order is immaterial. The frozen row sequence owns case order.
    ordered = dict.fromkeys(row["case_id"] for row in manifest["planned"])
    if ordered.keys() != cases.keys():
        raise ValueError("missing or unexpected frozen case")
    expected = _trials(profile, {key: cases[key] for key in ordered})
    for row, saved in zip(expected, manifest["planned"], strict=True):
        # Availability and variant contents are captured at preview time.
        for key in ("unavailable", "request_sha256", "requested_inventory"):
            if key in row:
                row[key] = saved[key]
        if row != saved:
            raise ValueError("trial differs from frozen inputs")
    return actual


def drift(manifest):
    """Report current differences without using them to readmit a saved study."""
    reasons = []
    if "runner_inputs" not in manifest:
        reasons.append("Historical study predates runner source pins.")
    try:
        current = prepare(manifest["profile"])
    except (OSError, ValueError, KeyError, TypeError):
        return reasons + ["Historical study cannot be reproduced with current catalog or runner inputs."]
    if manifest.get("runner_inputs", current["runner_inputs"]) != current["runner_inputs"]:
        reasons.append("Historical runner inputs differ from current sources.")
    if manifest["cases"] != current["cases"]:
        reasons.append("Historical case pins differ from the current catalog.")
    elif manifest["planned"] != current["planned"] or manifest["estimate"] != current["estimate"]:
        reasons.append("Historical trial availability, variants or price estimates have changed.")
    return reasons


def validate(manifest, *, expected_sha256=None, root=catalog.ROOT):
    """Rebuild a current preview and return its digest. A match alone grants no authorization."""
    if not isinstance(manifest, dict) or not isinstance(manifest.get("profile"), dict):
        raise ValueError("missing study profile")
    actual = digest(manifest)
    if expected_sha256 is not None and actual != expected_sha256:
        raise ValueError("study differs from the authorized plan")
    if actual != digest(prepare(manifest["profile"], root=root)):
        raise ValueError("study inputs, settings or planned trials changed")
    return actual


def read_json(path):
    """Reject ambiguous duplicate fields in previews and separate approvals."""
    def unique(pairs):
        obj = dict(pairs)
        if len(obj) != len(pairs):
            raise ValueError("duplicate JSON field")
        return obj

    return json.loads(Path(path).read_bytes(), object_pairs_hook=unique)


def load_plan(path, *, expected_sha256=None, root=catalog.ROOT):
    """Read a saved plan for current use, checking its input pins and optional external digest."""
    manifest = read_json(path)
    validate(manifest, expected_sha256=expected_sha256, root=root)
    return manifest


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profile", type=Path, required=True, help="local JSON, e.g. tools/product-eval/fixtures/study.json")
    parser.add_argument("--level", choices=("L2", "L3"), help="override study level, L3 includes all Core cases")
    selection = parser.add_mutually_exclusive_group()
    selection.add_argument("--group", help="L2 Core group or case prefix")
    selection.add_argument("--case", action="append", help="L2 case ID, repeatable")
    parser.add_argument("--out", type=Path, help="create a private manifest outside the repo and print its SHA-256")
    args = parser.parse_args()
    try:
        manifest = prepare(read_json(args.profile), level=args.level, group=args.group, cases=args.case)
        fingerprint = digest(manifest)
        if args.out is None:
            print(json.dumps(manifest, indent=2))
        else:
            if args.out.resolve().is_relative_to(Path(__file__).resolve().parents[2]):
                raise ValueError("save private study previews outside the repository")
            with private_output(args.out) as output:
                print(json.dumps(manifest, indent=2), file=output)
            print(fingerprint)
    except (OSError, ValueError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
