"""Run the supported Core matrix offline, or narrow it to named cases or a group."""

import argparse
from io import BytesIO
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from zipfile import ZipFile

import catalog
from evidence import check_output, read_run, save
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
        if row["suite"] != "Core":
            continue
        name = row["id"]
        groups = (row["group"].casefold(), name.split(".")[0])
        if (group is not None and group.casefold() not in groups) or (cases is not None and name not in cases):
            excluded[name] = "outside requested scope"
        elif (name, row["revision"]) not in registry:
            if group is not None or cases is not None:
                raise SelectionError(f"selection includes unsupported case {name}")
            excluded[name] = "no offline executor for the current revision"
        else:
            selected[name] = row["revision"]
    if not selected or (cases is not None and len(selected) != len(cases)):
        raise SelectionError("empty selection, duplicate or unknown Core case")
    impact = {"group": group} if group else {"cases": cases} if cases else "all supported Core"
    return selected, excluded, impact


def case_result(directory):
    summary = runner.report(directory)
    manifest, _, scores, _ = read_run(directory)
    checks = [check for score in scores for check in score["checks"] if check["category"] != "Preferred"]
    measured = sum(check["passed"] is not None for check in checks)
    return {**summary, "pins": manifest["pins"], "inputs": manifest["inputs"], "checks": measured,
            "complete": summary["complete"] and measured > 0,
            "evidence": {name: file_digest(directory / name)
                         for name in ("manifest.json", "events.jsonl", "report.json")}}


def verified(out, summary):
    """Reconcile a PR report against retained evidence and the current full matrix."""
    revision, dirty = checkout()
    if (dirty or summary["dirty"] is not False or summary["end_dirty"] is not False
            or summary["version"] != 1 or summary["revision"] != revision or summary["end_revision"] != revision
            or summary["complete"] is not True or summary["failed"] is not False
            or summary["issue"] != default_issue() or summary["baseline"] != resolve_base(default_base())):
        return False
    selected, excluded, impact = selection()
    if (not isinstance(summary["cases"], dict) or summary["cases"].keys() != selected.keys()
            or summary["live"] != {"L2": "unmeasured", "L3": "unmeasured"} or summary["excluded"] != excluded
            or summary["impact"] != impact or summary["planned"] != len(selected)
            or summary["observed"] != len(selected) or summary["failed_checks"] != 0):
        return False
    daemon = file_digest(runner.default_daemon())
    checks = 0
    for name, version in selected.items():
        row = case_result(out / name)
        if (row != summary["cases"][name] or row["case_id"] != name or row["revision"] != version
                or not row["complete"] or row["failed"] or row["inputs"]["daemon"] != daemon):
            return False
        checks += row["checks"]
    return summary["checks"] == checks > 0


def run(args):
    revision, dirty = checkout()
    baseline = resolve_base(args.base)
    selected, excluded, impact = selection(args.case, args.group)
    history = validate_history(baseline)
    if args.out is None:
        check_output(Path(tempfile.gettempdir()))
        out = Path(tempfile.mkdtemp(prefix="metheus-offline-"))
    else:
        out = args.out.resolve()
        check_output(out)
        out.mkdir(mode=0o700)
    report = out / "summary.json"
    print(f"Offline report: {report}", file=sys.stderr, flush=True)
    cases = {}
    for name, version in selected.items():
        directory = out / name
        runner.run(name, version, args.daemon, directory)
        row = case_result(directory)
        cases[name] = row
        print(f"{name} v{version} | {row['verdicts']} | {row['checks']} checks", file=sys.stderr, flush=True)
    end_revision, end_dirty = checkout()
    stable = (revision, dirty) == (end_revision, end_dirty)
    complete = stable and not (args.require_clean and dirty) and all(row["complete"] for row in cases.values())
    if not stable or (args.require_clean and dirty):
        print("Verification requires an unchanged, clean revision", file=sys.stderr)
    summary = {"version": 1, "issue": args.issue, "baseline": baseline, "catalog_history": history,
               "revision": revision, "dirty": dirty,
               "end_revision": end_revision, "end_dirty": end_dirty, "cases": cases, "excluded": excluded, "impact": impact,
               "live": {"L2": "unmeasured", "L3": "unmeasured"}, "planned": len(selected),
               "complete": complete, "failed": any(row["failed"] for row in cases.values()),
               **{key: sum(row[key] for row in cases.values()) for key in ("observed", "checks", "failed_checks")}}
    save(report, summary)
    return summary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    scope = parser.add_mutually_exclusive_group()
    scope.add_argument("--case", action="append", help="current Core case ID, repeatable")
    scope.add_argument("--group", help="Core group or case prefix")
    parser.add_argument("--out", type=Path, help="new private directory outside the checkout")
    parser.add_argument("--daemon", type=Path, default=runner.default_daemon())
    parser.add_argument("--base", default=default_base())
    parser.add_argument("--issue", type=int, default=os.environ.get("METHEUS_EVAL_ISSUE", "491"))
    parser.add_argument("--require-clean", action="store_true")
    args = parser.parse_args()
    try:
        summary = run(args)
    except SelectionError as error:
        parser.error(str(error))
    except (ValueError, OSError, KeyError, TypeError, subprocess.CalledProcessError) as error:
        parser.error(f"invalid offline inputs or evidence ({type(error).__name__})")
    print(json.dumps(summary))
    return 2 if not summary["complete"] else int(summary["failed"])


if __name__ == "__main__":
    sys.exit(main())
