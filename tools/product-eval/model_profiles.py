"""Private, offline history of dated standalone results from saved v1 study reports."""

import argparse
from collections import Counter
from copy import deepcopy
from datetime import date
from pathlib import Path
import re
import sys

import catalog
import evidence
from plan import ROLES, read_json
import timing
import usage


IDENTITY = ("provider", "snapshot", "deployment", "role")
LABELS = ("role", "baseline", "confidence", "protocol", "settings", "product_revision")
CONDITIONS = ("product_revision", "settings", "protocol", "budgets", "capabilities", "synthetic")
CELL_INPUTS = ("suite", "case_version", "fixture", "rubric", "rubric_pin", "scorer", "goal", "weight", "planned")


def _label(value):
    if not isinstance(value, str) or not re.fullmatch(r"[\w][\w. /:+@-]*", value) or "://" in value:
        raise ValueError("expected a non-secret version or label")
    return value


def _version(document):
    if type(document["version"]) is not int or document["version"] != 1:
        raise ValueError("expected version 1")


def _validate(metadata):
    _version(metadata)
    if metadata.keys() - {*LABELS, "version", "measured_on", "valid_through", "budgets", "capabilities", "cells"}:
        raise ValueError("unexpected metadata fields")
    for field in LABELS:
        _label(metadata[field])
    measured = date.fromisoformat(metadata["measured_on"])
    if "valid_through" in metadata and date.fromisoformat(metadata["valid_through"]) < measured:
        raise ValueError("freshness window ends before measurement")
    if not isinstance(metadata["capabilities"], list):
        raise ValueError("expected a capability list")
    for name in metadata["capabilities"]:
        _label(name)
    if not metadata["budgets"]:
        raise ValueError("missing effective limits")
    for key, value in metadata["budgets"].items():
        if not _label(key) or type(value) is not int or value < 0:
            raise ValueError("expected nonnegative integer budgets")


def _numbers(row, fields):
    values = {k: row[k] for k in fields}
    if any(v is not None and type(v) not in (float, int) for v in values.values()):
        raise ValueError("expected numeric measurements")
    return values


def _summary(full):
    result = _numbers(full, ("planned", "started", "completed", "decisive", "passes", "failures",
                             "violations", "unresolved", "success_rate", "passes_per_planned"))
    result["cost"] = _numbers(full["cost"], ("attempts", "priced_calls", "known_nanos", "total_nanos",
                                             "per_success_nanos"))
    result["cost"]["currency"] = _label(full["cost"]["currency"])
    result["cache"] = _numbers(full["cache"], usage.cache_summary([]))
    result["timing"] = _numbers(full["timing"], ("planned", "observed", "failures", "timeouts", "censored"))
    fields = ("count", "missing", "inapplicable", "p50_ms", "p95_ms")
    result["timing"]["metrics"] = {k: _numbers(full["timing"]["metrics"][k], fields) for k in timing.METRICS}
    return result


SUITES = ("Core", "Extended", "Holdout")


def _key(cell):
    return cell["case_id"], cell["language"]


def _from_plan(report, arm, metadata):
    """Use saved pins only. Current catalog and dispatch validation do not apply to history."""
    manifest = report["manifest"]
    profile = manifest["profile"]
    selected, = (row for row in profile["arms"] if row["id"] == arm)
    defaults = dict(product_revision=selected["product_revision"], capabilities=profile["capabilities"],
                    budgets={k: v for k, v in profile["limits"].items() if k != "currency"},
                    settings=evidence.digest([selected["roles"], profile["controls"], profile["runner_revision"],
                                              profile["mode"], profile["limits"]["currency"]]))
    # Preserve historical settings digests for arms without a product treatment.
    treatment = {k: v for k, v in selected.items() if k not in ("id", "roles", "product_revision")}
    if treatment:
        defaults["settings"] = evidence.digest([defaults["settings"], treatment])
    if metadata.get("product_revision", defaults["product_revision"]) != defaults["product_revision"]:
        raise ValueError("product revision conflicts with saved arm")
    cells = {_key(spec): spec for spec in metadata.get("cells", [])}
    if len(cells) != len(metadata.get("cells", [])):
        raise ValueError("duplicate cell")
    for row in report["full"][arm]["cells"]:
        case_id, language = key = _key(row)
        case = manifest["cases"][case_id]
        pins = case["pins"] or {}
        state = {"Deprecated": "retired", "Quarantined": "quarantined"}.get(case.get("lifecycle"), "active")
        spec = cells.get(key, {})
        cells[key] = dict(spec, case_id=case_id, language=language, suite=case["suite"], group=case["group"],
                          case_version=evidence.digest([case["revision"], pins.get("case"), pins.get("script")]),
                          fixture=evidence.digest(pins.get("fixture")),
                          state=spec.get("state", state) if state == "active" else state)
    result = dict(defaults | metadata, cells=list(cells.values()))
    if "settings" in metadata:
        result["settings"] = evidence.digest([defaults["settings"], _label(metadata["settings"])])
    return result


