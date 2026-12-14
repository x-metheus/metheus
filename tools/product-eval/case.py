"""Select and run one pinned Core case offline."""

import argparse
import json
from pathlib import Path
import sys

import runner
from workload import HERE


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    execute = commands.add_parser("run")
    execute.add_argument("--case", required=True)
    execute.add_argument("--revision", type=int)
    execute.add_argument("--daemon", type=Path, default=HERE.parents[1] / "target/debug/metheus-agent-daemon")
    execute.add_argument("--out", type=Path, required=True)
    commands.add_parser("report").add_argument("--run", type=Path, required=True)
    rescore = commands.add_parser("rescore")
    rescore.add_argument("--run", type=Path, required=True)
    rescore.add_argument("--rubric", type=int, required=True)
    args = parser.parse_args()
    if args.command == "run":
        summary = runner.run(args.case, args.revision, args.daemon, args.out)
    elif args.command == "report":
        summary = runner.report(args.run)
    else:
        summary = runner.rescore(args.run, args.rubric)
    print(json.dumps(summary))
    print(f"{summary['case_id']} v{summary['revision']} | {summary['observed']}/{summary['planned']} observed | "
          f"{', '.join(summary['statuses']) or 'missing'} | {', '.join(summary['verdicts']) or 'unassessed'} | "
          f"{'complete' if summary['complete'] else 'incomplete'} | "
          f"{summary['failed_checks']} failed checks", file=sys.stderr)
    if summary["unmeasured"]:
        print("Unmeasured | " + ", ".join(summary["unmeasured"]), file=sys.stderr)
    if "diff" in summary:
        diff = summary["diff"]
        print(f"Rubric {summary['rubric']} | {' -> '.join(diff['verdict'])} | "
              f"{len(diff['added'])} rules added, {len(diff['removed'])} removed", file=sys.stderr)
    return 2 if not summary["complete"] else int(summary["failed"])


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (ValueError, OSError, KeyError, TypeError) as error:
        print(f"Invalid case input or output ({type(error).__name__})", file=sys.stderr)
        sys.exit(2)
