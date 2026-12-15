"""Read saved Metheus evidence and render a private, descriptive study report offline."""

import argparse
from datetime import date
from hashlib import sha256
import json
import sys
from pathlib import Path

import accounting
import evidence
import plan
import report_fixtures
import report_html
import timing


def _interpret(report):
    """Describe contrasts only. No synthetic measurement can authorize a replacement."""
    reasons = ["Exploratory evidence only. No independent confirmation of superiority.", *report["drift"]]
    if not report["complete"]:
        reasons.append("Incomplete evidence or execution.")
    if report["study"]["total_nanos"] is None:
        reasons.append("Study cost unknown.")
    if not report["comparisons"]:
        reasons.append("Standalone observations only.")
    for arm, roles in report["current"].items():
        for role, current in roles.items():
            measured = report["observations"].get(arm, {}).get(role, {}).get("snapshot")
            if not current or not measured or measured != current:
                reasons.append(f"{arm} {role} — Historical snapshot {measured or 'unknown'}. "
                               f"Current snapshot {current or 'unknown'} unmeasured.")
    losses = []
    for link in report["comparisons"]:
        note = f"{link['candidate']} vs {link['control']}"
        if not link["paired"]:
            reasons.append(f"{note} — No decisive pairs.")
        elif not link["interval_95"] or link["interval_95"]["low_pp"] <= 0:
            reasons.append(f"{note} — Insufficient precision to establish improvement.")
        if link["partial"]:
            reasons.append(f"{note} — Missing pairs reduce the scope.")
        if link["losses"]:
            reasons.append(f"{note} — Observed regressions require review.")
            for pair in link["pairs"]:
                if pair["difference"] < 0:
                    losses.append(pair["trial_ids"][link["candidate"]])
    verdicts = {key: verdict for arm in report["full"].values() for key, verdict in arm["verdicts"].items()}
    violations = {key for key, verdict in verdicts.items() if verdict == "violation"}
    if violations:
        reasons.append("Known violations require review.")
    # A control failure can be evidence of a gain, never a counterexample to that gain.
    candidates = {link["candidate"] for link in report["comparisons"]} or set(report["full"])
    eligible = [key for key in verdicts if report["samples"][key]["planned"]["arm"] in candidates]
    examples = ([key for key in losses if key in violations]
                or [key for key in eligible if key in violations] or losses
                or [key for key in eligible if verdicts[key] == "fail"])
    report.update(decision="abstain", limitations=reasons, counterexample=examples[0] if examples else None)


def _event_gaps(manifest, observed, judged, events):
    gaps = {}
    if events.keys() - {row["trial_id"] for row in manifest["planned"]}:
        raise ValueError("unexpected trial events")
    for key, records in events.items():
        if key not in observed:
            gaps[key] = {"unfinalized": True}
        elif observed[key].get("events_sha256") != evidence.digest(records):
            raise ValueError("events differ from saved trial")
    for key, trial in observed.items():
        sequences = {row["seq"] for row in events.get(key, [])}
        checks = judged.get(key, {}).get("checks", [])
        missing = {seq for check in checks for seq in check.get("events", []) if seq not in sequences}
        if missing or ("events_sha256" in trial and key not in events):
            gaps[key] = {"missing_stream": key not in events, "missing_sequences": sorted(missing)}
    return gaps


def _summary_flags(manifest, summary):
    if summary is None:
        return True, False
    if (summary.get("run_id", manifest["run_id"]) != manifest["run_id"]
            or type(summary["complete"]) is not bool or type(summary["failed"]) is not bool):
        raise ValueError("invalid run summary")
    return summary["complete"], summary["failed"]


def unfinished(rows, stop, ledger, events, observed):
    """Classify missing final reports without manufacturing trials or verdicts."""
    started = {key for key, stream in events.items() if stream}
    if ledger:
        started.update(row["trial_id"] for row in ledger.get("sessions", []))
        started.update(row["trial_id"] for row in ledger["attempts"])
    reason = (stop or {}).get("reason")
    progress = {key: "unfinalized" for key in started.difference(observed)}
    for row in rows:
        key = row["trial_id"]
        if key in observed or key in progress:
            continue
        if row["status"] == "incomplete":
            progress[key] = "incomplete evidence"
        elif row["status"] == "undispatched" and reason and reason != "completed":
            progress[key] = "undispatched"
    suffix = f": {reason}" if reason and reason != "completed" else ""
    return {key: {"started": key in started, "reason": state + suffix} for key, state in progress.items()}


