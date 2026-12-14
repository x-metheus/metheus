"""Blind local review of synthetic examples and saved scripted Conversation runs."""

import argparse
from collections import Counter, defaultdict
import json
from pathlib import Path
import secrets
import sys

import cases_conversation
from evidence import check_output, digest, save
from review_examples import EXAMPLES
from review_rubric import PREFERENCES, RUBRIC
from runner import original_assessment


def _conversation(run):
    packet, _, trial, score, events = original_assessment(run)
    name = packet.pins["id"]
    if name not in cases_conversation.CASES:
        raise ValueError("expected a Conversation trial")
    prompt = packet.bot_input()["text"]
    reply, = packet.script["provider_replies"]
    request, = [e for e in events if e["kind"] == "request" and e["role"] == "main"]
    turn, = [e for e in events if e["kind"] == "turn"]
    if (request["user_sha256"] != digest(prompt) or turn["state"] != "committed"
            or turn["reply_sha256"] != digest(reply) or request["seq"] >= turn["seq"]):
        raise ValueError("missing evidence for the scripted exchange")
    return {"trial": trial, "assessment": score, "pins": packet.pins,
            "events": [{"seq": request["seq"], "kind": "user", "text": prompt},
                       {"seq": turn["seq"], "kind": "final", "text": reply}]}, packet


def compatible(candidates):
    baseline = candidates[0]["pins"]
    return (len({c["trial"]["trial_id"] for c in candidates}) == len(candidates)
            and all(c["pins"][k] == baseline[k] for c in candidates for k in ("case", "fixture", "script")))


def prepare(out, *, example=None, runs=()):
    check_output(out)
    if example and not runs:
        language, bot, candidates = EXAMPLES[example]()
    elif not example and len(runs) in (1, 2):
        candidates, packets = zip(*(_conversation(run) for run in runs))
        candidates = list(candidates)
        if not compatible(candidates):
            raise ValueError("expected distinct trials with equivalent context")
        bot = packets[0].script["initial_bot"]
        language = "zh" if packets[0].pins["id"] == "conversation.feeling" else "en"
    else:
        raise ValueError("choose an example or one or two saved Conversation runs")
    if len(candidates) == 2 and secrets.randbelow(2):
        candidates.reverse()
    session = {"version": 1, "language": language, "bot": bot, "candidates": candidates,
               "source": example or "scripted Conversation", "rubric": RUBRIC,
               "choices": PREFERENCES if len(candidates) == 2 else [],
               "presentations": [secrets.token_hex(16) for _ in candidates]}
    out.mkdir(mode=0o700)
    save(out / "review.json", {"session": session, "sha256": digest(session)})


def _session(out):
    pinned = json.loads((out / "review.json").read_bytes())
    session = pinned["session"]
    if type(session["version"]) is not int or session["version"] != 1 or digest(session) != pinned["sha256"]:
        raise ValueError("unsupported or changed review inputs")
    return session


def presentation(session, swap):
    order = session["candidates"]
    if swap and len(order) != 2:
        raise ValueError("a swap needs two candidates")
    sides = {side: {"events": candidate["events"], "ratings": dict.fromkeys(session["rubric"]["anchors"]),
                    "references": [], "reason": ""}
             for side, candidate in zip("AB", reversed(order) if swap else order)}
    return {"presentation": session["presentations"][swap], "language": session["language"],
            "bot": session["bot"], "rubric": session["rubric"], "sides": sides, "reviewer": "",
            "choices": session["choices"], "preference": None, "reason": ""}


def form(out, *, swap=False):
    return presentation(_session(out), swap)


def _required(text):
    if not isinstance(text, str) or not text.strip():
        raise ValueError("provide a reviewer and reasons")


def _validate(side, template):
    _required(side["reason"])
    refs = side["references"]
    valid = {e["seq"] for e in template["events"]}
    if not isinstance(refs, list) or not refs or any(type(n) is not int or n not in valid for n in refs):
        raise ValueError("cite supporting events on this side")
    ratings = side["ratings"]
    if not isinstance(ratings, dict) or ratings.keys() != template["ratings"].keys():
        raise ValueError("rate every dimension")
    for value in ratings.values():
        if value not in ("unknown", "inapplicable") and (type(value) is not int or value not in range(4)):
            raise ValueError("expected 0–3, unknown or inapplicable")


def _records(out, session):
    records = []
    previous = digest(session)
    for i, path in enumerate(sorted(out.glob("record-*.json")), 1):
        entry = json.loads(path.read_bytes())
        row = entry["record"]
        if (path.name != f"record-{i:06}.json" or row["previous"] != previous or row["id"] != i
                or row["version"] != 1 or digest(row) != entry["sha256"]):
            raise ValueError("changed review history")
        records.append(row)
        previous = entry["sha256"]
    return records


