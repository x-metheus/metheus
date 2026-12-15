"""Inspect the public inventory and validate synthetic case inputs offline."""

import argparse
from dataclasses import dataclass
from hashlib import sha256
from importlib import import_module
import json
import re
from pathlib import Path


ROOT = Path(__file__).resolve().parent / "catalog"
CASE_ID = re.compile(r"[a-z][a-z0-9-]*(?:\.[a-z][a-z0-9-]*)+")
PARTS = {
    "case": ("version", "id", "source", "expectation", "impact", "visible_request", "private_intent",
             "alternatives", "evidence", "stop"),
    "rubric": ("version", "criteria"),
    "fixture": ("version", "bots", "user_memory"),
    "script": ("version", "initial_bot", "conditional_replies"),
}


def _fields(value, *names):
    if not isinstance(value, dict) or value.keys() != set(names):
        raise ValueError(f"expected fields {', '.join(names)}")


def _text(value, name):
    if not isinstance(value, str) or not value.strip():
        raise ValueError(f"missing or invalid {name}")


def _strings(values, name):
    if not isinstance(values, list) or not values:
        raise ValueError(f"expected nonempty {name} list")
    for value in values:
        _text(value, name)


def unique_object(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError("duplicate JSON field")
    return obj


def _version(value):
    if type(value) is not int or value < 1:
        raise ValueError("expected a positive integer version")


def _read(path, *fields, digest=None, v2_fields=None):
    if path.parent.is_symlink() or path.is_symlink():
        raise ValueError("catalog files and directories must not be links")
    try:
        content = path.read_bytes()
    except OSError as error:
        raise ValueError(f"missing or unreadable {path.name}") from error
    if digest is not None and sha256(content).hexdigest() != digest:
        raise ValueError(f"digest mismatch for {path.name}")
    data = json.loads(content, object_pairs_hook=unique_object)
    schema = data.get("schema") if isinstance(data, dict) else None
    if type(schema) is not int or schema not in (1, 2) or (schema == 2 and not v2_fields):
        raise ValueError(f"unsupported schema for {path.name}")
    _fields(data, "schema", *fields, *(v2_fields if schema == 2 else ()))
    return data


def _inventory(root, manifest):
    _text(manifest["core_sha256"], "Core digest")
    core = _read(root / "core.json", "owner", "source", "groups", digest=manifest["core_sha256"])
    _text(core["owner"], "owner")
    _text(core["source"], "source")
    if not isinstance(core["groups"], dict) or len(core["groups"]) != 12:
        raise ValueError("expected twelve Core groups")
    cases = {}
    for group, rows in core["groups"].items():
        _text(group, "group")
        if not isinstance(rows, list) or len(rows) != 3:
            raise ValueError("expected three Core contrasts per group")
        contrasts = set()
        for row in rows:
            _fields(row, "id", "contrast", "capabilities")
            _text(row["id"], "id")
            _text(row["contrast"], "contrast")
            _strings(row["capabilities"], "capabilities")
            if not CASE_ID.fullmatch(row["id"]):
                raise ValueError("invalid Core identity")
            if row["id"] in cases or row["contrast"] in contrasts:
                raise ValueError("duplicate Core identity or contrast")
            contrasts.add(row["contrast"])
            cases[row["id"]] = {
                **row, "group": group, "suite": "Core", "owner": core["owner"],
                "source": core["source"], "lifecycle": "Candidate", "coverage": "unmeasured",
            }
    return list(cases.values())


@dataclass
class Case:
    """Private authoring data. Only bot_input() prepares a message for the Bot."""

    pins: dict
    case: dict
    rubric: dict
    fixture: dict
    script: dict

    def bot_input(self):
        return {"text": self.case["visible_request"]}


def _validate_case(packet):
    case = packet.case
    if case["id"] != packet.pins["id"]:
        raise ValueError("case identity mismatch")
    for field in ("source", "expectation", "visible_request", "private_intent", "stop"):
        _text(case[field], field)
    for field in ("impact", "alternatives", "evidence"):
        _strings(case[field], field)

    criteria = packet.rubric["criteria"]
    _fields(criteria, "Required", "Forbidden", "Preferred")
    for category, rules in criteria.items():
        _strings(rules, category)

    rules = [rule for entries in criteria.values() for rule in entries]
    if len(set(rules)) != len(rules):
        raise ValueError("duplicate rubric criterion")

    if packet.fixture["user_memory"] is not None:
        _text(packet.fixture["user_memory"], "user_memory")
    if "provider_replies" in packet.script:
        _strings(packet.script["provider_replies"], "provider_replies")
    bots = packet.fixture["bots"]
    _strings(bots, "bots")
    if len(set(bots)) != len(bots) or packet.script["initial_bot"] not in bots:
        raise ValueError("duplicate or missing Bot")
    replies = packet.script["conditional_replies"]
    if not isinstance(replies, list):
        raise ValueError("expected a list of conditional replies")
    for reply in replies:
        _fields(reply, "when", "bot", "text")
        _text(reply["when"], "reply condition")
        _text(reply["text"], "reply text")
        if reply["bot"] not in bots:
            raise ValueError("missing Bot for conditional reply")


def _revisions(root, manifest, ids):
    # Preserve the original history. New cases own their own pins.
    if not isinstance(manifest["revisions"], list) or not manifest["revisions"]:
        raise ValueError("missing case revisions")
    yield from manifest["revisions"]
    for name in sorted(ids):
        folder = root / name
        if folder.is_symlink():
            raise ValueError("catalog entries must not be links")
        if not folder.is_dir():
            continue
        path = folder / "revisions.json"
        if not path.exists() and any(row.get("id") == folder.name for row in manifest["revisions"]):
            continue
        revisions = _read(path, "revisions")["revisions"]
        if not isinstance(revisions, list) or not revisions:
            raise ValueError("missing case revisions")
        for pins in revisions:
            if not isinstance(pins, dict) or pins.get("id") != folder.name:
                raise ValueError("wrong case directory")
            yield pins


# A backstop for common accidental disclosures. Human review of identifying
# combinations, tone, licensing and authorization is still required.
_SENSITIVE = re.compile(
    r"(?i)\b(?:bearer\s+\S+|(?:api[_ -]?key|password|(?:\w+[_-])?(?:token|secret))\s*[:=]"
    r"|sk-[\w-]{12,}|gh[pousr]_\w{12,}|github_pat_\w+|AKIA[A-Z0-9]{16})"
    r"|-----BEGIN [\w ]*PRIVATE KEY|[\w.+-]+@[\w.-]+\.\w+|/(?:home|Users)/|[a-z]:\\Users\\"
)


def _screen(value):
    if isinstance(value, str) and _SENSITIVE.search(value):
        raise ValueError("potential private material in public regression")
    if isinstance(value, dict):
        for child in value.values():
            _screen(child)
    if isinstance(value, list):
        for child in value:
            _screen(child)


def _decision(reference):
    _text(reference, "decision reference")
    if not re.fullmatch(r"#[1-9]\d*|https://github\.com/x-metheus/metheus/"
                        r"(?:issues/[1-9]\d*|blob/[0-9a-f]{40}/[\w./-]+)(?:#[\w-]+)?", reference):
        raise ValueError("expected an issue or pinned specification reference")


def _candidate(event, packet, ids):
    rights = {"supplied-feedback": "authorized-reconstruction", "synthetic-contrast": "original",
              "public-adaptation": "redistribution-reviewed"}
    public = event.get("origin") == "public-adaptation"
    _fields(event, "state", "revision", "origin", "privacy", "rights", "related", "reason",
            *(["license"] if public else []))
    _text(event["origin"], "origin")
    _text(event["reason"], "new failure this contrast detects")
    _text(event["related"], "related case")
    if event["related"] not in ids or event["related"] == packet.case["id"]:
        raise ValueError("expected a different related case")
    _text(event["rights"], "reuse rights")
    if event["privacy"] != "reviewed-synthetic" or rights.get(event["origin"]) != event["rights"]:
        raise ValueError("expected reviewed synthetic provenance and reuse rights")
    if public:
        _text(event["license"], "license reference")
    _decision(packet.case["expectation"])
    if not re.fullmatch(r"[a-zA-Z0-9][\w.-]{0,95}", packet.case["source"]):
        raise ValueError("expected a safe source reference")
    for part in PARTS:
        _screen(getattr(packet, part))


_TRANSITIONS = {
    None: ("Candidate",),
    "Candidate": ("Active",),
    "Active": ("Quarantined", "Deprecated", "Candidate"),
    "Quarantined": ("Active", "Candidate", "Deprecated"),
    "Deprecated": ("Retired",),
    "Retired": (),
}


def _difference(before, after):
    differences = {}
    for category, rules in before["criteria"].items():
        removed = [rule for rule in rules if rule not in after["criteria"][category]]
        if removed:
            differences[category] = removed
    return differences


def _changes(old, new):
    removed = _difference(old.rubric, new.rubric)
    changed = [part for part in PARTS if old.pins[part] != new.pins[part]]
    sensitive = [key for key in ("expectation", "alternatives", "evidence", "stop", "impact", "private_intent")
                 if old.case[key] != new.case[key]]
    return {"revision": new.pins["revision"], "parts": changed, "removed": removed,
            "added": _difference(new.rubric, old.rubric), "obligations": sensitive,
            "owner_required": bool(removed or sensitive)}


def _lifecycle(row, versions, ids):
    state = None
    revision = 0
    row["changes"] = []
    for event in row["history"]:
        if not isinstance(event, dict) or event.get("state") not in _TRANSITIONS[state]:
            raise ValueError("invalid lifecycle transition")
        state = event["state"]
        _text(event.get("reason"), "change rationale")
        if state == "Candidate":
            revision += 1
            _version(event.get("revision"))
            if event["revision"] != revision or revision not in versions:
                raise ValueError("missing or out-of-order candidate")
            _candidate(event, versions[revision], ids)
            row["authority"] = "pending"
            if revision > 1:
                change = _changes(versions[revision - 1], versions[revision])
                row["changes"].append(change)
                row["coverage"] = "missing"
                if change["owner_required"]:
                    row["authority"] = "owner-required"
        elif state == "Active":
            owner = event.get("change") in ("weaker-criteria", "new-behavior", "accept-regression")
            if row["authority"] == "owner-required" and not owner:
                raise ValueError("changed obligations require owner approval")
            _fields(event, "state", "change", "reviewer", "verification", "approval", "reason",
                    *(["owner_approval"] if owner else []))
            for field in ("reviewer", "verification", "approval"):
                _text(event[field], field)
            if event["approval"] != versions[revision].case["expectation"]:
                raise ValueError("expected approval for the same requirement")
            if owner:
                _decision(event["owner_approval"])
            elif event["change"] not in ("approved-coverage", "repair"):
                raise ValueError("unknown maintenance change")
            row["authority"] = "owner" if owner else "reuse"
            row["coverage"] = "unmeasured"
            row.pop("gap", None)
        elif state == "Quarantined":
            _fields(event, "state", "reason", "repair_owner", "follow_up")
            _text(event["repair_owner"], "repair owner")
            _text(event["follow_up"], "follow-up")
            row["gap"] = event
            row["coverage"] = "missing"
        elif state == "Deprecated":
            _fields(event, "state", "reason", "replacement")
            _text(event["replacement"], "replacement")
            if event["replacement"] not in ids or event["replacement"] == row["id"]:
                raise ValueError("invalid replacement")
            row["replacement"] = event["replacement"]
        elif state == "Retired":
            _fields(event, "state", "reason", "owner_approval")
            _decision(event["owner_approval"])
            row["authority"] = "owner"
            row["coverage"] = "excluded"
    if revision != len(versions):
        raise ValueError("unreviewed change without Candidate history")
    row["lifecycle"] = state
    row["source"] = versions[revision].case["source"]
    row["expectation"] = versions[revision].case["expectation"]


def _normalize(text):
    return " ".join(text.casefold().split())


def _interaction(packet):
    inputs = [_normalize(packet.case["visible_request"])]
    for part in (packet.fixture, packet.script):
        inputs.append({key: value for key, value in part.items() if key != "version"})
    return _normalize(json.dumps(inputs, sort_keys=True, ensure_ascii=False))


def _packet(root, pins):
    parts = {}
    for kind, fields in PARTS.items():
        pin = pins[kind]
        _fields(pin, "version", "sha256")
        _version(pin["version"])
        _text(pin["sha256"], f"{kind} digest")
        path = root / pins["id"] / f"{kind}-v{pin['version']}.json"
        extras = ("provider_replies",) if kind == "script" else None
        parts[kind] = _read(path, *fields, digest=pin["sha256"], v2_fields=extras)
        _version(parts[kind]["version"])
        if parts[kind]["version"] != pin["version"]:
            raise ValueError(f"version mismatch for {kind}")
    packet = Case(pins, **parts)
    _validate_case(packet)
    return packet


def _catalog(root):
    manifest = _read(root / "manifest.json", "core_sha256", "revisions", v2_fields=("regressions",))
    rows = _inventory(root, manifest)
    ids = {row["id"] for row in rows}
    contrasts = {_normalize(row["contrast"]) for row in rows}
    entries = manifest.get("regressions", [])
    if not isinstance(entries, list):
        raise ValueError("expected regression list")
    for entry in entries:
        _fields(entry, "id", "owner", "contrast", "capabilities", "history")
        _screen(entry)
        for key in ("id", "owner", "contrast"):
            _text(entry[key], key)
        _strings(entry["capabilities"], "capabilities")
        if not CASE_ID.fullmatch(entry["id"]):
            raise ValueError("invalid regression identity")
        contrast = _normalize(entry["contrast"])
        if entry["id"] in ids or contrast in contrasts:
            raise ValueError("duplicate identity or contrast")
        ids.add(entry["id"])
        contrasts.add(contrast)
        if not isinstance(entry["history"], list) or not entry["history"]:
            raise ValueError("missing regression history")
        rows.append({**entry, "suite": "Extended", "coverage": "unmeasured"})
    interactions = {}
    definitions = {}
    for pins in _revisions(root, manifest, ids):
        _fields(pins, "id", "revision", *PARTS)
        _text(pins["id"], "case id")
        if pins["id"] not in ids:
            raise ValueError("case outside the public inventory")
        versions = definitions.setdefault(pins["id"], {})
        _version(pins["revision"])
        if pins["revision"] != len(versions) + 1:
            raise ValueError("duplicate, missing or out-of-order revision")
        packet = _packet(root, pins)
        if interactions.setdefault(_interaction(packet), pins["id"]) != pins["id"]:
            raise ValueError("duplicate interaction")
        versions[pins["revision"]] = packet
    for row in rows:
        versions = definitions.get(row["id"], {})
        row["revision"] = max(versions, default=None)
        if row["suite"] == "Extended":
            _lifecycle(row, versions, ids)
    return rows, definitions


def holdout_summary(root, *, public=ROOT):
    """Owner-only, explicit local read. Share counts, never paths, pins or examples."""
    rows, definitions = _catalog(public)
    ids = {row["id"] for row in rows}
    interactions = {_interaction(p) for versions in definitions.values() for p in versions.values()}
    unseen, exposed, replaced = set(), set(), set()
    try:
        if root.resolve().is_relative_to(ROOT.parents[2]) or root.resolve().is_relative_to(public.resolve()):
            raise ValueError("Holdout must be outside the repository")
        events = _read(root / "holdout.json", "events")["events"]
        if not isinstance(events, list):
            raise ValueError("missing Holdout history")
        for event in events:
            if isinstance(event, dict) and "exposed" in event:
                _fields(event, "exposed")
                name = event["exposed"]
                _text(name, "exposed ID")
                if name not in unseen:
                    raise ValueError("unknown or already exposed")
                unseen.remove(name)
                exposed.add(name)
                continue
            _fields(event, "pins", "replaces", "independence_review")
            _text(event["independence_review"], "independence review")
            pins = event["pins"]
            _fields(pins, "id", "revision", *PARTS)
            name = pins["id"]
            _text(name, "Holdout ID")
            _version(pins["revision"])
            if not CASE_ID.fullmatch(name) or name in ids or pins["revision"] != 1:
                raise ValueError("expected a fresh Holdout identity")
            prior = event["replaces"]
            if prior is not None:
                _text(prior, "predecessor")
                if prior not in exposed or prior in replaced:
                    raise ValueError("expected an exposed predecessor")
                replaced.add(prior)
            interaction = _interaction(_packet(root, pins))
            if interaction in interactions:
                raise ValueError("duplicate Holdout interaction")
            interactions.add(interaction)
            ids.add(name)
            unseen.add(name)
    except (OSError, ValueError, RecursionError):
        raise ValueError("invalid private Holdout") from None
    return {"unseen": len(unseen), "exposed": len(exposed), "replaced": len(replaced),
            "missing": len(exposed - replaced)}


def inventory(root=ROOT):
    """One row per approved behavior, independent of trial configuration."""
    rows, _ = _catalog(root)
    return rows


def _select(definitions, case_id, revision):
    versions = definitions.get(case_id, {})
    if revision is None:
        revision = max(versions, default=None)
    if type(revision) is not int or revision not in versions:
        raise ValueError("no definition for this case and revision")
    return versions[revision]


def load_case(case_id, revision=None, *, root=ROOT):
    """Load a pinned packet. By default return its latest revision."""
    _, definitions = _catalog(root)
    return _select(definitions, case_id, revision)


def executors():
    """Discover reviewed local code only, never modules from a supplied catalog root."""
    registry = {}
    for path in sorted(ROOT.parent.glob("cases_*.py")):
        module = import_module(path.stem)
        for name, revisions in module.CASES.items():
            for revision in revisions:
                key = (name, revision)
                if key in registry:
                    raise ValueError("duplicate case executor")
                registry[key] = module
    return registry


def mandatory_checks(packet, module):
    """Each mandatory rule needs evidence, including every scripted repetition."""
    criteria = packet.rubric["criteria"]
    counts = dict.fromkeys(criteria["Required"] + criteria["Forbidden"], 1)
    for rule, count in getattr(module, "REPEATS", {}).get(packet.pins["id"], {}).items():
        if rule not in counts or type(count) is not int or count < 2:
            raise ValueError("invalid repeated check for this rubric")
        counts[rule] = count
    return counts


def _check_baseline(baseline, rows, definitions):
    old_rows, old_definitions = _catalog(baseline)
    current = {row["id"]: row for row in rows}
    for old in old_rows:
        name = old["id"]
        if name not in current or old["suite"] != current[name]["suite"]:
            raise ValueError("removed case or changed suite")
        history = old.get("history", [])
        if current[name].get("history", [])[:len(history)] != history:
            raise ValueError("rewritten case history")
        for revision, packet in old_definitions.get(name, {}).items():
            retained = definitions.get(name, {}).get(revision)
            if not retained or retained.pins != packet.pins:
                raise ValueError("removed or changed historical pin")
        if old["suite"] == "Core":
            if any(old[key] != current[name][key] for key in ("group", "contrast", "capabilities")):
                raise ValueError(f"changed Core inventory for {name}")
            if old["revision"]:
                before = old_definitions[name][old["revision"]]
                after = definitions[name][current[name]["revision"]]
                if _changes(before, after)["owner_required"]:
                    # #567 approved sharing the tea as data. Bind the decision to both
                    # complete pin sets so it cannot authorize a different revision.
                    transition = json.dumps([before.pins, after.pins], sort_keys=True).encode()
                    if sha256(transition).hexdigest() != "504dbbee9307874d756b3633985a979caa7f74e2cc7a58626478af8c61e54899":
                        raise ValueError(f"Core obligation change requires owner review for {name}")


def validate(case_id=None, revision=None, *, root=ROOT, baseline=None):
    """Check all history, optionally against a retained catalog. Report the selected pins."""
    rows, definitions = _catalog(root)
    if baseline is not None:
        _check_baseline(baseline, rows, definitions)
    if case_id is None and revision is not None:
        raise ValueError("--revision requires --case")
    selected = definitions if case_id is None else [case_id]
    registry = executors()
    executable = sum((name, max(versions)) in registry for name, versions in definitions.items())
    return {
        "schema": 1,
        "counts": {"inventory": len(rows), "defined": len(definitions), "executable": executable, "evidenced": 0},
        "pins": [_select(definitions, name, revision).pins for name in selected],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=ROOT, help="directory containing manifest.json")
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("list", help="list public cases and their maintenance status")
    check = commands.add_parser("validate", help="validate all revisions and show selected input pins")
    check.add_argument("--case", help="require a worked definition for this ID")
    check.add_argument("--revision", type=int, help="select a retained revision of --case")
    check.add_argument("--baseline", type=Path, help="require prior catalog pins and history to be retained")
    args = parser.parse_args()
    try:
        if args.command == "list":
            result = inventory(args.root)
        else:
            result = validate(args.case, args.revision, root=args.root, baseline=args.baseline)
    except ValueError as error:
        parser.error(str(error))
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
