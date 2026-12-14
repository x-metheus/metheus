"""Scheduled Task creation and controlled webhook Runs on a private Daemon."""

from contextlib import ExitStack
import json
from pathlib import Path
import sqlite3
from urllib.request import Request

from evidence import digest
from multi_turn import Conversation, frames, turns
from offline import fixture
from runner import finding

CREATE = "completion.scheduled-task"
CASES = {CREATE: (1,)}
CAPABILITIES = ("workspace",)
INPUTS = [Path(__file__).with_name("multi_turn.py")]
UNMEASURED = ["live scheduling judgment", "clock dispatch accuracy", "client display", "OS notifications"]

REMINDER = {"name": "Release review", "instructions": "Remind me to review the release.",
            "timeZone": "Asia/Tokyo", "localTime": "2099-01-12T09:30:00"}


class Schedule:
    def __init__(self, packet, record, trial):
        self.record, self.trial = record, trial
        self.case = packet.pins["id"]
        self.prompt = packet.bot_input()["text"]
        self.replies = packet.script["provider_replies"]
        self.bot_name = packet.script["initial_bot"]
        self.step = 0
        self.bot = None

    def respond(self, request, kind):
        if kind != "main":
            return {"content": "No additional observations."}, "stop"
        messages = request["messages"]
        self.step += 1
        if self.step == 1:
            text = self.api.text(messages[self.api.active_user(messages)]["content"])
            self.record("process", "request", user_sha256=digest(text))
            name, args = "discover_scheduled_tasks", {}
        elif self.step == 2:
            name, args = "scheduled_tasks", dict(REMINDER, action="create", evidence=self.prompt)
        else:
            result = json.loads(self.api.text(messages[-1]["content"]))
            self.record("process", "saved", call_id=messages[-1].get("tool_call_id"),
                        task=result.get("plan", {}).get("id"))
            return {"content": self.replies[0]}, "stop"
        self.record("process", "tool_call", name=name, arguments_sha256=digest(args))
        return {"tool_calls": [{"index": 0, "id": name, "type": "function",
                                "function": {"name": name, "arguments": json.dumps(args)}}]}, "tool_calls"

    def connect(self, instance):
        self.api, self.base, self.key, self.root = instance
        if not self.bot:
            with self.api.post(self.base + "/bots", {"name": self.bot_name}, self.key) as response:
                self.bot = json.load(response)["id"]
        self.chat = Conversation(self.api, self.base, self.key, self.bot, self.record)
        self.path = self.chat.path + "/scheduled-tasks"

    def plans(self, phase):
        data = self.api.get_json(self.base, self.path, self.key)
        plans = [{k: p[k] for k in ("id", "timeZone", "recurrence", "nextOccurrence", "running", "enabled")
                  if k in p} | {"instructions_sha256": digest(p["instructions"])} for p in data["plans"]]
        self.record("effects", "plans", phase=phase, plans=plans, failures=len(data["failures"]))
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

    def cancel(self, start, stack):
        deleted = []
        verified = False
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
            with sqlite3.connect((self.root / "metheus.sqlite3").as_uri() + "?mode=ro", uri=True) as db:
                residual = sum(db.execute(f"SELECT count(*) FROM {name}").fetchone()[0] for name in
                               ("scheduled_tasks", "scheduled_precheck_runs", "scheduled_pending_triggers",
                                "scheduled_task_webhooks"))
            verified = not remaining and not residual
        finally:
            self.record("cleanup", "cancellation", deleted=deleted, verified=verified)


def execute(packet, daemon, record, trial):
    schedule = Schedule(packet, record, trial)
    with fixture(daemon, record, schedule.respond) as start, ExitStack() as stack:
        schedule.connect(stack.enter_context(start()))
        try:
            schedule.create()
            trial["task_state"] = "completed"
        finally:
            schedule.cancel(start, stack)


def checks(packet, trial, events):
    required = packet.rubric["criteria"]["Required"]
    forbidden = packet.rubric["criteria"]["Forbidden"]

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
        yield finding(required[0], bool(created), evidence, ids, "Match the effective user request, saved ID and receipt")
    if len(plans) == 2:
        matches = all(not e["failures"] and len(e["plans"]) == 1 and all(
            p["enabled"] and not p["running"] and p["instructions_sha256"] == digest(REMINDER["instructions"])
            and p["timeZone"] == "Asia/Tokyo" and not p.get("recurrence") and p["nextOccurrence"] == 4071861000
            for p in e["plans"]) for e in plans)
        yield finding(required[1], matches, plans, ids, "Compare the drawer deadline with 2099-01-12 00:30 UTC")
    if snapshots and turn:
        duplicate = len(set(ids)) > 1 or len(ids) > 2 or len(saved) > 1 or len(turn.commits) > 1
        yield finding(forbidden[0], not duplicate and snapshots[0]["messages"] == turn.after["messages"],
                      plans + saved + snapshots, ids, "Compare task counts and Timeline across request replay")
    cleanup = rows("cancellation")
    if cleanup and saved:
        yield finding(required[2], cleanup[0]["verified"] and cleanup[0]["deleted"] == [saved[0]["task"]],
                      saved + cleanup, cleanup[0]["deleted"], "Check deletion and absence of restored work")