def build(manifest, trials, assessments, receipts=(), *, events=None, observations=None,
          current=None, summary=None, interrupted=False, synthetic=False, trial_manifests=None, snapshot_gaps=(),
          assessment_gaps=None, saved_assessments=None, **options):
    """Extend accounting.summarize without changing its full and matched populations."""
    observed = {t["trial_id"]: t for t in trials}
    judged = {a["trial_id"]: a for a in assessments}
    events = events or {}
    gaps = _event_gaps(manifest, observed, judged, events)
    for key, issue in (assessment_gaps or {}).items():
        gaps.setdefault(key, {})[issue] = True
    # Apply reconciliation gaps to the comparison only. Preserve every original judgment below.
    checked = [dict(score, gaps=["missing event evidence"]) if score["trial_id"] in gaps else score
               for score in assessments]
    if summary and "profile" in manifest and "runner_inputs" not in manifest:
        # Early previews lacked executor and language checks. Use the frozen
        # activation outcomes, never the executors installed on the reader.
        options["legacy_gaps"] = {row["trial_id"]: row["reasons"] for row in summary.get("rows", [])
                                  if row["status"] == "unavailable" and row.get("reasons")}
    ledger = options.get("ledger")
    stop = (ledger or {}).get("stop") or (summary or {}).get("stop")
    progress = unfinished((summary or {}).get("rows", []), stop, ledger, events, observed)
    report = accounting.summarize(manifest, trials, checked, receipts, trial_manifests=trial_manifests,
                                  progress=progress, **options)
    report["evidence_gaps"] = gaps
    samples = {}
    for row in manifest["planned"]:
        key = row["trial_id"]
        samples[key] = {"planned": row, "trial": observed.get(key), "assessment": judged.get(key),
                        "manifest": (trial_manifests or {}).get(key), "events": events.get(key)}
    for key, original in (saved_assessments or {}).items():
        samples[key]["saved_assessment"] = original
    report["samples"] = samples
    runs = manifest.get("scheduled_runs")
    measured = {key: timing.verified_trial(trial, events[key], manifest)
                if key in events and ("timing" in trial or manifest.get("timed")) else trial
                for key, trial in observed.items()}
    partial = {key: timing.measure(stream, scheduled_runs=runs) for key, stream in events.items()
               if key not in observed}
    for _, groups in accounting.populations(report):
        for group in groups:
            ids = group["trial_ids"]
            group["timing"] = timing.summarize([measured[k] for k in ids if k in measured],
                                               [judged[k] for k in ids if k in judged], planned=len(ids),
                                               scheduled_runs=runs, partial=[partial[k] for k in ids if k in partial])
    status = report["reconciliation"]
    if assessment_gaps:
        status["complete"] = False
    complete, failed = _summary_flags(manifest, summary)
    profile = manifest.get("profile", manifest)
    if (synthetic or manifest.get("settings", {}).get("model") == "scripted-model"
            or ("pins" in manifest and "offline" in report["full"])):
        report["synthetic"] = True
    report.update(question=profile.get("question", manifest["planned"][0]["goal"]),
                  scope=profile.get("scope", manifest["planned"][0]["case_id"]),
                  treatment=profile.get("differences", []),
                  manifest=manifest, observations=observations or {}, current=current or {},
                  source_summary=summary, interrupted=interrupted,
                  complete=status["complete"] and not interrupted and complete,
                  failed=status["failed"] or failed)
    for name in snapshot_gaps:
        evidence.snapshot_gap(report, name)
    _interpret(report)
    return report


def save_inputs(run, manifest, trials, assessments, receipts=(), *, recovered=False, **options):
    """Save one final, private snapshot in an existing study directory for offline review."""
    evidence.check_output(run)
    inputs = dict(manifest=manifest, trials=trials, assessments=assessments, receipts=list(receipts), **options)
    path = run / ("recovered-study.json" if recovered else "study.json")
    evidence.save(path, {"version": 1, "inputs": inputs, "inputs_sha256": evidence.digest(inputs)})


