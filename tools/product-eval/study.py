"""Explicit activation of frozen synthetic studies. Only the controlled loopback peer is supported."""

import argparse
from copy import deepcopy
from dataclasses import dataclass
import json
import os
from pathlib import Path
import subprocess
import sys
import time
from uuid import uuid4

import budget
import cases_conversation
import cases_memory
import contrasts
import evidence
import grader
import inspect_adapter
import metering
import plan
import runner
import study_memory
import study_report
from workload import HERE, file_digest


def revision():
    return subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=HERE, text=True).strip()


def example_profile():
    """Model-free example for the current checkout. Review before approving."""
    profile = json.loads((HERE / "fixtures/study.json").read_bytes())
    arm = profile["arms"][0]
    arm["product_revision"] = revision()
    profile.update(run_id="conversation-" + uuid4().hex, runner_revision=arm["product_revision"],
                   mode="diagnostic", question="Does the scripted exchange survive a metered product turn?",
                   goal="Observe the scripted reply and durable history", counterexample=None,
                   cases=["conversation.casual-chat"], languages=["en"], repeats=1, differences=[],
                   capabilities=["chat"], arms=[arm])
    profile["controls"].update(block="conversation", memory="product-default", clock="system", tools=[])
    profile["recipients"]["simulator"]["data"] = ["synthetic-messages"]
    profile["needs"]["tools"] = "none"
    return profile


def grader_profile(reviews, *, version="grader-v1"):
    """Preview a separate study of already saved synthetic evidence."""
    return grader.profile(example_profile(), grader.snapshots(reviews), version)


def authorize(profile):
    """A matching request cannot enable functionality outside the controlled fixture."""
    if profile["scope"] != "product":
        raise budget.Refused("component and bare-model studies cannot dispatch as product evidence")
    if profile["needs"] != dict(setup="fresh private Daemon Home per trial", tools="none", grader="offline rubric"):
        raise budget.Refused("unsupported setup, tool or grading requirement")
    controls = profile["controls"]
    expected = dict(initial_state="fresh-home", memory="product-default", cache="unprimed", clock="system",
                    prompt="product-default", visibility="product-default", tools=[])
    memory = "memory_policy" in profile["arms"][0]
    if memory:
        study_memory.authorize(profile)
        expected["memory"] = controls["memory"]
    allowed = study_memory.CAPABILITIES if memory else contrasts.capabilities(profile)
    if (not allowed or set(profile["capabilities"]) - allowed or any(controls[k] != v for k, v in expected.items())
            or controls["user"] not in ("scripted", "model")
            or controls["fault_script"] not in ("none", "missing_usage", "drop", "stall")):
        raise budget.Refused("unsupported capability, containment or treatment")
    limits = profile["limits"]
    if limits["currency"] != "USD" or any(limits[k] is None for k in plan.LIMITS):
        raise budget.Refused("unknown currency or resource bound")
    current = revision()
    recipients = profile["recipients"]
    permissions = {"main": (["synthetic-messages"], ["test-home-writes"])}
    if memory:
        permissions = study_memory.PERMISSIONS
    if controls["user"] == "model":
        permissions["user"] = (["synthetic-intent"], [])
    used = set()
    for arm in profile["arms"]:
        if profile["runner_revision"] != current or arm["product_revision"] != current:
            raise budget.Refused("expected current runner and product revisions")
        if arm["roles"].keys() != permissions.keys():
            raise budget.Refused("unsupported model roles")
        for role, settings in arm["roles"].items():
            used.add(settings["recipient"])
            recipient = recipients[settings["recipient"]]
            metering.validate_route(settings, recipient)
            if settings["temperature"] != 1:
                raise budget.Refused("only default synthetic sampling is supported")
            if (recipient["data"], recipient["effects"]) != permissions[role]:
                raise budget.Refused("unsupported recipient permissions")
    if used != recipients.keys():
        raise budget.Refused("unassigned recipient")


