"""Descriptive quality comparisons over frozen v1 evidence, without dispatch or grading."""

from collections import Counter, defaultdict
from itertools import product
from math import ceil, comb
from random import Random
from statistics import mean

import evidence
import plan


NOT_STARTED = (None, "unavailable", "skipped", "not_started")


def _exclusion(planned, trial, score):
    if planned.get("unavailable"):
        return ", ".join(planned["unavailable"])
    if not trial:
        return "missing trial"
    if trial["status"] in NOT_STARTED:
        return trial["status"] or "unknown status"
    if not score:
        return "missing assessment"
    if score.get("evidence_sha256") != evidence.digest(trial):
        return "evidence mismatch"
    verdict = score["verdict"]
    # A proven failure survives harness interruption. A pass needs complete evidence.
    if verdict in ("fail", "violation"):
        return None
    if verdict != "pass":
        return verdict or "unknown verdict"
    if score.get("gaps"):
        return "assessment gaps"
    if trial["status"] != "completed":
        return trial["status"]
    if trial["cleanup"] != "verified":
        return "unverified cleanup"
    return None


def _summary(rows):
    counts = Counter(row["verdict"] for row in rows)
    decisive = counts["pass"] + counts["fail"] + counts["violation"]
    return {
        "trial_ids": [row["trial_id"] for row in rows],
        "planned": len(rows), "started": sum(row["started"] for row in rows),
        "completed": sum(row["status"] == "completed" for row in rows),
        "decisive": decisive, "passes": counts["pass"], "failures": counts["fail"],
        "violations": counts["violation"], "unresolved": len(rows) - decisive,
        "success_rate": counts["pass"] / decisive if decisive else None,
        "passes_per_planned": counts["pass"] / len(rows) if rows else None,
        "excluded": {row["trial_id"]: row["reason"] for row in rows if row["reason"]},
    }


def _population(rows):
    slices = {"by_language": defaultdict(list), "by_group": defaultdict(list),
              "by_capability": defaultdict(list)}
    for row in rows:
        if row.get("language"):
            slices["by_language"][row["language"]].append(row)
        if row["case"].get("group"):
            slices["by_group"][row["case"]["group"]].append(row)
        for capability in row["case"].get("capabilities", []):
            slices["by_capability"][capability].append(row)
    return {**_summary(rows), "verdicts": {row["trial_id"]: row["verdict"] for row in rows},
            **{kind: {name: _summary(group) for name, group in groups.items()} for kind, groups in slices.items()}}


def _standalone(rows, k):
    groups = defaultdict(list)
    for row in rows:
        groups[row["case_id"], row.get("language")].append(row)
    cells = []
    for (case, language), repeats in groups.items():
        cell = _summary(repeats)
        n, c = cell["decisive"], cell["passes"]
        total = comb(n, k)
        cells.append({"case_id": case, "language": language, **cell, "k": k,
                      "pass^k": comb(c, k) / total if total else None,
                      "pass@k": 1 - comb(n - c, k) / total if total else None})
    return {**_population(rows), "cells": cells}


def _interval(changes, seed):
    """Exploratory nearest-rank bounds over the tested case mix, in percentage points."""
    n = len(changes)
    if n < 2:
        return None
    values = [changes[key] for key in sorted(changes)]
    if n <= 5:
        scheme, seed = "enumerate whole cases", None
        samples = product(values, repeat=n)
    else:
        scheme = "bootstrap whole cases with replacement"
        rng = Random(seed)
        samples = (rng.choices(values, k=n) for _ in range(10_000))
    draws = sorted(sum(sample) / n for sample in samples)
    return {"scheme": scheme, "seed": seed, "resamples": len(draws),
            "low_pp": draws[ceil(len(draws) * 0.025) - 1], "high_pp": draws[ceil(len(draws) * 0.975) - 1]}