def _rule(value):
    if isinstance(value, str):
        return _label(value)
    if isinstance(value, dict) and type(value.get("version")) is int:
        return f"v{value['version']}@{evidence.digest(value)}"
    return evidence.digest(value)


def _cells(report, arm, metadata):
    summaries = {_key(row): row for row in report["full"][arm]["cells"]}
    cells = {}
    for spec in metadata["cells"]:
        key = _key(spec)
        if key in cells or spec["suite"] not in SUITES:
            raise ValueError("invalid suite or duplicate cell")
        cell = {k: _label(spec[k]) for k in ("case_id", "language", "group", "suite", "case_version", "fixture")}
        state, weight = spec.get("state", "active"), spec.get("weight", 1)
        if state not in ("active", "retired", "quarantined") or type(weight) is not int or weight <= 0:
            raise ValueError("invalid cell state or weight")
        row = summaries.pop(key, dict(trial_ids=[], planned=0, decisive=0, passes=0, success_rate=None))
        cell.update({k: row[k] for k in ("trial_ids", "planned", "decisive", "passes", "success_rate")})
        samples = [report["samples"][i] for i in row["trial_ids"]]
        scores = [s["assessment"] for s in samples if s["assessment"]]
        cell.update(state=state, weight=weight,
                    goal=sorted({evidence.digest(s["planned"]["goal"]) for s in samples}),
                    rubric=sorted({_rule(s["rubric"]) for s in scores if s.get("rubric")}),
                    scorer=sorted({_rule(s["scorer"]) for s in scores if s.get("scorer")}))
        case = report["manifest"].get("cases", {}).get(key[0], {})
        pins = case.get("pins") or {}
        cell["rubric_pin"] = evidence.digest(pins.get("rubric"))
        unpinned = "profile" in report["manifest"] and not pins
        complete = (row["planned"] and row["decisive"] == row["planned"] == len(scores)
                    and all(s.get("rubric") and s.get("scorer") for s in scores)
                    and len(cell["rubric"]) == len(cell["scorer"]) == 1)
        cell["missing"] = state == "active" and (unpinned or not complete)
        cells[key] = cell
    if summaries:
        raise ValueError("missing versioned cell metadata")
    return list(cells.values())


def _verify_identity(report, arm, identity):
    # Only actual receipts constrain a supplement. A requested model alias is not a snapshot.
    full = report["full"][arm]
    trials = set(full["trial_ids"])
    ids = set(full["cost"]["request_ids"])
    receipts = [row for key, row in report["requests"].items()
                if key in ids or row.get("trial_id") in trials]
    roles = {row.get("role", "main") for row in receipts}
    role = identity["role"]
    if roles and role not in roles:
        # A versioned composition describes several peers, not one of their individual identities.
        if role not in ROLES and (len(roles) > 1 or role in report["observations"].get(arm, {})):
            return
        raise ValueError("role conflicts with saved requests")
    for row in receipts:
        if row.get("role", "main") == role and any(
                row.get(k) is not None and row[k] != identity[k] for k in IDENTITY):
            raise ValueError("identity conflicts with saved requests")


