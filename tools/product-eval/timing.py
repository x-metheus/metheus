"""One task per sample, measured on one observer's monotonic clock."""

import threading

from evidence import digest

COMMIT_FEEDBACK = ("interim", "terminal", "question", "card")
FEEDBACK = ("status", *COMMIT_FEEDBACK)
CLIENT = ("first_feedback", "useful_content", *(f"feedback_{kind}" for kind in FEEDBACK))
METRICS = ("schedule_lateness", "dispatch", "provider_first_token", "daemon_status", *CLIENT,
           "interim_commit", "terminal_commit", "completion", "background_drain",
           "human_wait", "simulator_wait", "non_wait_wall", "work", "parallel_work")
WAITS = ("human", "simulator")
SCHEDULED_TIMING_VERSION = 2


class ProviderTiming:
    """Observe loopback stream writes and only the Provider work in flight at settlement."""

    def __init__(self, record):
        self.record = record
        self.active = {}
        self.changed = threading.Condition()

    def __call__(self, kind, call):
        with self.changed:
            if kind == "request":
                start = self.record("process", "span_start", role=call["kind"])
                self.active[id(call)] = start["seq"]
            elif kind == "first_token":
                self.record("process", "provider_first_token", start=self.active[id(call)], role=call["kind"])
            elif kind == "finished":
                self.record("process", "span_end", start=self.active.pop(id(call)))
                self.changed.notify_all()

    def settled(self, snapshot, *, limit_s=1):
        with self.changed:
            pending = set(self.active.values())
            self.record("effects", "outcome_verified", snapshot=snapshot["seq"], pending=sorted(pending))
            drained = self.changed.wait_for(lambda: pending.isdisjoint(self.active.values()), timeout=limit_s)
            self.record("process", "drain_finished" if drained else "wait_timeout",
                        scope="provider_drain", limit_ns=int(limit_s * 1e9))


def _duration(spans, minimum=1):
    """Time covered by at least minimum spans, regardless of nesting."""
    edges = [(s[edge], change) for s in spans for edge, change in (("start_ns", 1), ("end_ns", -1))]
    active = previous = total = 0
    for offset, change in sorted(edges):
        if active >= minimum:
            total += offset - previous
        active += change
        previous = offset
    return total


def _durations(spans, elapsed):
    work = [s for s in spans if s["role"] not in WAITS]
    if work and all("end_ns" in s for s in work):
        elapsed["work"] = _duration(work)
        elapsed["parallel_work"] = _duration(work, minimum=2)
    waits = [s for s in spans if s["role"] in WAITS]
    for role in WAITS:
        group = [s for s in waits if s["role"] == role]
        if group and all("end_ns" in s for s in group):
            elapsed[role + "_wait"] = _duration(group)
    if waits and "completion" in elapsed and all(s.get("end_ns", float("inf")) <= elapsed["completion"] for s in waits):
        elapsed["non_wait_wall"] = elapsed["completion"] - _duration(waits)


def _scheduled_feedback(events, trigger):
    # These cases observe one Bot and one scheduled task, with serial webhook deliveries.
    # The SSE stream doesn't carry the webhook tick. Stop at the next delivery even
    # if the previous settlement was lost, and retain observations across a restart.
    before = next((e for e in reversed(events) if e["seq"] < trigger["seq"]
                   and e["kind"] == "snapshot" and e.get("phase") == "trigger"), None)
    if not before:
        return
    for event in events:
        if event["seq"] <= trigger["seq"]:
            continue
        kind = event["kind"]
        if kind in ("trigger", "settlement") or (kind == "snapshot" and event.get("phase") == "trigger"):
            break
        if (event.get("bot") != before["bot"] or event.get("taskId", trigger["task"]) != trigger["task"]
                or event.get("tick", trigger["tick"]) != trigger["tick"]):
            continue
        if kind == "wait_timeout" and event.get("task") == trigger["task"] and event.get("tick") == trigger["tick"]:
            yield event
            break
        if kind == "committed" and event.get("background"):
            yield event
        elif kind == "activity_status":
            yield event


def _scheduled(events, count, observer):
    """The collector observes webhook acceptance and settlement, including restart time."""
    runs = []
    for tick in range(1, count + 1):
        rows = [e for e in events if e.get("tick") == tick]
        accepted = [e for e in rows if e["kind"] == "trigger" and e["status"] == 202]
        if len(accepted) != 1:
            continue
        trigger, = accepted
        task = trigger["task"]
        window = [dict(trigger, kind="trigger_accepted"), *_scheduled_feedback(events, trigger)]
        outcomes = [e for e in rows if e["kind"] == "settlement" and e["task"] == task
                    and e["seq"] > trigger["seq"] and e["idle"] == [task]]
        if len(outcomes) == 1:
            end, = outcomes
            quiet = not any(end[key] for key in ("commits", "notifications", "errors", "failures"))
            window.append(dict(end, kind="quiet_settled" if quiet else "outcome_verified"))
        sample = measure(window, observer=observer)
        censored = "completion" not in sample["elapsed_ns"] and not sample.get("timeout")
        runs.append(dict(sample, task=task, tick=tick, censored=censored))
    return {"runs": runs}