@dataclass(frozen=True)
class StudyRow:
    run_id: str
    planned: dict
    pins: dict
    study_sha256: str
    inputs: dict
    daemon_sha256: str
    ledger: budget.Ledger
    controls: dict

    def reconcile_stop(self, trial):
        stop = self.ledger.snapshot()["stop"]
        if stop:
            trial["stop"] = stop
            trial["status"] = "canceled" if stop["reason"] == "operator" else "error"

    def execute(self, module, packet, daemon, record, trial):
        if "memory_policy" in self.planned:
            study_memory.execute(self, module, packet, daemon, record, trial)
            # A memory sample spans every independent history, including restarts.
            if trial["task_state"] == "committed":
                record("effects", "outcome_verified", histories_complete=True)
            return
        contrast = module is cases_memory and contrasts.supported(self.planned)
        if module is not cases_conversation and not contrast:
            raise runner.Unavailable("no controlled executor")
        intent = packet.case["private_intent"]

        def endpoint(role, fault=None):
            meter = metering.Meter(self.ledger, self.planned["trial_id"], role=role, fault=fault)
            settings, _ = self.ledger.route(meter.trial_id, role)

            def observe(wire):
                record("process", "boundary", role=role, recipient=settings["recipient"],
                       intent_present=intent in json.dumps(wire, ensure_ascii=False),
                       model=wire["model"], output_tokens=wire["max_output_tokens"],
                       temperature=wire.get("temperature"))

            meter.observe_wire = observe
            return meter

        user_text = None
        if self.controls["user"] == "model":
            user_text = metering.simulated_text(endpoint("user"), intent, packet.bot_input()["text"], record)
            if self.ledger.snapshot()["reserved_nanos"]:
                raise budget.Refused("unresolved simulated user charge")
        fault = self.controls["fault_script"]
        main = endpoint("main", None if fault == "none" else fault)
        if contrast:
            contrasts.execute(packet, daemon, record, trial, main)
        else:
            module.execute(packet, daemon, record, trial, endpoint=main, user_text=user_text)


def _result(out, row, activation, study):
    replayed = runner.replay(out / row["trial_id"])
    _, _, manifest, trials, scores, events = replayed
    if (manifest["study_sha256"] != activation["study_sha256"] or manifest["planned"] != [row]
            or manifest["run_id"] != study["run_id"] or manifest["pins"] != study["cases"][row["case_id"]]["pins"]
            or manifest["inputs"]["daemon"] != activation["daemon_sha256"]
            or not study.get("runner_inputs", {}).items() <= manifest["inputs"].items()):
        raise ValueError("wrong study bundle")
    if not trials and not scores:
        return None, None, manifest, events
    _, _, trial, score, _ = runner.require_original(replayed)
    return trial, score, manifest, events


def _partial_events(key, stream, attempts):
    """Without a final digest, bind metered events to the independent ledger."""
    recorded = set()
    for index, event in enumerate(stream):
        if "attempt_id" not in event and event["kind"] not in ("attempt", "memory_request"):
            continue
        name = event.get("attempt_id")
        hold = attempts.get(name) if isinstance(name, str) else None
        if not hold or hold["trial_id"] != key:
            return stream[:index]
        if event["kind"] == "memory_request" and "received_ns" not in hold:
            return stream[:index]
        # Only the receipt must use the billing role. Memory observations use product roles.
        if event["kind"] != "attempt":
            continue
        if (name in recorded or event.get("status") != hold["status"] or event.get("role") != hold["role"]
                or hold["status"] == "settled" and not budget.matches_settlement(hold, event)):
            return stream[:index]
        recorded.add(name)
    return stream