def observe(report, arm, metadata):
    """Project one full arm. Keep report-wide provenance outside the standalone record."""
    _version(report)
    if evidence.digest(report["manifest"]) != report["manifest_sha256"]:
        raise ValueError("changed study manifest")
    report_digest = evidence.digest(report)
    role = metadata["role"]
    measured = report["observations"].get(arm, {}).get(role, {})
    if "actual" in metadata:
        metadata = metadata.copy()
        actual = metadata.pop("actual")
        if (metadata.pop("report_sha256", None) != report_digest or metadata.pop("arm", None) != arm
                or set(actual) != set(IDENTITY) or actual["role"] != role
                or any(measured.get(k) is not None and measured[k] != actual[k] for k in IDENTITY)):
            raise ValueError("external identity must match the saved report, arm and role")
        measured = measured | actual
    if "profile" in report["manifest"]:
        metadata = _from_plan(report, arm, metadata)
    _validate(metadata)
    if not all(measured.get(k) for k in ("provider", "snapshot", "deployment")):
        raise ValueError("missing actual Provider, snapshot or deployment")
    identity = {key: _label(measured[key]) for key in IDENTITY if key != "role"}
    if (identity["snapshot"].casefold() in ("ambiguous", "unknown", "latest", "unresolved", "alias")
            or measured.get("ambiguous") or measured.get("resolved") is False):
        raise ValueError("ambiguous snapshot")
    if measured.get("role", role) != role:
        raise ValueError("role conflicts with saved observation")
    _verify_identity(report, arm, dict(identity, role=role))
    observation = dict(metadata, identity=dict(identity, role=role), full=_summary(report["full"][arm]),
                       synthetic=report["synthetic"], disclosure="private", run_id=report["run_id"], arm=arm)
    observation["cells"] = _cells(report, arm, metadata)
    links = [i for i, link in enumerate(report["comparisons"]) if arm in (link["control"], link["candidate"])]
    source = dict(report_sha256=report_digest, comparisons=links)
    if "repricing" in report:
        source["repriced_from_sha256"] = report["repricing"]["source_sha256"]
        affected = set(report["repricing"]["request_ids"]) & set(report["full"][arm]["cost"]["request_ids"])
        if affected:
            tariff = report["requests"][min(affected)]["tariff"]
            observation["repricing"] = dict(date=tariff["date"], version=tariff["version"],
                                            tariff_sha256=evidence.digest(tariff), estimated_calls=len(affected))
    current = report["current"].get(arm, {})
    if role in current:
        changed = current[role] != identity["snapshot"]
        source["alias"] = dict(status="unmeasured" if changed else "same snapshot",
                               reasons=["snapshot"] if changed else [])
    catalog._screen(observation)
    return deepcopy(dict(version=1, observation=observation, source=source))


def _conditions(record):
    return {**record["identity"], **{key: record[key] for key in CONDITIONS}}


def signature(entry):
    """Expose the historical input requirements without inheriting any outcomes."""
    record = entry["observation"]
    scope = [{k: cell[k] for k in ("case_id", "language", "state", *CELL_INPUTS)}
             for cell in sorted(record["cells"], key=_key)]
    return deepcopy(dict(_conditions(record), cells=evidence.digest(scope), baseline=record["baseline"]))


def reuse(entry, current, *, as_of):
    """Compare owner-supplied current inputs. Return eligibility only, never a current score."""
    record = entry["observation"]
    when = date.fromisoformat(as_of)
    expected = signature(entry)
    reasons = [k for k, v in expected.items() if k not in current or current[k] != v]
    if current.keys() - expected.keys():
        reasons.append("unexpected input or ambiguous identity")
    if when < date.fromisoformat(record["measured_on"]):
        reasons.append("measurement in future")
    if any(row["missing"] for row in record["cells"]):
        reasons.append("missing evidence")
    status = "incompatible" if reasons else "reused history"
    if "valid_through" in record and when > date.fromisoformat(record["valid_through"]):
        reasons.append("expired freshness window")
        status = "stale"
    return dict(status=status, reasons=reasons, as_of=as_of, measured_on=record["measured_on"],
                limitations="Historical scope only. No current availability, billing or paired claims.")


def _counts(rows):
    counts = {field: sum(row[field] for row in rows) for field in ("planned", "decisive", "passes")}
    return dict(counts, success_rate=counts["passes"] / counts["decisive"] if counts["decisive"] else None)


def _coverage(record):
    suites = {name: _counts([r for r in record["cells"] if r["suite"] == name]) for name in SUITES}
    states = {state: [r for r in record["cells"] if r["state"] == state] for state in ("quarantined", "retired")}
    return dict(_counts(record["cells"]), measured_on=record["measured_on"], baseline=record["baseline"],
                missing=[r for r in record["cells"] if r["missing"]], suites=suites, **states)


def _view(left, right, keys, reasons, dates, *, frozen=False):
    languages = Counter(case for case, _ in keys)
    raw = {key: left[key]["weight"] / languages[key[0]] for key in keys}
    total = sum(raw.values())
    weights = {key: weight / total for key, weight in raw.items()}

    def side(rows, measured_on):
        selected = [r for r in rows.values() if r["suite"] == "Core"] if frozen else [rows[k] for k in keys]
        rate = sum(rows[k]["success_rate"] * w for k, w in weights.items()) if keys and not reasons else None
        return dict(_counts(selected), weighted_rate=rate, measured_on=measured_on)

    before, after = side(left, dates[0]), side(right, dates[1])
    delta = (after["weighted_rate"] - before["weighted_rate"]) * 100 if keys and not reasons else None
    return dict(before=before, after=after, delta_pp=delta, reasons=reasons,
                weights=[dict(case_id=c, language=l, weight=w) for (c, l), w in weights.items()])