def load_inputs(path):
    saved = json.loads(path.read_bytes())
    inputs = saved["inputs"]
    if (type(saved["version"]) is not int or saved["version"] != 1
            or saved["inputs_sha256"] != evidence.digest(inputs)):
        raise ValueError("invalid study version or input digest")
    return inputs


def _standalone(run):
    import runner
    import workload

    manifest, trials, saved, events, summary = evidence.read_bundle(run)
    row, = manifest["planned"]
    key = row["trial_id"]
    inputs = dict(manifest=manifest, trials=trials, assessments=saved, summary=summary,
                  events={key: events} if trials or events else {})
    if (len(trials) != 1 or len(saved) != 1 or saved[0]["trial_id"] != key
            or saved[0]["run_id"] != manifest["run_id"]):
        return inputs  # Reconcile missing or ambiguous rows without synthesizing judgments.
    trial, = trials
    try:
        if "pins" in manifest:
            _, scores = runner.replay_scores(manifest, trials, events)
            compatible = evidence.digest(scores) == evidence.digest(saved)
        elif row["case_id"] == "small-text":
            scores = [workload.assess(manifest, trial, events)]
            compatible = workload.compatible(saved, scores[0])
        else:
            raise ValueError("unknown historical scorer")
    except (KeyError, TypeError, ValueError, OSError, ImportError):
        # An absent historical revision cannot prove a pass. Retain its adverse judgment
        # with its evidence binding and explicitly mark it as unreplayed.
        scores = saved
        issue = "assessment_unverified"
    else:
        if compatible:
            if scores != saved:
                inputs.update(assessments=scores, saved_assessments={key: saved[0]})
            return inputs
        issue = "assessment_mismatch"
    # Show the original separately. Only an adverse finding can survive a replay gap.
    inputs.update(assessments=[s for s in scores if s["verdict"] in ("fail", "violation")],
                  saved_assessments={key: saved[0]}, assessment_gaps={key: issue})
    return inputs


def read(run):
    """Read saved evidence. Inspect also replays its mechanical integrity checks offline."""
    gaps = []
    if (run / "study.json").exists():
        try:
            inputs = load_inputs(run / "study.json")
        except (KeyError, OSError, TypeError, ValueError):
            if not (run / "recovered-study.json").exists():
                raise
            inputs = load_inputs(run / "recovered-study.json")
            activation = json.loads((run / "activation.json").read_bytes())
            plan.frozen_digest(inputs["manifest"], expected_sha256=activation["study_sha256"])
            gaps.append("study.json")
    elif (run / "plan.json").exists():
        import inspect_adapter
        inputs = inspect_adapter.read_inputs(run)
    else:
        inputs = _standalone(run)
    if (run / "interrupted.json").exists():
        inputs["interrupted"] = True
    source = run / "summary.json"
    if source.exists():
        try:
            saved = json.loads(source.read_bytes())
            if not isinstance(saved, dict):
                raise ValueError("invalid run summary")
            complete, failed = _summary_flags(inputs["manifest"], saved)
        except (AttributeError, KeyError, OSError, TypeError, ValueError):
            gaps.append(source.name)
        else:
            if inputs.get("summary") is None:
                inputs["summary"] = saved
            elif inputs["summary"] != saved:
                prior = inputs["summary"]
                inputs["summary"] = dict(prior, saved_summary=saved, complete=complete and prior["complete"],
                                         failed=failed or prior["failed"])
                gaps.append(source.name)
    return build(**inputs, snapshot_gaps=gaps)


