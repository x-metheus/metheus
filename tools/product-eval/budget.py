"""Durable admission for a single offline, simulated study.

Create once in the study's private directory. All workers reopen the same path
and frozen plan. Only a successful reserve() permits one simulated send.
The simulator must supply enforceable maxima in the plan currency, identify
retries and enforce the returned monotonic deadline before and during dispatch.
The plan's synthetic prices establish coverage only. They cannot bound a send.

The study clock starts on creation, each trial clock on its first reservation.
Use a common monotonic clock within one host boot. Reopening never replays work.
Unresolved amounts are included in reserved_nanos and hold concurrency slots.
Requests, retries, turns and tool calls count at admission even after release.
"""

from contextlib import closing, contextmanager
from copy import deepcopy
import json
import os
from pathlib import Path
import sqlite3
import time

from evidence import digest
import plan
import usage


_HELD = ("reserved", "unresolved")
_SECOND = 1_000_000_000


class Refused(ValueError):
    """No authority to start this attempt."""


def _resources(attempts):
    counts = {"requests": len(attempts), "retries": sum(a["retry_of"] is not None for a in attempts),
              "concurrency": sum(a["status"] in _HELD for a in attempts)}
    for key in ("turns", "tool_calls"):
        counts[key] = sum(a[key] for a in attempts)
    for key in ("input_tokens", "output_tokens"):
        counts[key] = 0
        for attempt in attempts:
            if attempt["status"] != "released":
                actual = attempt.get("actual_" + key)
                counts[key] += attempt[key] if actual is None else actual
    counts["tokens"] = counts["input_tokens"] + counts["output_tokens"]
    return counts


