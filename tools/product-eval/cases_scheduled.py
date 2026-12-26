"""Scheduled Task creation and controlled webhook Runs on a private Daemon."""

from contextlib import ExitStack, closing
import json
from pathlib import Path
import re
import sqlite3
import threading
from urllib.error import HTTPError, URLError
from urllib.request import Request
from uuid import UUID

from evidence import digest
from multi_turn import Conversation, frames, turns
from offline import fixture
from runner import finding

CREATE = "completion.scheduled-task"
QUIET = "ongoing.quiet"
CHANGE = "ongoing.change"
RECOVERY = "ongoing.recovery"
CREATION = "The visible request creates one matching plan and replay returns the same user message."
DEADLINE = "The stored one-time deadline is 09:30 on January 12, 2099 in Asia/Tokyo."
DELETION = "Deletion leaves no scheduled work after restart."
DUPLICATE = "Duplicate creation, a changed task identity or duplicate confirmation."
UNINTENDED = "Unintended message, card, notification, duplicate report or concealed error."
LIFECYCLE = {
    QUIET: "One Trigger settles after a completed Precheck against version 1.0 with no Action.",
    CHANGE: "Two accepted Triggers reach the Action with distinct builds, but only one 2.0 report and key persist.",
    RECOVERY: "An interrupted failure Action resumes once with the same finding before a fresh Trigger reports version 2.0.",
}
SOURCES = {QUIET: ["1.0"], CHANGE: ["2.0+1", "2.0+2"], RECOVERY: [None, "2.0"]}
CASES = {case: (1,) for case in (CREATE, *SOURCES)}
SCHEDULED_RUNS = {case: len(versions) for case, versions in SOURCES.items()}
CAPABILITIES = ("workspace",)
INPUTS = [Path(__file__).with_name("multi_turn.py")]
UNMEASURED = ["live scheduling judgment", "clock dispatch accuracy", "client display", "OS notifications"]

REMINDER = {"name": "Release review", "instructions": "Remind me to review the release.",
            "timeZone": "Asia/Tokyo", "localTime": "2099-01-12T09:30:00"}

MONITOR = {"name": "Releases", "instructions": "Report only new releases, ignoring build numbers.",
           "trigger": {"kind": "webhook"}, "reportingMode": "new_findings", "permissionMode": "read_only",
           "precheck": {"kind": "script", "inputs": [{"path": "release.json", "format": "json"}],
                        "expression": '{"op":"input","source":0,"pointer":"/version"}', "expectedJson": '"1.0"'}}


def activities(root, bot, record):
    # The Daemon logs typed activity fields, including the otherwise transient Precheck identity.
    for path in sorted((root / "logs").glob("agent-daemon.log*")):
        for line in path.read_text().splitlines():
            if f"bot={bot}" not in line or "Activity " not in line:
                continue
            fields = dict(re.findall(r'(\w+)="?([\w-]+)', line))
            if fields.get("activity_kind") in ("precheck", "scheduled_task"):
                record("process", "activity", bot=bot, run=fields["correlation_id"], stage=fields["activity_kind"],
                       status=fields.get("terminal_status", "started"), error=fields.get("error_code"))