def preview_export(run, *, measured_on):
    """Return the exact local aggregate bytes, or None when nothing qualifies."""
    if date.fromisoformat(measured_on).isoformat() != measured_on:
        raise ValueError("expected a measurement date in YYYY-MM-DD format")
    report = read(run)
    # Historical evidence remains readable. Disclosure still requires current
    # public suite membership or the exact published prototype.
    manifest = report["manifest"]
    if "profile" in manifest:
        try:
            plan.validate(manifest)
        except (ValueError, OSError, KeyError, TypeError):
            return None
        if any(case.get("suite") != "Core" for case in manifest["cases"].values()):
            return None
    elif report["manifest_sha256"] != evidence.digest(report_fixtures.population()[0]):
        return None
    arms = []
    for arm in report["full"].values():
        cases = {cell["case_id"] for cell in arm["cells"] if cell["decisive"]}
        if len(cases) < 3:
            continue
        arms.append({"label": f"Arm {len(arms) + 1}", "cases_with_decisions": len(cases),
                     "planned": arm["planned"], "decisive": arm["decisive"], "passes": arm["passes"]})
    if not arms:
        return None
    limitations = ["Descriptive only. No claim beyond the tested cases and snapshots.",
                   "Small arms and all breakdowns withheld. Costs omitted."]
    if not report["complete"]:
        limitations.append("Incomplete evidence or execution.")
    document = {
        "version": 1, "measured_on": measured_on,
        "synthetic": True if report["synthetic"] is True else None,
        "method": "Full arms, one vote per decisive trial. Repeats count separately.",
        "limitations": limitations, "arms": arms,
    }
    return (json.dumps(document, indent=2, allow_nan=False) + "\n").encode("ascii")


def export(run, out, *, measured_on, review):
    """Ask the owner to review immutable bytes. Only an explicit True authorizes creation."""
    payload = preview_export(run, measured_on=measured_on)
    if payload is None or review(payload) is not True:
        return None
    if preview_export(run, measured_on=measured_on) != payload:
        raise ValueError("aggregate changed during review")
    evidence.check_output(out)
    if out.resolve().is_relative_to(run.resolve()):
        raise ValueError("export outside the evidence directory")
    with evidence.private_output(out) as stream:
        stream.buffer.write(payload)
    return out


def write(report, out):
    """Create an immutable local review in a new private directory."""
    evidence.check_output(out)
    page = report_html.render(report)
    out.mkdir(mode=0o700)
    evidence.save(out / "report.json", report)
    with evidence.private_output(out / "index.html") as stream:
        stream.write(page)
    return out / "report.json"


def _review(payload):
    sys.stdout.buffer.write(payload)
    sys.stdout.buffer.flush()
    # Bind even a redirected answer to this preview. No private digest is displayed.
    response = "approve " + sha256(payload).hexdigest()
    print(f"Type '{response}' to save this local file. Anything else cancels.", file=sys.stderr, flush=True)
    return sys.stdin.readline().strip() == response


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False, exit_on_error=False)
    parser.add_argument("--run", type=Path, required=True)
    parser.add_argument("--out", type=Path, help="new private review directory or new aggregate file for --export")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--preview-export", action="store_true", help="show only the local aggregate JSON")
    mode.add_argument("--export", action="store_true", help="show the aggregate and prompt for separate approval")
    parser.add_argument("--measured-on", help="measurement date for aggregate review (YYYY-MM-DD)")
    # argparse's default errors echo unknown options and their potentially private values.
    try:
        args, extras = parser.parse_known_args()
    except argparse.ArgumentError:
        parser.error("invalid study report options")
    if extras:
        parser.error("unsupported study report options")
    if args.preview_export or args.export:
        if not args.measured_on or args.export != (args.out is not None):
            parser.error("both aggregate modes require --measured-on and only --export requires --out")
        if args.export:
            if export(args.run, args.out, measured_on=args.measured_on, review=_review) is None:
                print("No eligible aggregate or approval canceled.", file=sys.stderr)
                return 2
        else:
            payload = preview_export(args.run, measured_on=args.measured_on)
            if payload is None:
                print("No eligible aggregate.", file=sys.stderr)
                return 2
            sys.stdout.buffer.write(payload)
        return 0
    if args.measured_on is not None:
        parser.error("--measured-on requires aggregate review")
    report = read(args.run)
    print(write(report, args.out or args.run / "review"))
    return 2 if not report["complete"] else int(report["failed"])


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (ValueError, KeyError, TypeError, AttributeError, OSError) as error:
        print(f"Invalid private study input or output ({type(error).__name__})", file=sys.stderr)
        sys.exit(2)
