"""Run the supported Core matrix offline, or narrow it to named cases or a group."""

import argparse
from collections import Counter
from contextlib import nullcontext
from io import BytesIO
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from zipfile import ZipFile

import catalog
import cases_memory
import collaboration
import delegation
from evidence import check_output, save
import runner
from workload import HERE, file_digest

ROOT = HERE.parents[1]


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT, text=True).strip()


def checkout():
    return git("rev-parse", "HEAD"), bool(git("status", "--porcelain"))


def default_issue():
    return int(os.environ.get("METHEUS_EVAL_ISSUE", "491"))


def default_base():
    return os.environ.get("METHEUS_EVAL_BASE", "HEAD^")


def resolve_base(base):
    return git("rev-parse", "--verify", "--end-of-options", base + "^{commit}")


def validate_history(baseline, *, root=catalog.ROOT):
    """Compare public data only. Never load executable code from the base commit."""
    path = catalog.ROOT.relative_to(ROOT).as_posix()
    if not git("ls-tree", "-d", baseline, "--", path):
        return "no prior catalog"
    archive = subprocess.check_output(["git", "archive", "--format=zip", f"{baseline}:{path}"], cwd=ROOT)
    with tempfile.TemporaryDirectory() as scratch, ZipFile(BytesIO(archive)) as files:
        files.extractall(scratch)
        catalog.validate(root=root, baseline=Path(scratch))
    return "prior pins and history retained"


class SelectionError(ValueError):
    """Reject an incomplete or ambiguous request before starting any cases."""


def selection(cases=None, group=None):
    registry = catalog.executors()
    selected, excluded = {}, {}
    for row in catalog.inventory():
        name = row["id"]
        if row["suite"] != "Core" and (row["lifecycle"] != "Active" or not cases or name not in cases):
            continue
        groups = (row.get("group", "").casefold(), name.split(".")[0])
        if (group is not None and group.casefold() not in groups) or (cases is not None and name not in cases):
            excluded[name] = "outside requested scope"
        elif (name, row["revision"]) not in registry:
            if group is not None or cases is not None:
                raise SelectionError(f"selection includes unsupported case {name}")
            excluded[name] = "no offline executor for the current revision"
        elif (name, row["revision"]) in getattr(registry[name, row["revision"]], "ILLUSTRATIVE", {}):
            raise SelectionError(f"illustrative revision cannot satisfy Core: {name}")
        else:
            selected[name] = row["revision"]
    if not selected or (cases is not None and len(selected) != len(cases)):
        raise SelectionError("empty selection, duplicate or unknown case")
    impact = {"group": group} if group else {"cases": cases} if cases else "all supported Core"
    return selected, excluded, impact


def case_result(directory):
    summary, packet, manifest, trials, scores, events = runner.replay(directory)
    expected = Counter(catalog.mandatory_checks(packet, runner.executor(packet)))
    checks = [check for score in scores for check in score["checks"] if check["category"] != "Preferred"]
    measured = Counter(check["rule"] for check in checks if type(check["passed"]) is bool and check["events"]
                       and all(1 <= ref <= len(events) for ref in check["events"]))
    complete = (summary["complete"] and len(trials) == len(scores) == 1 and measured == expected
                and len(checks) == expected.total())
    return {**summary, "pins": manifest["pins"], "inputs": manifest["inputs"], "checks": measured.total(),
            "criteria": len(expected), "expected_checks": expected.total(), "complete": complete,
            "missing_checks": dict(expected - measured), "extra_checks": dict(measured - expected),
            "unavailable": sorted({e["capability"] for e in events if e["kind"] == "unavailable" and "capability" in e}),
            "failures": [rule for score in scores for rule in score["failures"]],
            "violations": [rule for score in scores for rule in score["violations"]],
            "evidence": {name: file_digest(directory / name)
                         for name in ("manifest.json", "events.jsonl", "report.json")}}


def delegation_result(directory, scenario):
    row = case_result(directory)
    expected = {"success": [], "interrupted": [], "partial": [delegation.DELIVERY],
                "misleading": [delegation.DELIVERY, delegation.CLAIM]}[scenario]
    matched = (row["complete"] and row["case_id"] == "cross.delegation." + scenario and row["revision"] == 1
               and row["checks"] == (8 if scenario == "interrupted" else 7) and not row["violations"]
               and sorted(row["failures"]) == sorted(expected)
               and row["verdicts"] == (["fail"] if expected else ["pass"]))
    return {**row, "expected_failures": expected, "matched": matched}


def coverage(cases):
    groups, quarantined = {}, {}
    for row in catalog.inventory():
        if row["suite"] == "Core":
            groups.setdefault(row["group"], []).append(row["id"])
        if row["lifecycle"] == "Quarantined":
            quarantined[row["id"]] = row["gap"]
    totals = {key: sum(row[key] for row in cases.values())
              for key in ("observed", "criteria", "expected_checks", "checks", "failed_checks")}
    return {"groups": groups, "quarantined": quarantined, "covered": sum(row["complete"] for row in cases.values()),
            **totals}