def compare(before, after):
    """Describe historical overlap independently of the pooled full populations."""
    a, b = before["observation"], after["observation"]
    left, right = ({_key(row): row for row in record["cells"]} for record in (a, b))
    common, core, excluded, changed = [], [], [], []
    dates = a["measured_on"], b["measured_on"]
    earlier, later = _conditions(a), _conditions(b)
    incompatible = [k for k in earlier if earlier[k] != later[k]]
    withheld = [] if a["baseline"] == b["baseline"] else ["different Core baseline"]
    for key in sorted(left.keys() | right.keys()):
        rows = [side[key] for side in (left, right) if key in side]
        frozen = any(r["suite"] == "Core" for r in rows)
        reasons = incompatible.copy()
        if len(rows) < 2:
            reasons.append("absent before" if key not in left else "absent after")
        else:
            differences = [field for field in CELL_INPUTS if left[key][field] != right[key][field]]
            if differences:
                changed.append(dict(case_id=key[0], language=key[1],
                                    before={k: left[key][k] for k in differences},
                                    after={k: right[key][k] for k in differences}))
            reasons.extend(differences)
        if any(r["missing"] for r in rows):
            reasons.append("missing evidence")
        reasons.extend(sorted({r["state"] for r in rows if r["state"] != "active"}))
        if reasons:
            excluded.append(dict(case_id=key[0], language=key[1], reasons=reasons))
            if frozen and "incomplete Core" not in withheld:
                withheld.append("incomplete Core")
        else:
            common.append(key)
            if frozen:
                core.append(key)
    regressions = [dict(case_id=c, language=l, before=left[c, l]["success_rate"], after=right[c, l]["success_rate"])
                   for c, l in common if left[c, l]["success_rate"] > right[c, l]["success_rate"]]
    if not core and not withheld:
        withheld.append("no Core cells")
    return dict(core=_view(left, right, core, withheld, dates, frozen=True), changed=changed,
                intersection=_view(left, right, common, [] if common else ["no compatible cells"], dates),
                full=[_coverage(a), _coverage(b)], added=[right[k] for k in sorted(right.keys() - left.keys())],
                removed=[left[k] for k in sorted(left.keys() - right.keys())], excluded=excluded,
                regressions=regressions, limitations="Historical overlap only. Selective coverage can bias the "
                "intersection and change pooled rates. No contemporaneous pairs, availability or billing claims.")


def store(history, entry):
    """Append a create-once private file. Keep original reports separately under owner retention."""
    evidence.check_output(history)
    history.mkdir(mode=0o700, exist_ok=True)
    path = history / f"observation-{evidence.digest(entry)}.json"
    evidence.save(path, entry)
    return path


def read(path):
    entry = read_json(path)
    _version(entry)
    if path.name != f"observation-{evidence.digest(entry)}.json":
        raise ValueError("changed private observation")
    return entry


def lookup(history, *, provider, snapshot, deployment, role):
    """Return every dated observation for an exact measured identity, oldest first."""
    identity = dict(provider=provider, snapshot=snapshot, deployment=deployment, role=role)
    entries = (read(path) for path in sorted(history.glob("observation-*.json")))
    return sorted((e for e in entries if e["observation"]["identity"] == identity),
                  key=lambda e: date.fromisoformat(e["observation"]["measured_on"]))


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    commands = parser.add_subparsers(dest="command", required=True)
    for command, paths in {"record": ("report", "metadata", "history"),
                           "lookup": ("history", "identity", "out"),
                           "compare": ("before", "after", "out"),
                           "check": ("entry", "current", "out")}.items():
        sub = commands.add_parser(command, allow_abbrev=False)
        for name in paths:
            sub.add_argument(f"--{name}", type=Path, required=True)
        if command == "record":
            sub.add_argument("--arm", required=True)
        if command == "check":
            sub.add_argument("--as-of", required=True)
    args = parser.parse_args()
    if args.command == "record":
        print(store(args.history, observe(read_json(args.report), args.arm, read_json(args.metadata))))
        return
    if args.command == "lookup":
        result = lookup(args.history, **read_json(args.identity))
    elif args.command == "compare":
        result = compare(read(args.before), read(args.after))
    else:
        result = reuse(read(args.entry), read_json(args.current), as_of=args.as_of)
    evidence.check_output(args.out)
    evidence.save(args.out, result)
    print(args.out)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, TypeError, AttributeError, OSError) as error:
        print(f"Invalid private profile input or output ({type(error).__name__})", file=sys.stderr)
        sys.exit(2)
