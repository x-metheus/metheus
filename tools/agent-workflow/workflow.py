#!/usr/bin/env python3
"""Keep a private, revision-bound task handoff. See README.md for JSON inputs."""

import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import tempfile


AXES = ("standards", "spec")
LISTS = ("owned_resources", "pending_tasks", "owner_decisions")
ROLES = ("implementation", "tests", "shared")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def text(value):
    return isinstance(value, str) and bool(value.strip())


def strings(values):
    return isinstance(values, list) and all(map(text, values)) and len(set(values)) == len(values)


def unique_object(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs), "duplicate JSON key")
    return obj


def git(*args):
    return subprocess.check_output(["git", "--no-replace-objects", *args]).decode("utf-8", "surrogateescape")


def commit(ref):
    return git("rev-parse", "--verify", "--end-of-options", f"{ref}^{{commit}}").strip()


def tree(revision):
    """Read literal names and modes, including deletions' old names in the base tree."""
    entries = {}
    for record in git("ls-tree", "-rz", "--full-tree", revision).split("\0")[:-1]:
        metadata, path = record.split("\t", 1)
        mode, kind, oid = metadata.split()
        entries[path] = {"mode": mode, "type": kind, "oid": oid}
    return entries


def changes(before, after):
    return sorted(path for path in before.keys() | after.keys() if before.get(path) != after.get(path))


def private(path, directory=False):
    info = path.lstat()
    check = stat.S_ISDIR if directory else stat.S_ISREG
    require(check(info.st_mode) and not getattr(path, "is_junction", lambda: False)(),
            f"unexpected file type at {path}")
    if os.name == "posix":
        require(info.st_uid == os.getuid() and not info.st_mode & 0o077, f"not private: {path}")


def journal(task, create):
    require(re.fullmatch(r"[a-z0-9][a-z0-9_-]{0,79}", task), "use a lowercase task slug")
    root = Path(git("rev-parse", "--git-common-dir").rstrip("\n")) / "agent-workflow"
    directory = root / task
    for folder in (root, directory):
        if create:
            folder.mkdir(mode=0o700, exist_ok=True)
        private(folder, directory=True)
    events = []
    for path in sorted(directory.glob("*.json")):
        require(path.name == f"{len(events):08}.json", "gap in task history")
        private(path)
        events.append(json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=unique_object))
    require(create == (not events), "task already exists" if create else "empty task history")
    return directory, events


def append(directory, index, kind, revision, data):
    event = {"kind": kind, "revision": revision, "at": datetime.now(timezone.utc).isoformat(), **data}
    # Publish a complete event once. Two writers reading the same history cannot lose an update.
    fd, path = tempfile.mkstemp(dir=directory)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as tmp:
            json.dump(event, tmp, indent=2)
            tmp.flush()
            os.fsync(tmp.fileno())
        os.link(path, directory / f"{index:08}.json")
    except FileExistsError as exc:
        raise ValueError("concurrent update, read status and retry") from exc
    finally:
        os.unlink(path)


def latest(events, kind):
    return next((event for event in reversed(events) if event["kind"] == kind), None)


def status(events, head):
    def summary(kind):
        # Late check results for an older SHA must not hide evidence for this checkout.
        event = next((e for e in reversed(events) if e["kind"] == kind and e["revision"] == head),
                     latest(events, kind))
        if not event:
            return None
        result = {k: v for k, v in event.items() if k not in ("rows", "files", "kind")}
        result["stale"] = event["revision"] != head
        if "rows" in event:
            result["covered"] = sorted(event["rows"])
        return result

    facts = {key: [] for key in LISTS}
    for event in events:
        if event["kind"] == "update":
            facts.update({key: event[key] for key in LISTS if key in event})
    return {"base": events[0]["base"], "head": head, "requirements": events[0]["requirements"],
            "review": {axis: summary(axis) for axis in AXES},
            "verification": summary("verification"), "ci": summary("ci"), **facts}


def impact(previous, requirements, base, current):
    rows = previous["rows"] if previous else {}
    before = tree(previous["revision"]) if previous else base
    if previous:
        require(previous["files"] == evidence(rows, base, before), "inconsistent previous evidence index")
    changed = changes(before, current)
    unclassified = sorted(set(changed) - (previous["files"].keys() if previous else set()))
    direct, shared = {}, {}
    for key, row in rows.items():
        for group, paths in ((direct, row["implementation"] + row["tests"]), (shared, row["shared"])):
            touched = sorted(set(changed).intersection(paths))
            if touched:
                group[key] = touched
    candidates = set()
    if previous and previous["status"] == "clear" and not unclassified:
        candidates = rows.keys() - direct.keys() - shared.keys()
    affected = requirements.keys() - candidates
    return {"previous": previous["report"] if previous else None,
            "previous_revision": previous["revision"] if previous else None, "changed": changed,
            "unclassified": unclassified, "direct": direct, "shared": shared,
            "retrace": {k: rows[k]["implementation"] for k in sorted(affected) if k in rows},
            "needs_review": sorted(affected), "reuse_candidates": sorted(candidates)}