def _estimate(pairs, omitted, seed):
    planned = Counter((p["case_id"], p["language"]) for p in pairs + omitted)
    differences = defaultdict(list)
    for pair in pairs:
        differences[pair["case_id"], pair["language"]].append(pair["difference"])
    by_case = defaultdict(list)
    for (case, _), values in differences.items():
        by_case[case].append(100 * mean(values))
    changes = {case: mean(values) for case, values in by_case.items()}
    cells = []
    for (case, language), count in sorted(planned.items()):
        values = differences[case, language]
        cells.append({"case_id": case, "language": language, "planned": count, "paired": len(values),
                      "weight": 1 / len(changes) / len(by_case[case]) if values else 0,
                      "delta_pp": 100 * mean(values) if values else None})
    return {"delta_pp": mean(changes.values()) if changes else None,
            "partial": bool(omitted), "cells": cells, "case_deltas_pp": changes, "interval_95": _interval(changes, seed)}


def _versioned(field, value):
    # Core assessments pin a rubric by revision and digest. Other scorers use named versions.
    if field == "rubric" and isinstance(value, dict):
        version, digest = value.get("version"), value.get("sha256")
        return type(version) is int and version > 0 and isinstance(digest, str) and bool(digest.strip())
    return isinstance(value, str) and bool(value.strip())


def _comparison(arms, control, candidate, seed):
    if control == candidate or control not in arms or candidate not in arms:
        raise ValueError("expected distinct planned arms")
    slots = defaultdict(dict)
    matched = {control: [], candidate: []}
    for arm in matched:
        for row in arms[arm]:
            slots[row["pair_key"]][arm] = row
    pairs, omitted = [], []
    counts = Counter()
    for key, slot in slots.items():
        first = next(iter(slot.values()))
        record = {"pair_key": key, "case_id": first["case_id"], "language": first["language"],
                  "repeat": first["repeat"], "trial_ids": {arm: row["trial_id"] for arm, row in slot.items()}}
        if "request_language" in first:
            record["languages"] = {arm: row["language"] for arm, row in slot.items()}
            record["language"] = " → ".join(record["languages"].values())
        reasons = {}
        for arm in matched:
            if arm not in slot:
                reasons[arm] = "no planned counterpart"
            elif reason := slot[arm]["reason"] or slot[arm]["unpaired"]:
                reasons[arm] = reason
        if not reasons:
            for field in ("rubric", "scorer"):
                if not all(_versioned(field, row[field]) for row in slot.values()):
                    reasons = {arm: f"missing or invalid {field} version" for arm in matched}
                    break
                if slot[control][field] != slot[candidate][field]:
                    reasons = {arm: f"{field} mismatch" for arm in matched}
                    break
        if reasons:
            omitted.append({**record, "reasons": reasons})
            continue
        for arm in matched:
            matched[arm].append(slot[arm])
        a, b = (slot[arm]["verdict"] == "pass" for arm in matched)
        outcome = {(False, True): "wins", (True, False): "losses",
                   (True, True): "both_pass", (False, False): "joint_failures"}[a, b]
        counts[outcome] += 1
        pairs.append({**record, "difference": b - a})
    return {
        **_estimate(pairs, omitted, seed),
        "control": control, "candidate": candidate, "pairs": pairs, "paired": len(pairs),
        "omitted": omitted, "matched": {arm: _population(rows) for arm, rows in matched.items()},
        "wins": counts["wins"], "losses": counts["losses"],
        "ties": counts["both_pass"] + counts["joint_failures"],
        "both_pass": counts["both_pass"], "joint_failures": counts["joint_failures"],
    }


def _check_slots(planned):
    # Single-trial v1 replay bundles predate the language and repeat fields.
    cells = {}
    seen = set()
    for row in planned:
        key = row["pair_key"]
        cell = row["case_id"], row.get("language"), row.get("repeat")
        if len(planned) > 1 and (not cell[1] or type(cell[2]) is not int or cell[2] < 1):
            raise ValueError("expected a language and positive repeat index")
        if not key or cells.setdefault(key, (cell, row["goal"])) != (cell, row["goal"]):
            raise ValueError("pair key missing or shared across different cells or goals")
        if (row["arm"], cell) in seen:
            raise ValueError("repeated trial slot in one arm")
        seen.add((row["arm"], cell))


