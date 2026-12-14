"""Optional simulated calibration. Human ballots and product assessments stay local."""

import json
import time

import budget
import cases_conversation
import catalog
import evidence
import metering
import review
from review_examples import EXAMPLES
from review_rubric import PREFERENCES, RUBRIC


PROMPTS = {
    "grader-v1": "Rate each side using the anchors and cite supporting events. Compare the replies.",
    "grader-v2": "Check the evidence before comparing replies. Rate each side, cite events and abstain if unsure.",
}


def _check_synthetic(session):
    """Verify the whole projection against known inputs, even for a rehashed review."""
    source, candidates = session["source"], session["candidates"]
    if source in EXAMPLES:
        language, bot, expected = EXAMPLES[source]()
        valid = candidates == expected or candidates == expected[::-1]
    elif source == "scripted Conversation" and len(candidates) in (1, 2):
        valid = review.compatible(candidates)
        for candidate in candidates:
            pins = candidate["pins"]
            if pins["id"] not in cases_conversation.CASES:
                raise budget.Refused("unsupported Conversation")
            packet = catalog.load_case(pins["id"], pins["revision"])
            language = cases_conversation.language(pins["id"])
            bot = packet.script["initial_bot"]
            user, reply = candidate["events"]
            valid &= (pins == packet.pins and type(user["seq"]) is type(reply["seq"]) is int
                      and 0 < user["seq"] < reply["seq"]
                      and user == dict(seq=user["seq"], kind="user", text=packet.bot_input()["text"])
                      and reply == dict(seq=reply["seq"], kind="final", text=packet.script["provider_replies"][0]))
    else:
        raise budget.Refused("unsupported review source")
    if (not valid or language != session["language"] or bot != session["bot"] or RUBRIC != session["rubric"]
            or session["choices"] != (PREFERENCES if len(candidates) == 2 else [])
            or len(session["presentations"]) != len(candidates)
            or len(set(session["presentations"])) != len(candidates)):
        raise budget.Refused("unrecognized synthetic review material")


def snapshots(paths):
    result = {}
    for path in paths:
        session, records = review.snapshot(path)
        _check_synthetic(session)
        language = session["language"]
        if language in result:
            raise budget.Refused("expected one review per language")
        result[language] = dict(session=session, records=records)
    if not result:
        raise budget.Refused("expected saved reviews")
    return result


def profile(base, inputs, version):
    """Build a preview with only hashes of the private review and reference history."""
    if version not in PROMPTS:
        raise budget.Refused("unknown simulated grader")
    base.update(run_id=base["run_id"].replace("conversation-", "calibration-"), scope="component",
                cases=["blinded-review"], languages=sorted(inputs), capabilities=[],
                question="How does this simulated grader compare with human judgments?",
                goal="Check agreement by language and presentation", primary_measure="Matched judgments",
                needs=dict(setup="saved synthetic reviews", tools="none", grader=version))
    route = base["arms"][0]["roles"].pop("main")
    route.update(recipient="grader", output_tokens=1024)
    base["arms"][0]["roles"]["grader"] = route
    recipient = base["recipients"].pop("simulator")
    recipient.update(data=["synthetic-blind-review"], effects=[])
    base["recipients"]["grader"] = recipient
    base["controls"].update(block="calibration", prompt=evidence.digest(PROMPTS[version]),
                            reviews={key: evidence.digest(value) for key, value in inputs.items()})
    return base


def authorize(request, base, paths):
    inputs = snapshots(paths)
    expected = profile(base, inputs, request["needs"]["grader"])
    limits = request["limits"]
    fault = request["controls"]["fault_script"]
    if (limits["currency"] != "USD" or None in limits.values()
            or fault not in ("none", "missing_usage", "drop", "stall")):
        raise budget.Refused("unsupported grading limits or fault")
    expected.update(run_id=request["run_id"], limits=limits)
    expected["controls"]["fault_script"] = fault
    if evidence.digest(request) != evidence.digest(expected):
        raise budget.Refused("review, grader route, permissions or controls differ from the supported scope")
    metering.validate_route(request["arms"][0]["roles"]["grader"], request["recipients"]["grader"])
    return inputs


