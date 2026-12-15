"""Scripted model controls and sanitized observations shared by offline memory cases."""

from collections import Counter
from contextlib import closing
import re
import sqlite3
from threading import Lock
import time
from uuid import UUID

from evidence import digest
from workload import LIMITS, memory_fixture


SMALL = dict(message_tokens=16000, batch_tokens=3200, retain_tokens=3200, reflection_tokens=12000)
LARGE = dict(message_tokens=60000, batch_tokens=16000, retain_tokens=12000, reflection_tokens=12000)


def boundary_configurations():
    """Yield control, advertised metadata, explicit settings and expected runtime policy."""
    for limit in (158191, 158192, 158193):
        metadata = dict(LIMITS, max_input_tokens=limit)
        yield "defaults", metadata, {}, SMALL if limit == 158191 else LARGE
        yield "fixed", metadata, LARGE, LARGE
        if limit == 158192:
            yield "raw-only", metadata, {"message_tokens": 60000}, dict(LARGE, batch_tokens=12000)


def model_budget(metadata, reserve):
    """Derive the pinned input limit, never substitute the logged history capacity."""
    limit = metadata["max_input_tokens"]
    window = metadata["context_window"]
    margin = min(limit // 8, 8192)
    return dict(metadata=metadata, output_reserve=reserve, safety_margin=margin, observed_input=None,
                derived_input=None if reserve is None else max(0, min(limit, max(0, window - reserve)) - margin))


def measurements(root, count, timeout=2):
    """Allow the Daemon log writer to flush. Missing rows stay missing."""
    api = memory_fixture()
    deadline = time.monotonic() + timeout
    while True:
        rows = api.memory_measurements(root)
        if len(rows) >= count or time.monotonic() >= deadline:
            return rows
        time.sleep(0.01)


def wait_for_backstop(root, role, record, timeout=5):
    """Hold the scripted worker until this disposable Daemon waits on it.

    Each delayed history has its own Home and one pressure turn. A timeout
    releases the worker so the independent runtime and projection checks can
    still report what happened, including a failure to wait.
    """
    deadline = time.monotonic() + timeout
    while True:
        for log in (root / "logs").glob("agent-daemon.log*"):
            if any("memory_wait " in line and f"{role}=true" in line for line in log.read_text().splitlines()):
                return
        if time.monotonic() >= deadline:
            record("process", "wait_timeout", scope=f"{role}_backstop")
            return
        time.sleep(0.01)


def committed_history(history):
    """Synthetic source IDs and the pinned plain-text raw history estimator, before projection."""
    api = memory_fixture()
    sources = api.committed_sources("offline", history)
    sizes = {entry["id"]: (len(entry["text"].encode()) + 1) // 2 + 12 for entry in history}
    return dict(sources=sources, messages=len(history), raw_estimator="ceil(UTF-8 bytes / 2) + 12 per message",
                raw_tokens={marker: sizes[message_id] for marker, message_id in sources.items()})


def injected_summaries(system):
    """Project plain synthetic summaries from dispatched sections, excluding the XML wrappers."""
    sections = re.findall(r"<observational_memory(?:\s[^>]*)?>\n(.*?)\n</observational_memory>", system, re.S)
    return [dict(text_sha256=digest(section.partition("\n\n")[2]),
                 log_tokens_estimate=(len(section.encode()) + 1) // 2 + 12) for section in sections]


def observation_snapshot(root, bot):
    """Read only this fixture Bot's ranges, activation state and synthetic sentinels."""
    uri = (root / "metheus.sqlite3").as_uri() + "?mode=ro"
    api = memory_fixture()
    with closing(sqlite3.connect(uri, uri=True, timeout=1)) as db:
        rows = db.execute("SELECT after_id, through_id, active, text FROM memory_observations "
                          "WHERE bot_id = ? ORDER BY through_id", (UUID(bot).bytes,))
        return [dict(range=[after, through], active=bool(active), text_sha256=digest(text),
                     text_bytes=len(text.encode()), sources=dict(Counter(api.SOURCE.findall(text))))
                for after, through, active, text in rows]


def staged_reflection(root, bot, timeout=0):
    """Read a candidate in this disposable Bot before it replaces active Observations."""
    uri = (root / "metheus.sqlite3").as_uri() + "?mode=ro"
    deadline = time.monotonic() + timeout
    with closing(sqlite3.connect(uri, uri=True, timeout=1)) as db:
        while True:
            row = db.execute("SELECT through_id, text FROM memory_staged_reflections WHERE bot_id = ?",
                             (UUID(bot).bytes,)).fetchone()
            if row:
                return dict(through=row[0], text_sha256=digest(row[1]),
                            sources=dict(Counter(memory_fixture().SOURCE.findall(row[1]))))
            if time.monotonic() >= deadline:
                return None
            time.sleep(0.01)


def wait_prepared(root, bot, timeout=5):
    deadline = time.monotonic() + timeout
    while True:
        staged = [row for row in observation_snapshot(root, bot) if not row["active"]]
        if staged or time.monotonic() >= deadline:
            return staged
        time.sleep(0.01)


class MemoryRequests:
    """Capture the existing Provider's observations at receipt and after dispatch drains."""

    def __init__(self, record, models=("scripted-model",)):
        self.record = record
        self.models = models
        self.calls = []
        self._lock = Lock()
        self.origin = time.monotonic()

    def __call__(self, kind, call):
        if kind != "request":
            raise ValueError("unexpected Provider event")
        # Controlled peers can overlap. Finish enumerates this same order after dispatch drains.
        with self._lock:
            self.calls.append(call)
            self._publish(len(self.calls), call)

    def _publish(self, request_id, call):
        self.record("process", "memory_request", request_id=request_id, role=call["kind"],
                    turn=call["turn"], model=call["model"] if call["model"] in self.models else None,
                    started_s=call["started"] - self.origin,
                    ranges=call["observation_ranges"], raw=call["raw"], observations=call["observations"],
                    raw_history_bytes=call["raw_history_bytes"], log_bytes=call["observation_section_bytes"],
                    wire_input_tokens_estimate=call["wire_input_tokens_estimate"],
                    wire_estimator="ceil(JSON UTF-8 bytes / 4)", provider_usage=None,
                    **({"attempt_id": call["attempt_id"]} if "attempt_id" in call else {}))

    def finish(self):
        for request_id, call in enumerate(self.calls, 1):
            finished = call["finished"]
            self.record("process", "provider_finish", request_id=request_id, role=call["kind"],
                        finished_s=finished - self.origin if finished is not None else None,
                        error="provider_error" in call, canceled=call.get("client_cancelled", False))