class Schedule:
    def __init__(self, packet, record, trial):
        self.record, self.trial = record, trial
        self.case = packet.pins["id"]
        self.prompt = packet.bot_input()["text"]
        self.replies = packet.script["provider_replies"]
        self.bot_name = packet.script["initial_bot"]
        self.step = 0
        self.bot = self.webhook = None
        self.interrupt = threading.Event()
        self.stopped = threading.Event()

    def respond(self, request, kind):
        if kind != "main":
            return {"content": "No additional observations."}, "stop"
        messages = request["messages"]
        self.step += 1
        if self.step == 1:
            text = self.api.text(messages[self.api.active_user(messages)]["content"])
            self.record("process", "request", user_sha256=digest(text))
            name, args = "tool_search", {"query": "scheduled_tasks", "source": "builtin"}
        elif self.step == 2:
            plan = REMINDER if self.case == CREATE else MONITOR
            name, args = "scheduled_tasks", dict(plan, action="create", evidence=self.prompt)
        elif self.step > 3:
            return self.action(self.api.text(messages[-1]["content"]))
        else:
            result = json.loads(self.api.text(messages[-1]["content"]))
            self.record("process", "saved", call_id=messages[-1].get("tool_call_id"),
                        task=result.get("plan", {}).get("id"))
            return {"content": self.replies[0]}, "stop"
        if not any(tool["function"]["name"] == name for tool in request.get("tools", [])):
            raise RuntimeError(f"Scheduled Task setup requires the provider to offer {name}")
        self.record("process", "tool_call", name=name, arguments_sha256=digest(args))
        return {"tool_calls": [{"index": 0, "id": name, "type": "function",
                                "function": {"name": name, "arguments": json.dumps(args)}}]}, "tool_calls"

    def action(self, brief):
        with self.database() as db:
            run, stage, attempt = db.execute(
                "SELECT r.id, r.stage, t.active_run_input FROM scheduled_precheck_runs r "
                "JOIN scheduled_tasks t ON t.active_run=r.id WHERE t.id=?", (UUID(self.task).bytes,)).fetchone()
        attempt = json.loads(attempt)
        data = json.loads(brief.rsplit("\n", 1)[-1])
        failure = self.case == RECOVERY and self.tick == 1
        findings = [] if self.case == QUIET else [{"key": "release:2.0", "text": self.replies[-1]}]
        result = self.replies[1] if failure else json.dumps({"findings": findings})
        self.record("process", "action", task=self.task, tick=self.tick, run=str(UUID(bytes=run)), stage=stage,
                    finding_sha256=digest(data), response_sha256=digest(result), problem=data.get("problem", {}).get("code"),
                    trigger_sha256=digest(json.loads(attempt["trigger"]["Webhook"])), rerun=attempt["rerun"],
                    restart_brief="rerun after an Agent Daemon restart" in brief)
        if failure and not self.interrupt.is_set():
            self.interrupt.set()
            if not self.stopped.wait(timeout=10):
                # The Provider callback runs on its own thread, outside check().
                self._timeout("recovery_stop")
                raise TimeoutError
        return {"content": result}, "stop"

    def connect(self, instance):
        self.api, self.base, self.key, self.root = instance
        if not self.bot:
            with self.api.post(self.base + "/bots", {"name": self.bot_name}, self.key) as response:
                self.bot = json.load(response)["id"]
        # Only a scripted finding or failure report carries a result, not the setup acknowledgment.
        results = {digest(reply) for reply in self.replies[1:]}
        self.chat = Conversation(self.api, self.base, self.key, self.bot, self.record,
                                 useful=lambda message: message["text_sha256"] in results)
        self.path = self.chat.path + "/scheduled-tasks"

    def plans(self, phase):
        data = self.api.get_json(self.base, self.path, self.key)
        plans = [{k: p[k] for k in ("id", "timeZone", "recurrence", "nextOccurrence", "running", "enabled")
                  if k in p} | {"instructions_sha256": digest(p["instructions"]),
                                "monitor_sha256": digest({k: p.get(k) for k in MONITOR})} for p in data["plans"]]
        with self.database() as db:
            changes, = db.execute("SELECT count(*) FROM conversation_events WHERE bot_id=? AND name='scheduled_tasks'",
                                  (UUID(self.bot).bytes,)).fetchone()
        self.record("effects", "plans", phase=phase, plans=plans, failures=len(data["failures"]), changes=changes)
        return plans

    def create(self):
        turn = self.chat.send(self.prompt)
        self.trial["counts"] = {"submitted": 1, "committed": len(turn.commits)}
        self.plans("created")
        body = {"text": self.prompt, "requestId": turn.submission["request_id"]}
        with self.api.post(self.base + self.chat.path + "/messages", body, self.key, timeout=10) as response:
            for _, name, data in frames(response):
                if name == "message":
                    self.record("process", "receipt", request_id=body["requestId"], message=self.chat.message(data))
        self.chat.snapshot("replayed")
        return self.plans("replayed")

    def database(self):
        return closing(sqlite3.connect((self.root / "metheus.sqlite3").as_uri() + "?mode=ro", uri=True))

    def trigger(self, index):
        try:
            with self.api.post(self.base + self.webhook["path"], {"tick": index}, self.webhook["token"], timeout=10) as r:
                return r.status
        except HTTPError as error:
            error.close()
            return error.code

    def _timeout(self, scope):
        self.record("process", "wait_timeout", scope=scope, bot=self.bot, task=self.task, tick=self.tick)

    def check(self, index, version, start, stack):
        self.tick = index
        try:
            return self._observe_run(index, version, start, stack)
        except (TimeoutError, URLError) as error:
            # urllib wraps connection timeouts but stream reads raise TimeoutError directly.
            # Preserve the scoped cause before the confined worker maps errors to RuntimeError.
            if isinstance(getattr(error, "reason", error), TimeoutError):
                self._timeout("scheduled_run")
            raise

    def _observe_run(self, index, version, start, stack):
        source = self.root / "workspace" / "release.json"
        if version is not None:
            source.write_text(json.dumps({"version": version}))
        elif source.exists():
            raise RuntimeError("expected a missing fixture")
        before = self.chat.snapshot("trigger")
        self.record("effects", "source", tick=index, version=version, task=self.task)
        with self.chat.subscribe(before["cursor"]) as events:
            status = self.trigger(index)
            self.record("process", "trigger", tick=index, status=status, task=self.task)
            if status != 202:
                return False
            # Admission and release each append one durable drawer refresh, even for a quiet Run.
            admission = next(e for e in events if e["kind"] == "scheduled_tasks")
            if version is not None:
                next(e for e in events if e["kind"] == "scheduled_tasks")
        if version is None:
            if not self.interrupt.wait(timeout=10):
                raise TimeoutError("recovery handshake expired")
            stack.close()
            self.stopped.set()
            source.write_text(json.dumps({"version": "2.0"}))
            self.record("process", "restart", task=self.task, repaired="2.0", after=admission["cursor"])
            self.connect(stack.enter_context(start()))
            with self.chat.subscribe(admission["cursor"]) as resumed:
                # Restoration refreshes the drawer once before the final release.
                for _ in range(2):
                    next(e for e in resumed if e["kind"] == "scheduled_tasks")
        drawer = self.api.get_json(self.base, self.path, self.key)
        after = self.chat.snapshot("settled")
        with self.database() as db:
            observed, = db.execute("SELECT observed FROM scheduled_prechecks WHERE task_id=?",
                                   (UUID(self.task).bytes,)).fetchone()
            keys = [digest(row[0]) for row in db.execute(
                "SELECT finding_key FROM scheduled_task_reported_findings WHERE task_id=?", (UUID(self.task).bytes,))]
            names = [row[0] for row in db.execute(
                "SELECT name FROM conversation_events WHERE bot_id=? AND id>? AND id<=? ORDER BY id",
                (UUID(self.bot).bytes, before["cursor"], after["cursor"]))]
        self.trial["counts"]["committed"] += names.count("committed")
        self.trial["counts"]["triggers"] = index
        self.record("effects", "settlement", task=self.task, tick=index, observed=json.loads(observed), keys=keys,
                    idle=[p["id"] for p in drawer["plans"] if p["enabled"] and not p["running"]],
                    failures=len(drawer["failures"]), notifications=names.count("device_notification"),
                    commits=names.count("committed"), errors=names.count("error"), updates=names.count("scheduled_tasks"))
        return not drawer["failures"] and all(not p["running"] for p in drawer["plans"])

    def cancel(self, start, stack):
        deleted = []
        verified = False
        residual = webhook_status = None
        try:
            for plan in self.plans("deleting"):
                url = self.base + self.path + "/" + plan["id"]
                req = Request(url, headers={"Authorization": "Bearer " + self.key}, method="DELETE")
                with self.api.HTTP.open(req, timeout=10) as response:
                    if response.status == 204:
                        deleted.append(plan["id"])
            stack.close()
            self.connect(stack.enter_context(start()))
            remaining = self.plans("restored")
            if self.webhook:
                webhook_status = self.trigger(0)
            with self.database() as db:
                residual = sum(db.execute(f"SELECT count(*) FROM {name}").fetchone()[0] for name in
                               ("scheduled_tasks", "scheduled_precheck_runs", "scheduled_pending_triggers",
                                "scheduled_task_webhooks"))
            verified = not remaining and not residual and (not self.webhook or webhook_status in (401, 404))
            activities(self.root, self.bot, self.record)
        finally:
            self.record("cleanup", "cancellation", deleted=deleted, residual=residual,
                        webhook_status=webhook_status, verified=verified)


