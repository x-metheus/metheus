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

from evidence import digest, save
import plan
import recovery
import usage


def settlement(state, recorded):
    """Reconcile saved attempt evidence and owned resources independently of product judgments."""
    received = [a["attempt_id"] for a in state["attempts"] if "received_ns" in a]
    missing = [a["attempt_id"] for a in state["attempts"]
               if a.get("evidence") != "saved" or a["attempt_id"] not in recorded]
    complete = (state["stop"]["reason"] == "completed" and not state["reserved_nanos"] and not missing
                and all(s["cleanup"] == "reclaimed" for s in state["sessions"]))
    return dict(complete=complete, received=received, missing_attempt_evidence=missing,
                **{k: state[k] for k in ("stop", "settled_nanos", "reserved_nanos", "unresolved_nanos", "resources")})


_HELD = ("reserved", "unresolved")
_SECOND = 1_000_000_000


class WriterTimeout(sqlite3.OperationalError):
    """Could not acquire the ledger writer before SQLite's busy timeout."""


class Refused(ValueError):
    """No authority to start this attempt."""


class Exhausted(Refused):
    """This send exceeds a hard study limit even without pending reservations."""

def matches_settlement(hold, event):
    """Check a recorded attempt against the ledger's independent settlement."""
    return (hold["status"] == "settled" and event.get("known_nanos") == hold["charge_nanos"]
            and digest(event.get("receipt")) == hold["receipt_sha256"])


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
            # Let monitors read through commits and operators revoke during a monitor read.
            db.execute("PRAGMA journal_mode=WAL")
            db.execute("BEGIN IMMEDIATE")
            db.execute("CREATE TABLE study (manifest_sha256 TEXT NOT NULL, started_ns INTEGER NOT NULL)")
            db.execute("INSERT INTO study VALUES (?, ?)", (sha, clock_ns()))
            db.execute("CREATE TABLE attempts (id TEXT PRIMARY KEY, record TEXT NOT NULL)")
            db.execute("CREATE TABLE stop (record TEXT NOT NULL)")
            db.execute("CREATE TABLE sessions (home TEXT PRIMARY KEY, record TEXT NOT NULL)")
        return cls(path, manifest, clock_ns=clock_ns)

    @classmethod
    def recover_saved(cls, path, manifest):
        """Close a digest-bound ledger without exposing an executor for old inputs."""
        return cls(path, manifest, _recovery_only=True).recover()

    def __init__(self, path, manifest, *, clock_ns=time.monotonic_ns, _recovery_only=False):
        self._clock_ns = clock_ns
        path = Path(path).resolve()
        self.directory = path.parent
        self._uri = path.as_uri() + "?mode=rw"
        manifest = deepcopy(manifest)
        self._sha = plan.frozen_digest(manifest) if _recovery_only else plan.validate(manifest)
        self._inputs = None if _recovery_only else manifest["runner_inputs"]
        self._limits = manifest["profile"]["limits"]
        self._recipients = manifest["profile"]["recipients"]
        self._arms = {arm["id"]: arm["roles"] for arm in manifest["profile"]["arms"]}
        self._trials = {t["trial_id"]: t["arm"] for t in manifest["planned"] if not t["unavailable"]}
        self._priced = {(r["arm"], r["role"]) for r in manifest["estimate"]["roles"]
                        if r["total_nanos"] is not None}
        with self._transaction(read_only=True) as db:
            self._started_ns, = db.execute("SELECT started_ns FROM study").fetchone()
        identity = digest([path.name, self._sha, self._started_ns])
        self._stop_path = self.directory / f".stop-{identity}.json"

    @contextmanager
    def _transaction(self, *, metered_admission=False, read_only=False):
        # Writers share one slot across roles and processes. Wait at BEGIN
        # IMMEDIATE without replaying a transaction that could already have sent.
        # Keep the monitor's short bound when checking committed authority.
        timeout = 0.3 if read_only else 1.0
        with closing(sqlite3.connect(self._uri, uri=True, timeout=timeout)) as db, db:
            try:
                db.execute("BEGIN" if read_only else "BEGIN IMMEDIATE")
            except sqlite3.OperationalError as error:
                if read_only or error.sqlite_errorcode != sqlite3.SQLITE_BUSY:
                    raise
                raise WriterTimeout("study ledger busy") from error
            if db.execute("SELECT manifest_sha256 FROM study").fetchone() != (self._sha,):
                raise Refused("study plan mismatch")
            if not read_only and self._stop_requested() and not self._stop(db):
                # Freeze pending IDs under the writer lock before any subsequent
                # admission or settlement. A refused transaction may roll back,
                # so the intent stays beside the ledger permanently.
                intent = json.loads(self._stop_path.read_bytes())
                self._cancel(db, intent["reason"], intent["at_ns"])
            try:
                yield db
            except Exhausted:
                if metered_admission:
                    # The rejected reservation made no insertion. Commit the stop
                    # before a competing endpoint can admit a smaller request.
                    self._cancel(db, "exhausted")
                    db.commit()
                raise

    def _snapshot(self, db):
        attempts = [json.loads(row[0]) for row in db.execute("SELECT record FROM attempts ORDER BY rowid")]
        reserved = sum(a["spend_nanos"] for a in attempts if a["status"] in _HELD)
        unresolved = sum(a["spend_nanos"] for a in attempts if a["status"] == "unresolved")
        settled = sum(a["charge_nanos"] for a in attempts if a["status"] == "settled")
        return {"attempts": attempts, "started_ns": self._started_ns, "stop": self._stop(db),
                "sessions": self._sessions(db), "reserved_nanos": reserved, "settled_nanos": settled,
                "unresolved_nanos": unresolved, "resources": _resources(attempts),
                "currency": self._limits["currency"], "manifest_sha256": self._sha,
                "remaining_nanos": self._limits["spend_nanos"] - reserved - settled}

    def snapshot(self):
        with self._transaction() as db:
            return self._snapshot(db)

    @staticmethod
    def _stop(db):
        row = db.execute("SELECT record FROM stop").fetchone()
        return json.loads(row[0]) if row else None

    def _stop_requested(self):
        # Monitors need only the presence of an intent, even if it is damaged.
        try:
            self._stop_path.lstat()
        except FileNotFoundError:
            return False
        return True

    def cancel(self, reason="operator"):
        """Permanently close dispatch for every role. Keep the first cause and all liabilities."""
        if reason not in {"operator", "timeout", "exhausted", "recovery", "daemon_exit", "evidence", "cleanup",
                          "disconnect", "completed"}:
            raise ValueError("unknown study stop reason")
        try:
            with self._transaction() as db:
                self._cancel(db, reason)
        except WriterTimeout:
            # Publish once without the busy writer. Never replay the transaction
            # or report success while its liabilities still need recovery.
            try:
                save(self._stop_path, {"reason": reason, "at_ns": self._clock_ns()})
            except FileExistsError:
                pass  # Another worker already published the first cause.
            raise

    def _cancel(self, db, reason, at_ns=None):
        if not self._stop(db):
            attempts = self._snapshot(db)["attempts"]
            stop = {"reason": reason, "at_ns": self._clock_ns() if at_ns is None else at_ns,
                    "pending": [a["attempt_id"] for a in attempts if a["status"] in _HELD]}
            db.execute("INSERT INTO stop VALUES (?)", (json.dumps(stop),))

    def active(self, trial_id):
        """Watch the wall-clock caps even if the Daemon is idle between requests."""
        try:
            # Monitors need one committed snapshot, not the writer slot held by dispatch.
            with self._transaction(read_only=True) as db:
                if self._stop(db) or self._stop_requested():
                    return False
                starts = (json.loads(row[0]) for row in db.execute("SELECT record FROM attempts ORDER BY rowid"))
                first = next((a["reserved_ns"] for a in starts if a["trial_id"] == trial_id), None)
                now = self._clock_ns()
                if (self._started_ns <= now < self._started_ns + self._limits["seconds"] * _SECOND
                        and (first is None or first <= now < first + self._limits["task_seconds"] * _SECOND)):
                    return True
            self.cancel("timeout")
        except (Refused, OSError, sqlite3.Error):
            pass  # Cannot prove this scope still permits work.
        return False

    @staticmethod
    def _sessions(db):
        sessions = [json.loads(row[0]) for row in db.execute("SELECT record FROM sessions ORDER BY rowid")]
        for row in sessions:
            if "debug" in row and time.time() >= row["debug"]["expires_at"]:
                del row["debug"]
                db.execute("UPDATE sessions SET record = ? WHERE home = ?", (json.dumps(row), row["home"]))
        return sessions

    def _check_active(self, db):
        if self._inputs is None:
            raise Refused("recovery cannot admit work")
        if self._stop(db):
            raise Refused("study stopped")
        for row in self._sessions(db):
            if row["cleanup"] == "reclaimed":
                continue
            if row["cleanup"] != "active" or recovery.inspect_home(self.directory, row) != "busy":
                raise Refused("interrupted session needs recovery")

    def _reclaim(self, db, row):
        recovery.inspect_home(self.directory, row, reclaim=True)
        db.execute("UPDATE sessions SET record = ? WHERE home = ?", (json.dumps(row), row["home"]))

    @contextmanager
    def session(self, trial_id):
        """Register the peer and its Home before starting any child or listener."""
        with self._transaction() as db:
            self._check_active(db)
            row, lease = recovery.claim(self.directory, trial_id)
            db.execute("INSERT INTO sessions VALUES (?, ?)", (row["home"], json.dumps(row)))
            # Publish the lease and release the writer, but keep this connection open.
            # SQLite takes an exclusive lock to checkpoint and unlink the WAL on last
            # close. Doing that between requests can lock out the Daemon monitor.
            db.commit()
            try:
                yield row, lease
            finally:
                with self._transaction() as cleanup:
                    lease.close()
                    self._reclaim(cleanup, row)
                if row["cleanup"] != "reclaimed":
                    self.cancel("cleanup")

    def recover(self):
        """Close dispatch permanently, keep possible charges, reclaim only idle owned Homes."""
        self.cancel("recovery")
        with self._transaction() as db:
            for row in self._sessions(db):
                if row["cleanup"] != "reclaimed":
                    self._reclaim(db, row)
            for attempt in self._snapshot(db)["attempts"]:
                if attempt["status"] == "reserved":
                    attempt["status"] = "unresolved"
                if attempt.get("evidence") == "pending":
                    attempt["evidence"] = "missing"
                db.execute("UPDATE attempts SET record = ? WHERE id = ?", (json.dumps(attempt), attempt["attempt_id"]))
            return self._snapshot(db)

    @contextmanager
    def dispatch(self, attempt_id=None):
        """Serialize the controlled peer's single-use ticket acceptance with revocation."""
        if self._inputs != plan.runner_inputs():
            raise Refused("runner sources changed before dispatch")
        with self._transaction() as db:
            self._check_active(db)
            if attempt_id:
                attempt = json.loads(db.execute("SELECT record FROM attempts WHERE id = ?", (attempt_id,)).fetchone()[0])
                if attempt["status"] != "reserved" or "received_ns" in attempt:
                    raise Refused("inactive ticket")
                attempt["received_ns"] = self._clock_ns()
                db.execute("UPDATE attempts SET record = ? WHERE id = ?", (json.dumps(attempt), attempt_id))
            yield

    def run(self, dispatch, out, seconds, expires_at):
        """Close admission on the first stop and recover even after a failed evidence write."""
        try:
            if time.time() + seconds >= expires_at:
                self.cancel("timeout")
            else:
                dispatch()
                self.cancel("completed")
        except KeyboardInterrupt:
            self.cancel()
        except Exception as error:
            self.cancel("evidence")
            save(out / "interrupted.json", {"error": type(error).__name__})
        finally:
            state = self.recover()
        return state

    def _priced_role(self, trial_id, role):
        arm = self._trials.get(trial_id)
        if (arm, role) not in self._priced:
            raise Refused("unavailable trial, unplanned role or unknown price")
        return self._arms[arm][role]

    def route(self, trial_id, role):
        """Return a detached copy of the planned route. This does not admit a request."""
        settings = self._priced_role(trial_id, role)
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
        if output_tokens > self._priced_role(trial_id, role)["output_tokens"]:
            raise Refused("role output_tokens limit")
        with self._transaction(metered_admission=request_sha256 is not None) as db:
            state = self._snapshot(db)
            self._check_active(db)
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
                if self._limits["spend_nanos"] - state["settled_nanos"] < spend_nanos:
                    raise Exhausted("spend_nanos limit")
                raise Refused("spend_nanos limit")
            record = dict(attempt_id=attempt_id, trial_id=trial_id, role=role, status="reserved",
                          retry_of=retry_of, **bounds)
            if request_sha256 is not None:
                record.update(request_sha256=request_sha256, evidence="pending")
            costs = _resources([record])
            for key, amount in costs.items():
                if state["resources"][key] + amount > self._limits[key]:
                    if key not in {"retries", "concurrency"} and (
                            key in {"requests", "turns", "tool_calls"} or not state["resources"]["concurrency"]):
                        raise Exhausted(f"{key} limit")
                    raise Refused(f"{key} limit")
            trial = [a for a in state["attempts"] if a["trial_id"] == trial_id]
            for key in ("turns", "tool_calls"):
                if sum(a[key] for a in trial) + costs[key] > self._limits["task_" + key]:
                    raise Exhausted(f"task_{key} limit")
            now = self._clock_ns()
            deadline = now + seconds * _SECOND
            started = state["started_ns"]
            if now < (state["attempts"][-1]["reserved_ns"] if previous else started):
                raise Refused("study clock changed")
            if not seconds or deadline > started + self._limits["seconds"] * _SECOND:
                raise Exhausted("seconds limit")
            task_start = trial[0]["reserved_ns"] if trial else now
            if deadline > task_start + self._limits["task_seconds"] * _SECOND:
                raise Exhausted("task_seconds limit")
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

    def note_evidence(self, attempt_id, *, saved):
        with self._attempt(attempt_id) as record:
            record["evidence"] = "saved" if saved else "missing"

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
            if "received_ns" in record:
                raise ValueError("controlled peer already received this attempt")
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