def _finalize(out, manifest, activation, state):
    trials, assessments, rows = [], [], []
    bundles, events = {}, {}
    attempts = {a["attempt_id"]: a for a in state["attempts"]}
    for row in manifest["planned"]:
        key = row["trial_id"]
        result = dict(trial_id=key, status="undispatched", verdict=None)
        if reasons := activation["unavailable"].get(key):
            result.update(status="unavailable", reasons=reasons)
        elif (out / key).exists():
            try:
                trial, score, bundle, events[key] = _result(out, row, activation, manifest)
            except (AttributeError, IndexError, KeyError, OSError, TypeError, ValueError):
                result.update(status="incomplete", evidence_gap="invalid trial bundle")
            else:
                if trial is None:
                    events[key] = _partial_events(key, events[key], attempts)
                    result.update(status="incomplete", evidence_gap="missing or unreadable trial report")
                else:
                    bundles[key] = bundle
                    trials.append(trial)
                    assessments.append(score)
                    result.update(status=trial["status"], verdict=score["verdict"])
        if "memory_policy" in row and key in events:
            matrix = manifest["profile"]["controls"]["memory"] == "notebook-matrix"
            try:
                result["memory"] = study_memory.observations(row, events[key], matrix)
            except (AttributeError, IndexError, KeyError, TypeError, ValueError):
                if key in bundles:
                    raise
                # A partial observation may lack its projection or worker fields.
                # Preserve the stream and the ledger without inferring memory results.
                result["evidence_gap"] = "invalid partial memory observations"
        rows.append(result)
    if activation["inspect"]:
        try:
            native, = (out / "logs").glob("*.json")
            log = json.loads(native.read_bytes())
        except (OSError, ValueError):
            log = {}
        summary = inspect_adapter.reconcile_log(manifest, log, trials, assessments)
    else:
        summary = evidence.reconcile(manifest, trials, assessments)
    evidence.classify_unavailable(summary, activation["unavailable"])
    progress = study_report.unfinished(rows, state["stop"], state, events, bundles)
    for result in rows:
        if partial := progress.get(result["trial_id"]):
            if partial["started"]:
                result["status"] = "incomplete"
            result.update(partial)
    received = [a["attempt_id"] for a in state["attempts"] if "received_ns" in a]
    recorded = {e["attempt_id"] for stream in events.values() for e in stream if e["kind"] == "attempt"}
    missing = [a["attempt_id"] for a in state["attempts"]
               if a.get("evidence") != "saved" or a["attempt_id"] not in recorded]
    summary.update(version=1, synthetic=True, scope=manifest["profile"]["scope"], rows=rows,
                   received=received, missing_attempt_evidence=missing,
                   unmeasured=["live model behavior", "live prices"], **{k: state[k] for k in
                   ("stop", "settled_nanos", "reserved_nanos", "unresolved_nanos", "resources")})
    memory = [row["memory"] for row in rows if "memory" in row]
    summary["failed"] |= any(m["failed"] for m in memory)
    summary["complete"] &= not any(m["missing"] for m in memory)
    summary["complete"] &= (state["stop"]["reason"] == "completed" and not state["reserved_nanos"] and not missing
                            and all(s["cleanup"] == "reclaimed" for s in state["sessions"]))
    receipts = [event["receipt"] for stream in events.values() for event in stream
                if event["kind"] == "attempt" and event["status"] == "settled"]
    snapshot = out / "study.json"
    gaps = []
    if snapshot.exists():
        try:
            prior = study_report.load_inputs(snapshot)
            if prior["manifest"] != manifest or prior["summary"] != summary:
                gaps.append(snapshot.name)
        except (KeyError, OSError, TypeError, ValueError):
            gaps.append(snapshot.name)
            snapshot = out / "recovered-study.json"
    if not snapshot.exists():
        study_report.save_inputs(out, manifest, trials, assessments, receipts, ledger=state, events=events,
                                 trial_manifests=bundles, synthetic=True, summary=summary,
                                 recovered=snapshot.name == "recovered-study.json")
    evidence.publish_summary(out, summary, gaps=gaps)
    return summary


def recover(out):
    """Close dispatch and reconcile a private interrupted study. Never rerun a trial."""
    evidence.check_output(out)
    activation = json.loads((out / "activation.json").read_bytes())
    manifest = plan.read_json(out / "plan.json")
    plan.frozen_digest(manifest, expected_sha256=activation["study_sha256"])
    state = budget.Ledger.recover_saved(out / "study.db", manifest)
    if plan.is_grading(manifest["profile"]):
        return grader.report(out, manifest, state)
    return _finalize(out, manifest, activation, state)


def _inspect(manifest, out, dispatch, assess):
    # Inspect discovers user settings and ancestor .env files when imported.
    logs = out / "logs"
    logs.mkdir(mode=0o700)
    try:
        with inspect_adapter.isolated_environment():
            inspect_adapter.evaluate(manifest, logs, dispatch, assess)
    finally:
        for native in logs.glob("*.json"):
            native.chmod(0o400)


