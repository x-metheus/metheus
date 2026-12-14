"""Inspect the approved Core inventory and validate synthetic case inputs offline."""

import argparse
from dataclasses import dataclass
from hashlib import sha256
from importlib import import_module
import json
import re
from pathlib import Path


ROOT = Path(__file__).resolve().parent / "catalog"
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


def _unique_object(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError("duplicate JSON field")
    return obj


def _version(value):
    if type(value) is not int or value < 1:
        raise ValueError("expected a positive integer version")


def _read(path, *fields, digest=None, optional=()):
    if path.parent.is_symlink() or path.is_symlink():
        raise ValueError("catalog files and directories must not be links")
    try:
        content = path.read_bytes()
    except OSError as error:
        raise ValueError(f"missing or unreadable {path.name}") from error
    if digest is not None and sha256(content).hexdigest() != digest:
        raise ValueError(f"digest mismatch for {path.name}")
    data = json.loads(content, object_pairs_hook=_unique_object)
    _fields(data, "schema", *fields, *(key for key in optional if isinstance(data, dict) and key in data))
    if type(data["schema"]) is not int or data["schema"] != 1:
        raise ValueError(f"unsupported schema for {path.name}")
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
            if not re.fullmatch(r"[a-z][a-z0-9-]*(?:\.[a-z][a-z0-9-]*)+", row["id"]):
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


def _revisions(root, manifest):
    # Preserve the original history. New cases own their own pins.
    if not isinstance(manifest["revisions"], list) or not manifest["revisions"]:
        raise ValueError("missing case revisions")
    yield from manifest["revisions"]
    for folder in sorted(root.iterdir()):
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


def _catalog(root):
    manifest = _read(root / "manifest.json", "core_sha256", "revisions")
    rows = _inventory(root, manifest)
    ids = {row["id"] for row in rows}
    definitions = {}
    for pins in _revisions(root, manifest):
        _fields(pins, "id", "revision", *PARTS)
        _text(pins["id"], "case id")
        if pins["id"] not in ids:
            raise ValueError("case outside the Core inventory")
        versions = definitions.setdefault(pins["id"], {})
        _version(pins["revision"])
        if pins["revision"] != len(versions) + 1:
            raise ValueError("duplicate, missing or out-of-order revision")
        parts = {}
        for kind in PARTS:
            pin = pins[kind]
            _fields(pin, "version", "sha256")
            _version(pin["version"])
            _text(pin["sha256"], f"{kind} digest")
            path = root / pins["id"] / f"{kind}-v{pin['version']}.json"
            optional = ("provider_replies",) if kind == "script" else ()
            parts[kind] = _read(path, *PARTS[kind], digest=pin["sha256"], optional=optional)
            _version(parts[kind]["version"])
            if parts[kind]["version"] != pin["version"]:
                raise ValueError(f"version mismatch for {kind}")
        packet = Case(pins, **parts)
        _validate_case(packet)
        versions[pins["revision"]] = packet
    for row in rows:
        row["revision"] = max(definitions.get(row["id"], {}), default=None)
    return rows, definitions


def inventory(root=ROOT):
    """One row per approved behavior, independent of trial configuration."""
    rows, _ = _catalog(root)
    return rows


def _select(definitions, case_id, revision):
    versions = definitions.get(case_id, {})
    if revision is None:
        revision = max(versions, default=None)
    if type(revision) is not int or revision not in versions:
        raise ValueError("no definition for this Core case and revision")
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


def validate(case_id=None, revision=None, *, root=ROOT):
    """Check all history. Report catalog-wide counts and the selected input pins."""
    rows, definitions = _catalog(root)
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
    commands.add_parser("list", help="list Core contrasts with their latest definition revision, if any")
    check = commands.add_parser("validate", help="validate all revisions and show selected input pins")
    check.add_argument("--case", help="require a worked definition for this Core ID")
    check.add_argument("--revision", type=int, help="select a retained revision of --case")
    args = parser.parse_args()
    try:
        if args.command == "list":
            result = inventory(args.root)
        else:
            result = validate(args.case, args.revision, root=args.root)
    except ValueError as error:
        parser.error(str(error))
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