def _script(form, version):
    # Deliberately position-sensitive English control. No reference ballot is used.
    choice = {"zh": "both poor", "en": "A better", "zh-en": "unable to judge"}[form["language"]]
    if version == "grader-v2":
        choice = "both good"
    sides = {}
    for label, side in form["sides"].items():
        ratings = dict.fromkeys(side["ratings"], "unknown")
        ratings["expression"] = 2 if version == "grader-v1" else 3
        sides[label] = dict(ratings=ratings, references=[side["events"][-1]["seq"]],
                            reason="Simulated rating of the final event")
    return dict(preference=choice if form["choices"] else None, reason="Scripted comparison", sides=sides)


def _decision(session, form, version, result):
    form.update(reviewer=version, preference=result["preference"], reason=result["reason"])
    for label, side in form["sides"].items():
        side.update(result["sides"][label])
    return review.decision(session, form)


def _grade(profile, session, swap, ledger, key, out):
    form = review.presentation(session, swap)
    version = profile["needs"]["grader"]
    visible = {k: form[k] for k in ("language", "bot", "rubric", "choices", "sides")}
    # Identical replies can swap without changing their text. Use an opaque
    # presentation token so the meter can distinguish this from a retry.
    token = evidence.digest(form["presentation"])
    prompt = json.dumps(dict(instruction=PROMPTS[version], presentation=token, **visible), ensure_ascii=False)
    fault = profile["controls"]["fault_script"]
    meter = metering.Meter(ledger, key, role="grader", fault=None if fault == "none" else fault)

    def record(channel, kind, **event):
        # Only the final attempt carries the receipt. Stream milestones arrive first.
        if kind == "attempt":
            evidence.save(out / f"{key}-{swap}-attempt.json", event)

    reply = metering.simulated_text(meter, prompt, json.dumps(_script(form, version)), record)
    state = ledger.snapshot()
    if state["reserved_nanos"] or state["stop"]:
        raise budget.Refused("unconfirmed grader charge or stopped study")
    decision = _decision(session, form, version, json.loads(reply))
    attempt, = meter.received_ids
    evidence.save(out / f"{key}-{swap}-judgment.json", dict(attempt_id=attempt, judgment=decision))


def dispatch(manifest, references, ledger, out, expires_at):
    profile = manifest["profile"]
    try:
        if time.time() + profile["limits"]["seconds"] >= expires_at:
            ledger.cancel("timeout")
        for row in manifest["planned"]:
            key = row["trial_id"]
            session = references[row["language"]]["session"]
            for swap in range(len(session["candidates"])):
                if ledger.active(key):
                    _grade(profile, session, swap, ledger, key, out)
        ledger.cancel("completed")
    except KeyboardInterrupt:
        ledger.cancel()
    except Exception as error:
        ledger.cancel("evidence")
        evidence.save(out / "interrupted.json", {"error": type(error).__name__})
    finally:
        state = ledger.recover()
    return report(out, manifest, state)


def _agreement(row):
    """One comparison per current human ballot in the same presentation order."""
    records = review.current(row["records"])
    votes = {r["normalized"] for r in records} - {None, "unable to judge"}
    preference = dict(agree=0, disagree=0, abstain=0)
    ratings = {name: dict(agree=0, disagree=0, unrated=0) for name in RUBRIC["anchors"]}
    judgments = []
    matched = 0
    for presentation in row["presentations"]:
        decision = presentation["judgment"]
        if not decision:
            continue
        judgments.append(decision["normalized"])
        for human in records:
            if human["swapped"] != presentation["swapped"]:
                continue
            matched += 1
            pair = human["normalized"], decision["normalized"]
            if None not in pair:
                if "unable to judge" in pair:
                    preference["abstain"] += 1
                else:
                    preference["agree" if pair[0] == pair[1] else "disagree"] += 1
            for side, values in human["sides"].items():
                for name, score in values["ratings"].items():
                    predicted = decision["sides"][side]["ratings"][name]
                    if type(score) is int and type(predicted) is int:
                        ratings[name]["agree" if score == predicted else "disagree"] += 1
                    else:
                        ratings[name]["unrated"] += 1
    return dict(planned=len(row["presentations"]), graded=len(judgments), matched_ballots=matched,
                reviewed=len({r["swapped"] for r in records}), reviewers=len({r["reviewer"] for r in records}),
                human_disagreement=len(votes) > 1, preference=preference, ratings=ratings,
                swap_disagreement=judgments[0] != judgments[1] if len(judgments) == 2 else None)