def measure(events, *, observer="collector", scheduled_runs=None):
    """Replay one isolated task. evidence.capture supplies the default collector clock."""
    if scheduled_runs:
        return _scheduled(events, scheduled_runs, observer)
    elapsed, evidence, spans = {}, {}, {}
    sample = {"observer": observer, "elapsed_ns": elapsed, "evidence": evidence}
    origin = previous = waiting = None
    for event in events:
        if event.get("observer", "collector") != observer or event.get("offset_ns") is None:
            continue
        now = event["offset_ns"]
        if type(now) is not int or now < 0 or previous is not None and now < previous:
            raise ValueError("invalid monotonic offset")
        previous = now
        kind, seq = event["kind"], event["seq"]
        if origin is None:
            if kind not in ("submit", "trigger_accepted"):
                continue
            origin = now
            sample.update(origin=kind, origin_ns=now)
            evidence[kind] = seq
            if kind == "trigger_accepted" and event.get("intended_ns") is not None:
                elapsed["schedule_lateness"] = now - event["intended_ns"]
                evidence["schedule_lateness"] = seq
        offset = now - origin

        def first(metric, at=offset, source=seq):
            if metric not in elapsed:
                elapsed[metric] = at
                evidence[metric] = source

        feedback = None
        if kind == "waiting_for_answer":
            waiting = event
            spans[seq] = {"role": "simulator", "start_ns": offset, "start": seq}
        elif kind == "submit" and waiting and event.get("card") == waiting["card"]:
            spans[waiting["seq"]].update(end_ns=offset, end=seq)
            waiting = None
        elif kind == "span_start":
            spans[seq] = {"role": event["role"], "start_ns": offset, "start": seq}
        elif kind == "span_end" and event["start"] in spans:
            spans[event["start"]].update(end_ns=offset, end=seq)
        elif kind == "wait_timeout":
            sample["timeout"] = True
        elif kind == "wait_interrupted":
            sample["censored"] = True
        elif kind == "dispatch" or (kind == "provider_first_token" and event["role"] == "main"):
            first(kind)
        elif kind == "activity_status" and (event.get("activity_kind")
                                              or event.get("text_sha256") not in (None, digest(None), digest(""))):
            first("daemon_status")
            if event.get("client_feedback") == "status":
                feedback = "status"
        elif kind in ("outcome_verified", "quiet_settled"):
            first("completion")
            sample["quiet"] = kind == "quiet_settled"
        elif kind == "drain_finished" and "completion" in elapsed:
            drain = offset - elapsed["completion"]
            if drain <= event["limit_ns"]:
                elapsed["background_drain"] = drain
                evidence["background_drain"] = seq
            else:
                sample["timeout"] = True
        elif kind == "committed":
            first("interim_commit" if event["interim"] else "terminal_commit")
            if event.get("client_feedback") in COMMIT_FEEDBACK:
                feedback = event["client_feedback"]
                if event.get("useful") is True:
                    first("useful_content")
        if feedback:
            first("first_feedback")
            first("feedback_" + feedback)
    sample["spans"] = list(spans.values())
    sample["censored"] = sample.get("censored", False) or any("end_ns" not in s for s in spans.values())
    _durations(sample["spans"], elapsed)
    return sample


def scheduled_runs(manifest):
    """Validate the timing format even when no trial has finalized."""
    if "scheduled_runs" not in manifest and "scheduled_timing_version" not in manifest:
        return None
    runs = manifest.get("scheduled_runs")
    version = manifest.get("scheduled_timing_version")
    if (manifest.get("timed") is not True or type(runs) is not int or runs < 1
            or type(version) is not int or version != SCHEDULED_TIMING_VERSION):
        raise ValueError("invalid scheduled timing format")
    return runs


def verify(trial, events, *, scheduled_runs=None):
    if digest(trial.get("timing")) != digest(measure(events, scheduled_runs=scheduled_runs)):
        raise ValueError("timing does not match the saved observations")


def summarize(trials, assessments=(), *, planned=None, scheduled_runs=None, partial=()):
    """Aggregate one arm or slice. Missing rows stay in the denominator."""
    if planned is None:
        planned = len(trials) + len(partial)
    if planned < len(trials) + len(partial):
        raise ValueError("more trials than planned")
    if scheduled_runs:
        # A trial-level error cannot identify which accepted Run timed out.
        rows = [dict(trial_id=t["trial_id"], status=t["status"], timing=sample)
                for t in trials for sample in t["timing"]["runs"]]
        runs = [sample for task in partial for sample in task["runs"]]
        summary = summarize(rows, planned=planned * scheduled_runs, partial=runs)
        # Verdicts apply to the entire trial, not to each scheduled Run.
        del summary["failures"]
        return summary
    measured = [t for t in trials if t.get("timing", {}).get("origin")]
    unfinished = [sample for sample in partial if sample.get("origin")]
    samples = [t["timing"] for t in measured] + unfinished
    metrics = {}
    for metric in METRICS:
        values = sorted(s["elapsed_ns"][metric] for s in samples if metric in s["elapsed_ns"])
        count = len(values)
        quiet = sum(1 for s in samples if metric in CLIENT and s.get("quiet") and metric not in s["elapsed_ns"])
        metrics[metric] = {"count": count, "missing": planned - count - quiet, "inapplicable": quiet,
                           "p50_ms": values[(50 * count - 1) // 100] / 1e6 if count else None,
                           "p95_ms": values[(95 * count - 1) // 100] / 1e6 if count else None}
    failed = {a["trial_id"] for a in assessments if a["verdict"] in ("fail", "violation")}
    timeouts = sum(bool(s.get("timeout")) for s in unfinished)
    interrupted = sum(1 for s in unfinished if not s.get("timeout")
                      and (s["censored"] or "completion" not in s["elapsed_ns"]))
    for trial in measured:
        sample = trial["timing"]
        if sample.get("timeout") or trial.get("error") == "TimeoutError":
            timeouts += 1
        elif sample["censored"] or (trial["status"] in ("canceled", "error") and "completion" not in sample["elapsed_ns"]):
            interrupted += 1
    return {"planned": planned, "observed": len(samples), "metrics": metrics,
            "failures": sum(t["trial_id"] in failed for t in trials),
            "timeouts": timeouts, "censored": interrupted}