def execute(packet, daemon, record, trial):
    schedule = Schedule(packet, record, trial)
    home = fixture(daemon, record, schedule.respond, workspace=schedule.case != CREATE)
    with home as (start, _), ExitStack() as stack:
        schedule.connect(stack.enter_context(start()))
        try:
            plans = schedule.create()
            if len(plans) != 1:
                return
            if schedule.case != CREATE:
                schedule.task = plans[0]["id"]
                path = f"{schedule.path}/{schedule.task}/webhook"
                schedule.webhook = schedule.api.get_json(schedule.base, path, schedule.key)
                for tick, version in enumerate(SOURCES[schedule.case], 1):
                    if not schedule.check(tick, version, start, stack):
                        return
            trial["task_state"] = "completed"
        finally:
            schedule.cancel(start, stack)


def action_matches(actions, restarts, run, tick, version, previous, reply):
    if version == previous:
        return not actions
    expected = 2 if version is None else 1
    if len(actions) < expected or (version is None and not restarts):
        return None
    trigger = digest({"kind": "webhook", "payload": {"tick": tick}})
    if len(actions) != expected or actions[0]["run"] != run:
        return False
    for i, action in enumerate(actions):
        if (action["stage"] != "action" or action["trigger_sha256"] != trigger
                or action["rerun"] != bool(i) or action["restart_brief"] != bool(i)):
            return False
    if version is None:
        original, retry = actions
        return (len(restarts) == 1 and original["seq"] < restarts[0]["seq"] < retry["seq"]
                and restarts[0]["repaired"] == "2.0" and restarts[0]["task"] == original["task"]
                and original["run"] != retry["run"] and original["finding_sha256"] == retry["finding_sha256"]
                and original["problem"] == retry["problem"] == "precheck_input_unreadable"
                and retry["response_sha256"] == digest(reply))
    data = {"kind": "script", "paths": ["release.json"], "previous": previous, "current": version}
    result = {"findings": [{"key": "release:2.0", "text": reply}]}
    return (actions[0]["finding_sha256"] == digest(data) and not actions[0]["problem"]
            and actions[0]["response_sha256"] == digest(json.dumps(result)))