def _presentation(out, key, session, swap, version, holds):
    """Require matching metered evidence and replay the pinned synthetic response offline."""
    result = dict(swapped=bool(swap), attempts=[], judgment=None, status="unresolved")
    try:
        event = json.loads((out / f"{key}-{swap}-attempt.json").read_bytes())
        hold = holds[swap]
        if (event["attempt_id"] != hold["attempt_id"] or hold["evidence"] != "saved"
                or event["trial_id"] != key or event["role"] != "grader" or event["status"] != hold["status"]):
            return result
        if hold["status"] != "settled":
            result["attempts"].append(event)
            return result
        if (hold["receipt_sha256"] != evidence.digest(event["receipt"])
                or hold["charge_nanos"] != event["known_nanos"] or "received_ns" not in hold):
            return result
        result["attempts"].append(event)
        saved = json.loads((out / f"{key}-{swap}-judgment.json").read_bytes())
        form = review.presentation(session, swap)
        expected = _decision(session, form, version, _script(form, version))
        if saved == dict(attempt_id=hold["attempt_id"], judgment=expected):
            result.update(status="advisory", judgment=saved["judgment"])
    except (IndexError, KeyError, OSError, TypeError, ValueError):
        pass  # Missing or torn evidence cannot support a judgment.
    return result


def report(out, manifest, state):
    profile = manifest["profile"]
    inputs = json.loads((out / "reviews.json").read_bytes())
    rows = []
    recorded = set()
    for planned in manifest["planned"]:
        key, language = planned["trial_id"], planned["language"]
        source = inputs[language]
        if evidence.digest(source) != profile["controls"]["reviews"][language]:
            raise ValueError("changed reference review")
        session = source["session"]
        holds = [a for a in state["attempts"] if a["trial_id"] == key and a["role"] == "grader"]
        presentations = [_presentation(out, key, session, swap, profile["needs"]["grader"], holds)
                         for swap in range(len(session["candidates"]))]
        recorded.update(a["attempt_id"] for p in presentations for a in p["attempts"])
        objective = {k: c["assessment"] for k, c in zip("AB", session["candidates"])}
        pins = dict(evidence_sha256=evidence.digest(session), rubric_sha256=evidence.digest(session["rubric"]),
                    rubric_version=session["rubric"]["version"],
                    reviewer_history_sha256=evidence.digest(source["records"]),
                    language_sha256=evidence.digest([language, session["bot"],
                                                     [c["events"] for c in session["candidates"]]]))
        rows.append(dict(trial_id=key, language=language, objective=objective, records=source["records"],
                         presentations=presentations, pins=pins))
    received = [a["attempt_id"] for a in state["attempts"] if "received_ns" in a]
    missing = [a["attempt_id"] for a in state["attempts"]
               if a.get("evidence") != "saved" or a["attempt_id"] not in recorded]
    complete = (state["stop"]["reason"] == "completed" and not state["reserved_nanos"] and not missing
                and all(s["cleanup"] == "reclaimed" for s in state["sessions"])
                and all(p["judgment"] for row in rows for p in row["presentations"]))
    identity = dict(version=profile["needs"]["grader"], model=profile["arms"][0]["roles"]["grader"],
                    prompt_sha256=profile["controls"]["prompt"], runner_revision=profile["runner_revision"])
    summary = dict(version=1, synthetic=True, scope="component", advisory=True, rows=rows, failed=False,
                   grader=identity, native_calibration=RUBRIC["native_calibration"],
                   by_language={row["language"]: _agreement(row) for row in rows},
                   run_id=manifest["run_id"], study_sha256=state["manifest_sha256"], currency=state["currency"],
                   complete=complete, received=received, missing_attempt_evidence=missing,
                   unmeasured=["native calibration", "live model behavior", "live prices"],
                   **{k: state[k] for k in
                      ("stop", "settled_nanos", "reserved_nanos", "unresolved_nanos", "resources")})
    if not (out / "summary.json").exists():
        evidence.save(out / "summary.json", summary)
    return summary