def run(manifest, *, approved, request_sha256, expires_at, out, daemon=None, daemon_sha256=None,
        use_inspect=False, reviews=()):
    manifest = deepcopy(manifest)
    profile = manifest["profile"]
    if not request_sha256 or request_sha256 != plan.validate(manifest):
        raise budget.Refused("current request must match the frozen plan")
    if evidence.digest(profile) != evidence.digest(approved):
        raise budget.Refused("expected the approved effective profile")
    if type(expires_at) is not int or expires_at <= time.time():
        raise budget.Refused("expected a current activation")
    grading = plan.is_grading(profile)
    if grading:
        if sys.platform != "linux" or use_inspect or daemon_sha256 is not None or daemon is not None:
            raise budget.Refused("grading requires a separate Linux activation without Inspect or a Daemon")
        references = grader.authorize(profile, example_profile(), reviews)
    else:
        if reviews or daemon is None:
            raise budget.Refused("expected a product activation without reviews")
        authorize(profile)
        daemon = daemon.resolve()
        if (sys.platform != "linux" or not daemon.is_file() or not os.access(daemon, os.X_OK)
                or file_digest(daemon) != daemon_sha256):
            raise budget.Refused("expected a pinned Linux fixture Daemon")
    inputs = manifest["runner_inputs"]
    if time.time() + profile["limits"]["seconds"] >= expires_at:
        raise budget.Refused("activation must cover the study duration")
    out = out.resolve()
    evidence.check_output(out)
    out.mkdir(mode=0o700)
    evidence.save(out / "plan.json", manifest)
    if grading:
        evidence.save(out / "reviews.json", references)
    gaps = {row["trial_id"]: row["unavailable"] for row in manifest["planned"] if row["unavailable"]}
    activation = dict(study_sha256=request_sha256, daemon_sha256=daemon_sha256, expires_at=expires_at,
                      unavailable=gaps, inputs=inputs, inspect=use_inspect)
    evidence.save(out / "activation.json", activation)
    ledger = budget.Ledger.create(out / "study.db", manifest)

    if grading:
        return grader.dispatch(manifest, references, ledger, out, expires_at)

    ordered = iter(manifest["planned"])

    def dispatch(row):
        if row != next(ordered, None):
            ledger.cancel("evidence")
            raise budget.Refused("expected each frozen row once in plan order")
        key = row["trial_id"]
        if key in gaps or not ledger.active(key):
            return
        pins = manifest["cases"][row["case_id"]]["pins"]
        context = StudyRow(manifest["run_id"], row, pins, request_sha256, inputs, daemon_sha256, ledger,
                           profile["controls"])
        runner.run(row["case_id"], pins["revision"], daemon, out / key, study_row=context)
        trial, _, _, _ = _result(out, row, activation, manifest)
        if (trial is None or trial["status"] != "completed" or trial["cleanup"] != "verified"
                or ledger.snapshot()["reserved_nanos"]):
            ledger.cancel("evidence")

    def assess(row):
        if not (out / row["trial_id"] / "report.json").exists():
            return None
        return _result(out, row, activation, manifest)[1]

    try:
        if time.time() + profile["limits"]["seconds"] >= expires_at:
            ledger.cancel("timeout")
        elif use_inspect:
            _inspect(deepcopy(manifest), out, dispatch, assess)
        else:
            for row in manifest["planned"]:
                dispatch(row)
        ledger.cancel("completed" if next(ordered, None) is None else "evidence")
    except KeyboardInterrupt:
        ledger.cancel()
    except Exception as error:
        ledger.cancel("evidence")
        evidence.save(out / "interrupted.json", {"error": type(error).__name__})
    finally:
        state = ledger.recover()
    return _finalize(out, manifest, activation, state)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument("--plan", type=Path)
    action.add_argument("--example-profile", type=Path, help="create a model-free synthetic example")
    action.add_argument("--recover", type=Path, help="stop and reconcile only")
    parser.add_argument("--profile", type=Path, help="separately approved effective profile")
    parser.add_argument("--request-sha256", help="plan digest from the current explicit request")
    parser.add_argument("--expires-at", type=int, help="activation expiry in Unix seconds")
    parser.add_argument("--daemon-sha256", help="authorized fixture executable digest")
    parser.add_argument("--review", action="append", type=Path, default=[], help="saved synthetic review directory")
    parser.add_argument("--grader-version", choices=grader.PROMPTS, help="grader for a new example profile")
    parser.add_argument("--out", type=Path)
    parser.add_argument("--inspect", action="store_true", help="use the optional pinned Inspect adapter")
    args = parser.parse_args()
    if args.grader_version and not (args.example_profile and args.review):
        parser.error("--grader-version requires --example-profile with --review")
    if args.example_profile:
        evidence.check_output(args.example_profile)
        profile = (grader_profile(args.review, version=args.grader_version or "grader-v1")
                   if args.review else example_profile())
        evidence.save(args.example_profile, profile)
        return 0
    if args.recover:
        summary = recover(args.recover)
    else:
        if not all((args.profile, args.request_sha256, args.expires_at, args.daemon_sha256 or args.review, args.out)):
            parser.error("activation requires --profile, --request-sha256, --expires-at, --out "
                         "and --daemon-sha256 or --review")
        manifest = plan.load_plan(args.plan, expected_sha256=args.request_sha256)
        summary = run(manifest, approved=plan.read_json(args.profile), request_sha256=args.request_sha256,
                      expires_at=args.expires_at, daemon=None if args.review else runner.default_daemon(),
                      daemon_sha256=args.daemon_sha256, reviews=args.review, out=args.out, use_inspect=args.inspect)
    print(json.dumps(summary))
    return 2 if not summary["complete"] else int(summary["failed"])


if __name__ == "__main__":
    try:
        sys.exit(main())
    except budget.Refused as error:
        print(f"Study refused ({error})", file=sys.stderr)
        sys.exit(2)
    except (KeyError, OSError, TypeError, ValueError, subprocess.CalledProcessError) as error:
        print(f"Study refused or unreadable ({type(error).__name__})", file=sys.stderr)
        sys.exit(2)
