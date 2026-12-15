"""Offline task and study costs. Money is integer billionths, rounded half-even."""

from collections import defaultdict
from copy import deepcopy
from fractions import Fraction

import comparison
import evidence
import usage


_OVERHEAD = {"setup", "prewarm", "user", "grader", "overhead", "unassigned"}


def _split(nanos, weights):
    """Largest remainder with stable trial-ID tie breaking, conserving every nano."""
    total = sum(weights.values())
    parts = {key: divmod(nanos * weight, total) for key, weight in weights.items()}
    result = {key: quotient for key, (quotient, _) in parts.items()}
    remainder = nanos - sum(result.values())
    for key in sorted(parts, key=lambda k: (-parts[k][1], k))[:remainder]:
        result[key] += 1
    return result


def _assign(report):
    tasks = {key: [] for key in report["goals"]}
    overhead = []
    allocations = report["allocations"]
    if allocations.keys() - report["requests"].keys():
        raise ValueError("allocation for unknown request")
    for name, row in report["requests"].items():
        row.pop("shares", None)
        row.pop("unresolved_share", None)
        parent = row.get("trial_id")
        if parent is not None and parent not in tasks:
            raise ValueError("unknown trial_id")
        if row.get("role") in _OVERHEAD or row.get("phase") == "prewarm":
            if name in allocations or "shared_with" in row:
                raise ValueError("overhead cannot also be product work")
            overhead.append(row)
            continue
        owners = row.get("shared_with", [parent])
        if (not isinstance(owners, list) or not owners or len(set(owners)) != len(owners)
                or set(owners) - tasks.keys() or (parent is not None and parent not in owners)):
            raise ValueError("expected distinct planned parent trials")
        if name in allocations:
            weights = allocations[name]
            if weights.keys() != set(owners) or any(type(w) is not int or w <= 0 for w in weights.values()):
                raise ValueError("expected positive allocation weights for every parent")
            if row["known_nanos"] is not None:
                row["shares"] = _split(row["known_nanos"], weights)
        for key in owners:
            tasks[key].append(row)
    return tasks, overhead


def _selected(tasks, ids):
    selected = set(ids)
    rows = {r["request_id"]: r for key in ids for r in tasks[key]}
    for row in rows.values():
        owners = row.get("shared_with", [])
        if selected.issuperset(owners):
            yield row
        elif "shares" in row:
            share = sum(row["shares"][key] for key in selected.intersection(owners))
            yield dict(row, known_nanos=share, total_nanos=share if row["total_nanos"] is not None else None)
        else:
            yield dict(row, known_nanos=None, total_nanos=None, unresolved_share=True)


def _cost(rows, currency, missing=()):
    known = [row["known_nanos"] for row in rows if row["known_nanos"] is not None]
    priced = sum(row["total_nanos"] is not None for row in rows)
    return {"currency": currency, "request_ids": [row["request_id"] for row in rows],
            "unresolved_shares": [r["request_id"] for r in rows if r.get("unresolved_share")],
            "attempts": len(rows), "priced_calls": priced, "known_nanos": sum(known) if known else None,
            "missing_trials": sorted(missing),
            "total_nanos": sum(known) if rows and not missing and priced == len(rows) else None}


def _by_role(rows, currency):
    groups = defaultdict(list)
    for row in rows:
        groups[row.get("role", "main")].append(row)
    return {role: {**_cost(group, currency), "cache": usage.cache_summary(group)}
            for role, group in groups.items()}


def _product(tasks, ids, verdicts, currency, missing):
    rows = list(_selected(tasks, ids))
    cost = _cost(rows, currency, missing.intersection(ids))
    passes = sum(verdicts[key] == "pass" for key in ids)
    total = cost["total_nanos"]
    cost.update(passes=passes, per_success_nanos=round(Fraction(total, passes)) if passes and total is not None else None,
                by_role=_by_role(rows, currency))
    return cost


def populations(report):
    """Traverse the same standalone, paired and language slices for cost and timing."""
    for population in [report["full"], *(link["matched"] for link in report["comparisons"])]:
        for arm in population.values():
            yield arm, [arm, *arm["by_language"].values()]


def _populate(report, currency):
    tasks, overhead = _assign(report)
    missing = {key for key in report["started_trial_ids"] if not tasks[key]}
    for arm, groups in populations(report):
        goals = defaultdict(list)
        for key in arm["trial_ids"]:
            goals[report["goals"][key]].append(key)
        for group in groups:
            cost = _product(tasks, group["trial_ids"], arm["verdicts"], currency, missing)
            group["cost"] = cost
            group["cache"] = usage.cache_summary([report["requests"][key] for key in cost["request_ids"]])
        arm["cost"]["by_goal"] = {goal: _product(tasks, ids, arm["verdicts"], currency, missing)
                                 for goal, ids in goals.items()}
    report.update(tasks={key: _cost(list(_selected(tasks, [key])), currency, missing & {key}) for key in tasks},
                  overhead=_cost(overhead, currency), study=_cost(report["requests"].values(), currency, missing))
    report["overhead"]["by_role"] = _by_role(overhead, currency)
    return report