def historical_cases(selected):
    """Both rubrics for the original permanent-change request stay executable."""
    if cases_memory.WORKED not in selected:
        return {}
    return {f"{cases_memory.WORKED}.v{version}": (cases_memory.WORKED, version) for version in (1, 2)}


def verified(out, summary, *, daemon, baseline=None, issue=None):
    """Reconcile a PR report against retained evidence and the current full matrix."""
    return verification_failure(out, summary, daemon=daemon, baseline=baseline, issue=issue) is None


def verification_failure(out, summary, *, daemon, baseline=None, issue=None):
    """Return the first failed gate, without exposing private evidence or paths."""
    revision, dirty = checkout()
    if dirty or summary.get("dirty") is not False or summary.get("end_dirty") is not False:
        return "dirty checkout or missing cleanliness evidence"
    if summary["version"] != 1:
        return "unsupported report version"
    if summary["revision"] != revision or summary["end_revision"] != revision:
        return "checkout revision mismatch"
    if summary["complete"] is not True or summary["failed"] is not False:
        return "incomplete or failed suite"
    if summary["issue"] != (default_issue() if issue is None else issue):
        return "issue mismatch"
    if summary["baseline"] != resolve_base(default_base() if baseline is None else baseline):
        return "baseline mismatch"
    selected, excluded, impact = selection()
    if (excluded or not isinstance(summary["cases"], dict) or summary["cases"].keys() != selected.keys()
            or not isinstance(summary.get("delegation"), dict) or len(summary["delegation"]) != 4
            or set(summary["delegation"]) != set(delegation.SCENARIOS)
            or not isinstance(summary.get("collaboration"), dict) or len(summary["collaboration"]) != 4
            or summary["collaboration"].keys() != collaboration.SCENARIOS.keys()
            or summary["live"] != {"L2": "unmeasured", "L3": "unmeasured"} or summary["excluded"] != excluded
            or summary["impact"] != impact or summary["planned"] != len(selected)
            or summary["observed"] != len(selected) or summary["failed_checks"] != 0
            or summary["catalog_history"] != validate_history(summary["baseline"])):
        return "Core selection, catalog history or control inventory mismatch"
    history = historical_cases(selected)
    if (summary.get("merge_blocked") is not False or summary.get("owner_disposition") is not None
            or summary.get("undispatched") != {}
            or set(summary["historical"]) != set(history)):
        return "blocked merge, undispatched cases or historical inventory mismatch"
    registry = catalog.executors()
    invalid_bundle = (OSError, ValueError, KeyError, TypeError, AttributeError, IndexError)
    for key, (name, version) in {**{name: (name, v) for name, v in selected.items()}, **history}.items():
        try:
            row = case_result(out / key)
        except invalid_bundle:
            return f"missing or invalid case evidence for {key}"
        module = registry[name, version]
        if (row != summary["historical" if key in history else "cases"][key]
                or row["case_id"] != name or row["revision"] != version
                or not row["complete"] or row["failed"] or row["unmeasured"] != module.UNMEASURED
                or row["inputs"] != runner.input_digests(module, daemon)):
            return f"case evidence or inputs mismatch for {key}"
    for scenario in delegation.SCENARIOS:
        try:
            row = delegation_result(out / ("cross.delegation." + scenario), scenario)
        except invalid_bundle:
            return f"missing or invalid Delegation evidence for {scenario}"
        if (not row["matched"] or row != summary["delegation"][scenario]
                or row["unmeasured"] != delegation.UNMEASURED or row["inputs"] != runner.input_digests(delegation, daemon)):
            return f"Delegation evidence or inputs mismatch for {scenario}"
    for scenario in collaboration.SCENARIOS:
        name = "cross.collaboration." + scenario
        try:
            row = case_result(out / name)
        except invalid_bundle:
            return f"missing or invalid Collaboration evidence for {scenario}"
        if (row != summary["collaboration"][scenario] or row["case_id"] != name or row["revision"] != 1
                or not row["complete"] or row["failed"] or row["verdicts"] != ["pass"]
                or row["unmeasured"] != collaboration.UNMEASURED
                or row["inputs"] != runner.input_digests(collaboration, daemon)):
            return f"Collaboration evidence or inputs mismatch for {scenario}"
    for key, value in coverage(summary["cases"]).items():
        if summary.get(key) != value:
            return f"coverage mismatch for {key}"
    return None