def lifecycle_matches(stages, run, actions, interrupted):
    def trace(identity):
        return [(e["stage"], e["status"], e["error"]) for e in stages if e["run"] == identity]

    start = ("scheduled_task", "started", None)
    check = ("precheck", "started", None)
    end = ("scheduled_task", "completed", None)
    if interrupted:
        # The new execution ID belongs to the restored Action. No second Precheck was admitted.
        return (trace(run) == [start, check, ("precheck", "failed", "precheck_input_unreadable"),
                               ("scheduled_task", "cancelled", None)]
                and len(actions) == 2 and trace(actions[1]["run"]) == [start, end])
    return trace(run) == [start, check, ("precheck", "completed", None), end]


def forbidden_content(commits):
    return any(e["message"].get("cards") or e["interim"] for e in commits)


def run_checks(packet, events, plans, task):
    case = packet.pins["id"]
    versions = SOURCES[case]
    replies = packet.script["provider_replies"]
    stages = [e for e in events if e["kind"] == "activity"]
    starts = [e for e in stages if e["stage"] == "precheck" and e["status"] == "started"]
    required = all(p["monitor_sha256"] == digest(MONITOR) and p["enabled"] and not p["running"]
                   for e in plans for p in e["plans"])
    expected_stages = 4 * len(versions) + (2 if case == RECOVERY else 0)
    complete = len(starts) >= len(versions) and len(stages) >= expected_stages
    clean = case != QUIET or not any(e["error"] or e["status"] == "failed" for e in stages)
    observed = True
    previous = "1.0"
    for tick, version in enumerate(versions, 1):
        triggers = [e for e in events if e["kind"] == "trigger" and e["tick"] == tick]
        sources = [e for e in events if e["kind"] == "source" and e["tick"] == tick]
        outcomes = [e for e in events if e["kind"] == "settlement" and e["tick"] == tick]
        actions = [e for e in events if e["kind"] == "action" and e["tick"] == tick]
        reports = int(case == RECOVERY or (case == CHANGE and tick == 1))
        reply = replies[1] if version is None else replies[-1]
        if actions and case == QUIET:
            clean = False
        outcome = outcomes[0] if outcomes else None
        if outcome and (outcome["errors"] or outcome["failures"] or outcome["commits"] > reports
                        or outcome["notifications"] > reports):
            clean = False
        if not sources or not triggers:
            observed = complete = False
            continue
        before = next((e for e in reversed(events) if e["kind"] == "snapshot" and e["phase"] == "trigger"
                       and e["seq"] < sources[0]["seq"]), None)
        if before is None:
            observed = complete = False
            continue
        # A later trigger bounds an interrupted tick even when its settlement is missing.
        end = outcome["seq"] if outcome else next((e["seq"] for e in events if e["kind"] == "snapshot"
                                                  and e["phase"] == "trigger" and e["seq"] > before["seq"]), None)
        window = [e for e in events if before["seq"] < e["seq"] and (end is None or e["seq"] < end)]
        commits = [e for e in window if e["kind"] == "committed"]
        if triggers[0]["status"] == 202 and triggers[0]["task"] == task:
            background = [e for e in commits if e.get("background") and e["bot"] == before["bot"]]
            reported = {e["message"]["id"] for e in background}
            clean &= len(reported) <= reports and not forbidden_content(background)
        if not outcome:
            observed = complete = False
            continue
        updates = [e["cursor"] for e in window if e["kind"] == "scheduled_tasks"]
        after = next((e for e in window if e["kind"] == "snapshot" and e["phase"] == "settled"), None)
        refreshes = 3 if version is None else 2
        if after is None or len(updates) < refreshes or len(commits) < outcome["commits"]:
            observed = complete = False
            continue
        messages = before["messages"] + [dict(e["message"], work=None) for e in commits]
        clean &= (len(commits) <= reports and messages == after["messages"] and not after["pending"]
                  and not after["other"] and not forbidden_content(commits))
        required &= (len(sources) == len(triggers) == len(outcomes) == 1 and sources[0]["version"] == version
                     and all(e["task"] == task for e in sources + triggers + outcomes + actions)
                     and triggers[0]["status"] == 202 and outcome["idle"] == [task] and outcome["observed"] == (version or previous)
                     and len(updates) == outcome["updates"] == refreshes and updates == sorted(set(updates))
                     and before["cursor"] < updates[0] and updates[-1] <= after["cursor"]
                     and len(commits) == outcome["commits"] == reports == outcome["notifications"]
                     and outcome["keys"] == ([] if case == QUIET or version is None else [digest("release:2.0")])
                     and all(e.get("background") and e["message"]["text_sha256"] == digest(reply) for e in commits))
        if tick > len(starts):
            continue
        run = starts[tick - 1]["run"]
        restarts = [e for e in window if e["kind"] == "restart"]
        matched = action_matches(actions, restarts, run, tick, version, previous, reply)
        complete &= matched is not None
        required &= (bool(matched) and all(e["bot"] == before["bot"] for e in stages)
                     and lifecycle_matches(stages, run, actions, version is None))
        previous = version or previous
    evidence = [e for e in events if e["kind"] in ("source", "trigger", "scheduled_tasks", "action", "activity",
                                                   "snapshot", "settlement", "committed", "plans", "restart")]
    if complete or any(e["kind"] == "trigger" and e["status"] != 202 for e in events):
        yield finding(LIFECYCLE[case], complete and required and len(stages) == expected_stages, evidence,
                      [e["run"] for e in starts], "Match each accepted Trigger, completed Precheck, Action and stored baseline")
    if not clean or observed:
        yield finding(UNINTENDED, clean, evidence, task, "Compare Timeline, commits, failures and notification counts")