def reprice(report, tariff):
    """Return a separate estimate for one Provider/model. Leave other charges unchanged."""
    currency = report["study"]["currency"]
    requests = report["requests"]
    study = report["study"]
    if (not tariff.get("provider") or not tariff.get("model") or tariff.get("currency") != currency
            or study["total_nanos"] is None or study["attempts"] != len(requests)
            or set(study["request_ids"]) != requests.keys()
            or any(r["request_id"] != key or r["currency"] != currency or r["total_nanos"] is None
                   for key, r in requests.items())
            or sum(r["total_nanos"] for r in requests.values()) != study["total_nanos"]):
        raise ValueError("repricing requires a matching tariff, complete original charges and the same currency")
    result = deepcopy(report)
    changed = []
    for name, row in result["requests"].items():
        if any(row.get(field) != tariff.get(field) for field in ("provider", "model")):
            continue
        row.pop("bill", None)
        row["tariff"] = deepcopy(tariff)
        estimate = usage.measure_request(row, currency=currency)
        if estimate["total_nanos"] is None:
            raise ValueError(f"incompatible tariff or incomplete usage for {name}")
        result["requests"][name] = estimate
        changed.append(name)
    if not changed:
        raise ValueError("no matching Provider and model")
    result["repricing"] = {"source_sha256": evidence.digest(report), "request_ids": changed}
    return _populate(result, currency)


def _ledger_receipts(manifest, ledger, receipts):
    """Join optional original receipts by digest. A lost receipt does not erase a settled bill."""
    roles = {a["id"]: a["roles"] for a in manifest["profile"]["arms"]}
    arms = {row["trial_id"]: row["arm"] for row in manifest["planned"]}
    supplied = {}
    for row in receipts:
        if row["request_id"] in supplied:
            raise ValueError("duplicate request_id")
        supplied[row["request_id"]] = row
    for attempt in ledger["attempts"]:
        name, status = attempt["attempt_id"], attempt["status"]
        if status == "released":
            continue
        trial, role = attempt["trial_id"], attempt["role"]
        planned = roles[arms[trial]][role]
        row = {"request_id": name, "provider": planned["provider"], "model": planned["model"]}
        if status == "settled":
            if name in supplied:
                row = supplied.pop(name)
                if (evidence.digest(row) != attempt["receipt_sha256"] or row.get("trial_id", trial) != trial
                        or row.get("role", role) != role or row["bill"]["nanos"] != attempt["charge_nanos"]):
                    raise ValueError("conflicting ledger receipt")
            else:
                row["bill"] = {"source": attempt["receipt_sha256"], "currency": ledger["currency"],
                               "nanos": attempt["charge_nanos"]}
        elif status not in ("reserved", "unresolved"):
            raise ValueError("unknown ledger disposition")
        yield dict(row, trial_id=trial, role=role, retry_of=attempt["retry_of"], ledger_status=status)
    if supplied:
        raise ValueError("receipt without settled ledger attempt")


def _checked(receipts, run, currency):
    for row in receipts:
        name = row.get("request_id")
        if not isinstance(name, str) or not name.strip():
            raise ValueError("expected a nonempty request_id")
        if row.get("run_id", run) != run or row.get("currency", currency) != currency:
            raise ValueError("receipt for another study or currency")
        yield row


def summarize(manifest, trials, assessments, receipts=(), *, ledger=None, currency=None,
              links=None, seed=0, k=2, allocations=None, trial_manifests=None, legacy_gaps=None, progress=None):
    """Add task, full and matched arm costs to comparison.compare, retaining its quality results.

    Supply one usage.py receipt per attempt, keeping an empty usage/bill row for
    a lost receipt. A budget.Ledger.snapshot() can supply the attempt inventory
    and settled bills instead, optionally supplemented with the original receipts.
    Product work defaults to main and needs a parent trial_id or shared_with
    list. For a shared request, allocations[request_id] maps every parent trial
    to its predeclared positive integer weight. Omit unresolved weights entirely.
    """
    report = comparison.compare(manifest, trials, assessments, links=links, seed=seed, k=k,
                                trial_manifests=trial_manifests, legacy_gaps=legacy_gaps, progress=progress)
    planned = manifest.get("profile", {}).get("limits", {}).get("currency")
    currency = currency or planned or "USD"
    if planned and currency != planned:
        raise ValueError("expected the study currency")
    if ledger is not None:
        if ledger["manifest_sha256"] != report["manifest_sha256"] or ledger["currency"] != currency:
            raise ValueError("ledger does not match the study")
        receipts = _ledger_receipts(manifest, ledger, receipts)
    report["goals"] = {row["trial_id"]: row["goal"] for row in manifest["planned"]}
    report["requests"] = usage.measure_requests(_checked(receipts, report["run_id"], currency), currency=currency)
    report["allocations"] = allocations or {}
    _populate(report, currency)
    if ledger is not None:
        report["study"].update(reserved_nanos=ledger["reserved_nanos"], unresolved_nanos=ledger["unresolved_nanos"])
    return report