class Ledger:
    @classmethod
    def create(cls, path, manifest, *, clock_ns=time.monotonic_ns):
        sha = plan.validate(manifest)
        for key in plan.LIMITS:
            if manifest["profile"]["limits"][key] is None:
                raise Refused(f"unknown {key} limit")
        os.close(os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600))
        with closing(sqlite3.connect(path)) as db, db:
            db.execute("BEGIN IMMEDIATE")
            db.execute("CREATE TABLE study (manifest_sha256 TEXT NOT NULL, started_ns INTEGER NOT NULL)")
            db.execute("INSERT INTO study VALUES (?, ?)", (sha, clock_ns()))
            db.execute("CREATE TABLE attempts (id TEXT PRIMARY KEY, record TEXT NOT NULL)")
        return cls(path, manifest, clock_ns=clock_ns)

    def __init__(self, path, manifest, *, clock_ns=time.monotonic_ns):
        self._clock_ns = clock_ns
        self._uri = Path(path).resolve().as_uri() + "?mode=rw"
        manifest = deepcopy(manifest)
        self._sha = plan.validate(manifest)
        self._limits = manifest["profile"]["limits"]
        self._recipients = manifest["profile"]["recipients"]
        self._arms = {arm["id"]: arm["roles"] for arm in manifest["profile"]["arms"]}
        self._trials = {t["trial_id"]: t["arm"] for t in manifest["planned"] if not t["unavailable"]}
        self._priced = {(r["arm"], r["role"]) for r in manifest["estimate"]["roles"]
                        if r["total_nanos"] is not None}
        with self._transaction() as db:
            self._started_ns, = db.execute("SELECT started_ns FROM study").fetchone()

    @contextmanager
    def _transaction(self):
        with closing(sqlite3.connect(self._uri, uri=True)) as db, db:
            db.execute("BEGIN IMMEDIATE")
            if db.execute("SELECT manifest_sha256 FROM study").fetchone() != (self._sha,):
                raise Refused("study plan mismatch")
            yield db

    def _snapshot(self, db):
        attempts = [json.loads(row[0]) for row in db.execute("SELECT record FROM attempts ORDER BY rowid")]
        reserved = sum(a["spend_nanos"] for a in attempts if a["status"] in _HELD)
        unresolved = sum(a["spend_nanos"] for a in attempts if a["status"] == "unresolved")
        settled = sum(a["charge_nanos"] for a in attempts if a["status"] == "settled")
        return {"attempts": attempts, "started_ns": self._started_ns,
                "reserved_nanos": reserved, "settled_nanos": settled,
                "unresolved_nanos": unresolved, "resources": _resources(attempts),
                "currency": self._limits["currency"], "manifest_sha256": self._sha,
                "remaining_nanos": self._limits["spend_nanos"] - reserved - settled}

    def snapshot(self):
        with self._transaction() as db:
            return self._snapshot(db)

    def route(self, trial_id, role):
        """Return a detached copy of the planned route. This does not admit a request."""
        arm = self._trials.get(trial_id)
        if (arm, role) not in self._priced:
            raise Refused("unavailable trial, unplanned role or unknown price")
        settings = self._arms[arm][role]
        return deepcopy(settings), deepcopy(self._recipients[settings["recipient"]])

    def reserve(self, attempt_id, trial_id, role, *, spend_nanos, input_tokens, output_tokens,
                seconds, turns, tool_calls, retry_of=None, request_sha256=None):
        """Commit a unique hold or raise Refused. Counts are increments for this send."""
        if not isinstance(attempt_id, str) or not attempt_id.strip():
            raise Refused("expected a distinct attempt_id")
        bounds = dict(spend_nanos=spend_nanos, input_tokens=input_tokens, output_tokens=output_tokens,
                      seconds=seconds, turns=turns, tool_calls=tool_calls)
        for key, value in bounds.items():
            if type(value) is not int or value < 0:
                raise Refused(f"unknown or invalid {key} bound")
        arm = self._trials.get(trial_id)
        if (arm, role) not in self._priced:
            raise Refused("unavailable trial, unplanned role or unknown price")
        if output_tokens > self._arms[arm][role]["output_tokens"]:
            raise Refused("role output_tokens limit")
        with self._transaction() as db:
            state = self._snapshot(db)
            if any(a.get("exceeded_bounds") for a in state["attempts"]):
                raise Refused("confirmed usage exceeded a prior bound")
            previous = {a["attempt_id"]: a for a in state["attempts"]}
            if attempt_id in previous:
                raise Refused("duplicate attempt_id")
            # Bind implicit repeats under the same write lock as admission, even
            # across multiple forwarding processes or a reopened ledger.
            if request_sha256 is not None:
                prior = next((a for a in reversed(state["attempts"]) if a["trial_id"] == trial_id
                              and a["role"] == role and a.get("request_sha256") == request_sha256), None)
                if prior:
                    if prior["status"] in _HELD:
                        raise Refused("cannot replay an outstanding request")
                    retry_of = prior["attempt_id"]
            if retry_of is not None:
                parent = previous.get(retry_of)
                if not parent or parent["trial_id"] != trial_id or parent["role"] != role:
                    raise Refused("retry needs a prior attempt in the same trial and role")
            if state["remaining_nanos"] < spend_nanos:
                raise Refused("spend_nanos limit")
            record = dict(attempt_id=attempt_id, trial_id=trial_id, role=role, status="reserved",
                          retry_of=retry_of, **bounds)
            if request_sha256 is not None:
                record["request_sha256"] = request_sha256
            costs = _resources([record])
            for key, amount in costs.items():
                if state["resources"][key] + amount > self._limits[key]:
                    raise Refused(f"{key} limit")
            trial = [a for a in state["attempts"] if a["trial_id"] == trial_id]
            for key in ("turns", "tool_calls"):
                if sum(a[key] for a in trial) + costs[key] > self._limits["task_" + key]:
                    raise Refused(f"task_{key} limit")
            now = self._clock_ns()
            deadline = now + seconds * _SECOND
            started = state["started_ns"]
            if now < (state["attempts"][-1]["reserved_ns"] if previous else started):
                raise Refused("study clock changed")
            if not seconds or deadline > started + self._limits["seconds"] * _SECOND:
                raise Refused("seconds limit")
            task_start = trial[0]["reserved_ns"] if trial else now
            if deadline > task_start + self._limits["task_seconds"] * _SECOND:
                raise Refused("task_seconds limit")
            record.update(reserved_ns=now, deadline_ns=deadline)
            db.execute("INSERT INTO attempts VALUES (?, ?)", (attempt_id, json.dumps(record)))
            return record

    @contextmanager
    def _attempt(self, attempt_id):
        if not isinstance(attempt_id, str):
            raise ValueError("expected a text attempt_id")
        with self._transaction() as db:
            row = db.execute("SELECT record FROM attempts WHERE id = ?", (attempt_id,)).fetchone()
            if row is None:
                raise ValueError("unknown attempt")
            record = json.loads(row[0])
            yield record
            db.execute("UPDATE attempts SET record = ? WHERE id = ?", (json.dumps(record), attempt_id))

    def mark_unresolved(self, attempt_id):
        """Report a lost response without undoing a concurrent settlement."""
        with self._attempt(attempt_id) as record:
            if record["status"] == "reserved":
                record["status"] = "unresolved"

    def release(self, attempt_id, *, unsent_proof):
        """The simulator must verify and cite evidence the request never left."""
        if not isinstance(unsent_proof, str) or not unsent_proof.strip():
            raise ValueError("missing evidence reference")
        with self._attempt(attempt_id) as record:
            if record["status"] not in _HELD and record.get("unsent_proof") != unsent_proof:
                raise ValueError("conflicting disposition")
            record.update(status="released", unsent_proof=unsent_proof)

    def settle(self, attempt_id, receipt):
        """Accept a usage.py receipt with a confirmed bill and request_id equal to attempt_id."""
        measured = usage.measure_request(receipt, currency=self._limits["currency"])
        if measured["billing"] != "reconciled_bill" or measured.get("request_id") != attempt_id:
            raise ValueError("expected a confirmed bill for this attempt")
        with self._attempt(attempt_id) as record:
            role = self._arms[self._trials[record["trial_id"]]][record["role"]]
            if any(receipt.get(key) != role[key] for key in ("provider", "model")):
                raise ValueError("receipt does not match the planned role")
            if record["status"] not in _HELD:
                if record.get("receipt_sha256") != digest(receipt):
                    raise ValueError("conflicting receipt")
                return
            actual = {"spend_nanos": measured["total_nanos"], "input_tokens": measured["input_tokens"],
                      "output_tokens": measured["output_tokens"]}
            record["exceeded_bounds"] = [k for k, v in actual.items() if v is not None and v > record[k]]
            record.update(status="settled", charge_nanos=measured["total_nanos"], receipt_sha256=digest(receipt),
                          actual_input_tokens=measured["input_tokens"], actual_output_tokens=measured["output_tokens"])