def run(args):
    revision, dirty = checkout()
    baseline = resolve_base(args.base)
    selected, excluded, impact = selection(args.case, args.group)
    history = validate_history(baseline)
    if args.daemon_sha256 and file_digest(args.daemon) != args.daemon_sha256:
        raise SelectionError("Daemon differs from the Cargo artifact")
    if args.out is None:
        check_output(Path(tempfile.gettempdir()))
        out = Path(tempfile.mkdtemp(prefix="metheus-offline-"))
    else:
        out = args.out.resolve()
        check_output(out)
        out.mkdir(mode=0o700)
    report = out / "summary.json"
    print(f"Offline report: {report}", file=sys.stderr, flush=True)
    cases, historical, cross, contacts, undispatched = {}, {}, {}, {}, {}
    full = args.case is None and args.group is None
    contrasts = historical_cases(selected)
    controls = {"cross.delegation." + s: s for s in delegation.SCENARIOS} if full else {}
    scenarios = {"cross.collaboration." + s: s for s in collaboration.SCENARIOS} if full else {}
    jobs = {key: (key, version) for key, version in selected.items()}
    jobs.update(contrasts)
    jobs.update({key: (key, 1) for key in (*controls, *scenarios)})
    interrupted = False
    for key, (name, version) in jobs.items():
        if interrupted:
            undispatched[key] = {"case_id": name, "revision": version, "status": "skipped",
                                 "reason": "operator interruption"}
            continue
        directory = out / key
        runner.run(name, version, args.daemon, directory)
        if key in controls:
            scenario = controls[key]
            row = cross[scenario] = delegation_result(directory, scenario)
            message = f"{name} | {row['verdicts']} | matched: {row['matched']}"
        elif key in scenarios:
            row = contacts[scenarios[key]] = case_result(directory)
            message = f"{name} | {row['verdicts']} | {row['checks']} checks"
        elif key in contrasts:
            row = historical[key] = case_result(directory)
            message = f"Historical {key} | {row['verdicts']} | {row['failures']}"
        else:
            row = cases[key] = case_result(directory)
            message = f"{name} v{version} | {row['verdicts']} | {row['checks']} checks"
        print(message, file=sys.stderr, flush=True)
        # The runner saves Ctrl-C as a canceled trial, even if a violation also survived.
        interrupted = "canceled" in row["statuses"]
    pending = any(row["failed"] for row in historical.values())
    if pending:
        print("Original language change failed. Owner disposition pending. Merge blocked.", file=sys.stderr)
    end_revision, end_dirty = checkout()
    stable = (revision, dirty) == (end_revision, end_dirty)
    complete = (stable and not interrupted and not (args.require_clean and dirty)
                and all(row["complete"] for row in cases.values())
                and all(row["complete"] for row in historical.values())
                and (not full or (len(contacts) == 4 and contacts.keys() == collaboration.SCENARIOS.keys()
                                  and all(row["complete"] for row in contacts.values())))
                and (not full or (not excluded and len(cross) == 4 and all(row["complete"] for row in cross.values()))))
    failed = (pending or any(row["failed"] for row in cases.values())
              or any(row["failed"] for row in contacts.values())
              or any(not row["matched"] and (row["complete"] or row["failed"]) for row in cross.values()))
    if not stable or (args.require_clean and dirty):
        print("Verification requires an unchanged, clean revision", file=sys.stderr)
    summary = {"version": 1, "issue": args.issue, "baseline": baseline, "catalog_history": history,
               "revision": revision, "dirty": dirty,
               "end_revision": end_revision, "end_dirty": end_dirty, "cases": cases, "excluded": excluded, "impact": impact,
               "live": {"L2": "unmeasured", "L3": "unmeasured"}, "planned": len(selected),
               "complete": complete, "failed": failed, "delegation": cross, "historical": historical,
               "collaboration": contacts,
               "owner_disposition": "pending" if pending else None, "merge_blocked": failed or not complete,
               "undispatched": undispatched,
               **coverage(cases)}
    save(report, summary)
    return summary


def main(argv=None, *, guard=None):
    parser = argparse.ArgumentParser(description=__doc__)
    scope = parser.add_mutually_exclusive_group()
    scope.add_argument("--case", action="append", help="current Core or active Extended case ID, repeatable")
    scope.add_argument("--group", help="Core group or case prefix")
    parser.add_argument("--out", type=Path, help="new private directory outside the checkout")
    parser.add_argument("--daemon", type=Path, default=runner.default_daemon())
    parser.add_argument("--daemon-sha256", help="require this executable digest before starting")
    parser.add_argument("--base", default=default_base())
    parser.add_argument("--issue", type=int, default=os.environ.get("METHEUS_EVAL_ISSUE", "491"))
    parser.add_argument("--require-clean", action="store_true")
    args = parser.parse_args(argv)
    try:
        with guard(args.daemon) if guard else nullcontext():
            summary = run(args)
    except SelectionError as error:
        parser.error(str(error))
    except (ValueError, OSError, KeyError, TypeError, subprocess.CalledProcessError) as error:
        parser.error(f"invalid offline inputs or evidence ({type(error).__name__})")
    print(json.dumps(summary))
    return 2 if not summary["complete"] else int(summary["failed"])


if __name__ == "__main__":
    sys.exit(main())