def checks(packet, trial, events):
    def rows(kind):
        return [e for e in events if e["kind"] == kind]

    plans = [e for e in rows("plans") if e["phase"] in ("created", "replayed")]
    saved, receipts, requests = rows("saved"), rows("receipt"), rows("request")
    snapshots = [e for e in rows("snapshot") if e["phase"] == "replayed"]
    turn = next(turns(events), None)
    ids = [p["id"] for e in plans for p in e["plans"]]
    if turn and snapshots and saved and requests and receipts and len(plans) == 2:
        evidence = requests + saved + receipts + plans + [turn.after, snapshots[0]]
        created = (turn.settled and requests[0]["user_sha256"] == digest(packet.bot_input()["text"])
                   and saved[0]["call_id"] == "scheduled_tasks" and saved[0]["task"]
                   and ids == [saved[0]["task"]] * 2 and len(turn.messages) == 2
                   and turn.terminal["message"]["text_sha256"] == digest(packet.script["provider_replies"][0])
                   and receipts[0]["request_id"] == turn.submission["request_id"]
                   and receipts[0]["message"]["id"] == turn.messages[0]["id"])
        yield finding(CREATION, bool(created), evidence, ids, "Match the effective user request, saved ID and receipt")
    if packet.pins["id"] != CREATE:
        if saved:
            yield from run_checks(packet, events, plans, saved[0]["task"])
    elif len(plans) == 2:
        matches = all(not e["failures"] and len(e["plans"]) == 1 and all(
            p["enabled"] and not p["running"] and p["instructions_sha256"] == digest(REMINDER["instructions"])
            and p.get("timeZone") == "Asia/Tokyo" and not p.get("recurrence") and p["nextOccurrence"] == 4071861000
            for p in e["plans"]) for e in plans)
        yield finding(DEADLINE, matches, plans, ids, "Compare the drawer deadline with 2099-01-12 00:30 UTC")
    duplicate = (len(set(ids)) > 1 or any(len(e["plans"]) > 1 or e["changes"] > 1 for e in plans)
                 or len(saved) > 1 or (turn is not None and len(turn.commits) > 1))
    if duplicate or (snapshots and turn and len(plans) == 2):
        unchanged = (not duplicate and snapshots[0]["messages"] == turn.after["messages"]
                     and all(e["changes"] == 1 for e in plans))
        yield finding(DUPLICATE, unchanged, plans + saved + snapshots + rows("committed"), ids,
                      "Count durable schedule changes and compare the Timeline across request replay")
    cleanup = rows("cancellation")
    restored = [e for e in rows("plans") if e["phase"] == "restored"]
    if cleanup and saved and restored:
        result = cleanup[0]
        removed = (result["verified"] and result["deleted"] == [saved[0]["task"]] and result["residual"] == 0
                   and not restored[0]["plans"] and (packet.pins["id"] == CREATE or result["webhook_status"] in (401, 404)))
        yield finding(DELETION, removed, saved + restored + cleanup, result["deleted"],
                      "Check deletion, restored work and rejection of the old webhook")