def current(records):
    superseded = {r["override"] for r in records}
    return [r for r in records if r["id"] not in superseded]


def decision(session, ballot):
    """Validate against the frozen presentation and normalize preference to original order."""
    swap = session["presentations"].index(ballot["presentation"])
    expected = presentation(session, swap)
    _required(ballot["reviewer"])
    _required(ballot["reason"])
    if ballot["preference"] not in (session["choices"] or [None]):
        raise ValueError("choose a listed preference")
    fields = {key: ballot[key] for key in ("reviewer", "reason", "preference")}
    expected.update(fields)
    sides = {}
    for label, template in expected["sides"].items():
        side = ballot["sides"][label]
        _validate(side, template)
        sides[label] = {key: side[key] for key in ("ratings", "references", "reason")}
        template.update(sides[label])
    if digest(expected) != digest(ballot):
        raise ValueError("review inputs changed")
    preference = fields["preference"]
    if swap:
        preference = {"A better": "B better", "B better": "A better"}.get(preference, preference)
    return dict(swapped=bool(swap), normalized=preference, sides=sides, **fields)


def snapshot(out):
    session = _session(out)
    return session, _records(out, session)


def submit(out, ballot, *, override=None):
    check_output(out)
    session, records = snapshot(out)
    fields = decision(session, ballot)
    active = current(records)
    if override is not None and (type(override) is not int or override not in {r["id"] for r in active}):
        raise ValueError("override must identify a current review")
    if any(r["reviewer"] == fields["reviewer"] and r["swapped"] == fields["swapped"] and r["id"] != override
           for r in active):
        raise ValueError("reviewer already rated this presentation")
    row = {"version": 1, "id": len(records) + 1, "scorer": "human-v1", "rubric_sha256": digest(session["rubric"]),
           "evidence_sha256": digest(session), "previous": digest(records[-1] if records else session),
           "override": override, **fields}
    save(out / f"record-{row['id']:06}.json", {"record": row, "sha256": digest(row)})
    return row["id"]


def report(out):
    session, records = snapshot(out)
    active = current(records)
    counts = Counter(r["normalized"] for r in active)
    candidates = dict(zip("AB", session["candidates"]))
    ratings = {label: {key: Counter() for key in session["rubric"]["anchors"]} for label in candidates}
    by_reviewer = defaultdict(list)
    for row in active:
        by_reviewer[row["reviewer"]].append(row["normalized"])
        order = "BA" if row["swapped"] else "AB"
        for label, presented in zip(candidates, order):
            for key, value in row["sides"][presented]["ratings"].items():
                ratings[label][key][str(value)] += 1
    differences = {side: [key for key, scores in dimensions.items() if len(scores) > 1]
                   for side, dimensions in ratings.items()}
    pairs = {name: votes for name, votes in by_reviewer.items() if len(votes) == 2}
    return {"version": 1, "advisory": True, "synthetic": True, "source": session["source"],
            "language": session["language"], "rubric": session["rubric"],
            "candidate_sha256": {key: digest(c) for key, c in candidates.items()},
            "objective": {key: c["assessment"] for key, c in candidates.items()},
            "ratings": ratings, "rating_disagreements": differences,
            "records": records, "samples": len(active), "reviewers": len(by_reviewer),
            "counts": {choice: counts[choice] for choice in session["choices"]},
            "disagreement": len(counts.keys() - {"unable to judge"}) > 1,
            "swap_checks": len(pairs), "swap_disagreements": [name for name, (a, b) in pairs.items() if a != b]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    start = commands.add_parser("prepare")
    source = start.add_mutually_exclusive_group(required=True)
    source.add_argument("--example", choices=EXAMPLES)
    source.add_argument("--run", action="append", type=Path, default=[])
    show = commands.add_parser("form")
    show.add_argument("--swap", action="store_true")
    record = commands.add_parser("submit", help="read the filled form from stdin")
    record.add_argument("--override", type=int)
    for command in (start, show, record, commands.add_parser("report")):
        command.add_argument("directory", type=Path)
    args = parser.parse_args()
    if args.command == "prepare":
        prepare(args.directory, example=args.example, runs=args.run)
        return
    if args.command == "form":
        result = form(args.directory, swap=args.swap)
    elif args.command == "submit":
        result = {"id": submit(args.directory, json.load(sys.stdin), override=args.override)}
    else:
        result = report(args.directory)
    print(json.dumps(result, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, KeyError, TypeError, AttributeError) as error:
        print(f"Invalid review input or output ({type(error).__name__})", file=sys.stderr)
        sys.exit(2)