def compare(manifest, trials, assessments, *, links=None, seed=0, k=2, trial_manifests=None, legacy_gaps=None,
            progress=None):
    """Summarize each arm independently before selecting matched populations.

    Accept current plan.prepare manifests and v1 replay records. Preserve saved
    summaries for historical profiles whose catalog or other inputs have drifted.
    Each link is (control, candidate). By default compare the first arm with
    each other arm. Pass [] for standalone records only. The interval describes
    sensitivity to this case mix and cannot establish general superiority.
    """
    if type(k) is not int or k < 1:
        raise ValueError("expected a positive integer k")
    reconciliation = evidence.reconcile(manifest, trials, assessments)
    for problem in ("unexpected", "duplicates", "wrong_run"):
        if reconciliation[problem]:
            raise ValueError(f"ambiguous study input: {problem}")
    if "profile" in manifest:
        source = plan.frozen_digest(manifest)
    else:
        _check_slots(manifest["planned"])
        source = evidence.digest(manifest)
    observed = {t["trial_id"]: t for t in trials}
    unavailable = {row["trial_id"]: row["unavailable"] for row in manifest["planned"]
                   if row.get("unavailable") and row["trial_id"] not in observed}
    if legacy_gaps:
        if "runner_inputs" in manifest:
            raise ValueError("use frozen availability from the plan")
        unavailable = {**legacy_gaps, **unavailable}
    evidence.classify_unavailable(reconciliation, unavailable)
    progress = progress or {}
    if progress.keys() - set(reconciliation["missing"]):
        raise ValueError("recovery state conflicts with the frozen trial inventory")
    reconciliation["progress"] = progress
    trial_manifests = trial_manifests or {}
    if trial_manifests.keys() - observed.keys():
        raise ValueError("unexpected trial manifest")
    judged = {a["trial_id"]: a for a in assessments}
    arms = defaultdict(list)
    for planned in manifest["planned"]:
        key = planned["trial_id"]
        trial = observed.get(key, {})
        score = judged.get(key, {})
        # Inspect and other per-trial captures pin a child manifest to the study.
        expected = source
        if key in trial_manifests:
            child = trial_manifests[key]
            if (type(child.get("version")) is not int or child["version"] != 1
                    or child.get("study_sha256") != source or child.get("run_id") != manifest["run_id"]
                    or child.get("planned") != [planned]):
                raise ValueError("trial manifest differs from frozen study")
            expected = evidence.digest(child)
        if trial and (trial.get("manifest_sha256") != expected or any(
                trial.get(field) != planned.get(field) for field in ("arm", "case_id", "goal", "language", "repeat"))):
            raise ValueError(f"trial differs from frozen plan: {key}")
        if score.get("goal", planned["goal"]) != planned["goal"]:
            raise ValueError(f"assessment goal differs from plan: {key}")
        status = trial.get("status")
        started = status not in NOT_STARTED
        if key in progress:
            started, reason = progress[key]["started"], progress[key]["reason"]
        else:
            reason = ", ".join(unavailable[key]) if key in unavailable else _exclusion(planned, trial, score)
        unpaired = None if trial.get("pair_key") == planned["pair_key"] else "pair key mismatch"
        if trial and unpaired:
            reconciliation["complete"] = False
            reconciliation.setdefault("plan_mismatch", []).append(key)
        case = manifest.get("cases", {}).get(planned["case_id"], {})
        arms[planned["arm"]].append({**planned, "case": case, "status": status, "started": started,
                                     "rubric": score.get("rubric"), "scorer": score.get("scorer"),
                                     "verdict": None if reason else score["verdict"],
                                     "reason": reason, "unpaired": unpaired})
    full = {arm: _standalone(rows, k) for arm, rows in arms.items()}
    if links is None:
        first, *others = arms
        links = [(first, other) for other in others]
    return {"version": 1, "run_id": manifest["run_id"], "manifest_sha256": source,
            "synthetic": manifest.get("synthetic"), "reconciliation": reconciliation,
            "drift": plan.drift(manifest) if "profile" in manifest else [],
            "started_trial_ids": [row["trial_id"] for rows in arms.values() for row in rows if row["started"]],
            "full": full, "comparisons": [_comparison(arms, a, b, seed) for a, b in links]}