def reconcile(data, axis, events, head, base, current):
    required = {"base", "revision", "reviewer", "report", "status", "reconciliation", "rows"}
    require(required <= data.keys() <= required | {"reuse", "reuse_from"}, "invalid review fields")
    require(data["base"] == events[0]["base"] and data["revision"] == head, "wrong review base or head")
    require(all(text(data[k]) for k in ("reviewer", "report", "reconciliation")), "missing review details")
    require(data["status"] in ("clear", "findings"), "expected clear or findings")
    for event in events:
        if event["kind"] in AXES:
            require(event["report"] != data["report"], "use a new independent report")
            if event["kind"] != axis:
                require(event["reviewer"] != data["reviewer"], "use independent reviewers")

    rows = data["rows"]
    reuse = data.get("reuse", [])
    require(isinstance(rows, dict) and strings(reuse), "expected rows object and distinct reuse IDs")
    requirements = events[0]["requirements"]
    require(rows.keys().isdisjoint(reuse) and rows.keys() | set(reuse) == requirements.keys(),
            "cover each requirement exactly once")
    require(bool(reuse) == ("reuse_from" in data), "supply reuse_from only with reused rows")
    if reuse:
        previous = latest(events, axis)
        plan = impact(previous, requirements, base, current)
        require(data.get("reuse_from") == plan["previous"] and set(reuse) <= set(plan["reuse_candidates"]),
                "reuse requires unchanged candidates from the latest report on this axis")
        rows.update({key: previous["rows"][key] for key in reuse})

    return {**data, "files": evidence(rows, base, current)}


def evidence(rows, base, current):
    files = {}
    for key, row in rows.items():
        require(isinstance(row, dict) and row.keys() == {*ROLES, "conclusion"} and text(row["conclusion"])
                and all(strings(row[role]) for role in ROLES) and any(row[role] for role in ROLES),
                f"invalid evidence for {key}")
        for role in ROLES:
            for path in row[role]:
                require(path in current or path in base, f"unknown tracked path: {path!r}")
                files[path] = {"base": base.get(path), "head": current.get(path)}
    diff = changes(base, current)
    require(diff, "empty review diff")
    missing = sorted(set(diff) - files.keys())
    require(not missing, f"unclassified final paths: {missing}")
    return files


def run(args):
    command = args.command
    if command in ("init", "update", "review"):
        data = json.load(sys.stdin, object_pairs_hook=unique_object)
        require(isinstance(data, dict) and data, "expected a nonempty JSON object")
    head = commit("HEAD")
    directory, events = journal(args.task, command == "init")
    kind, revision = command, head
    if command == "status":
        return status(events, head)
    if command == "history":
        return events
    base_sha = commit(args.base) if command == "init" else events[0]["base"]
    require(git("merge-base", base_sha, head).strip() == base_sha, "base must be an ancestor of HEAD")
    if command == "init":
        require(all(map(text, data.keys())) and all(map(text, data.values())), "expected ID to title mapping")
        data = {"base": base_sha, "requirements": data}
    elif command == "update":
        require(data.keys() <= set(LISTS) and all(map(strings, data.values())), "invalid task lists")
    elif command == "record":
        kind, revision = args.check, commit(args.revision)
        require(revision == args.revision, "supply the full tested commit SHA")
        require(text(args.report) or (kind == "ci" and args.report is None), "missing verification report")
        data = {"status": args.status, "report": args.report}
    else:
        kind = args.axis
        base, current = tree(base_sha), tree(head)
        if command == "impact":
            return {"base": base_sha, "head": head, "axis": kind,
                    **impact(latest(events, kind), events[0]["requirements"], base, current)}
        data = reconcile(data, kind, events, head, base, current)
    require(head == commit("HEAD"), "HEAD moved, retry")
    append(directory, len(events), kind, revision, data)
    return {"saved": kind, "revision": revision, "stale": revision != head}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("task", help="repository-local lowercase task slug")
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("init", help="read requirement ID to title mapping from stdin").add_argument("base")
    commands.add_parser("update", help="read task lists to replace from stdin")
    commands.add_parser("status", help="show current handoff and stale flags")
    commands.add_parser("history", help="show all records including evidence and hashes")
    for name, help_text in (("impact", "plan a review"), ("review", "read reconciled review from stdin")):
        commands.add_parser(name, help=help_text).add_argument("axis", choices=AXES)
    record = commands.add_parser("record", help="index a check at its actual revision")
    record.add_argument("check", choices=("verification", "ci"))
    record.add_argument("revision")
    record.add_argument("status", choices=("pending", "passed", "failed", "cancelled"))
    record.add_argument("report", nargs="?")
    try:
        print(json.dumps(run(parser.parse_args()), indent=2))
    except (OSError, ValueError, KeyError, TypeError, subprocess.CalledProcessError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
