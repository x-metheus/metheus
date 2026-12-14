"""Conversation evidence for offline.session. Use one writer per Bot for send() and answer()."""

from contextlib import contextmanager
from dataclasses import dataclass
from http.client import IncompleteRead
import json
from urllib.request import Request
from uuid import uuid4

from evidence import digest


def frames(stream):
    """Read the Daemon's single-line JSON SSE frames. Transient frames have no cursor."""
    name = cursor = None
    for line in stream:
        field, _, value = line.decode().strip().partition(":")
        if field == "id":
            cursor = int(value)
        elif field == "event":
            name = value.strip()
        elif field == "data":
            yield cursor, name, json.loads(value)
            name = cursor = None


@dataclass
class Turn:
    before: dict
    submission: dict
    observed: list
    after: dict

    @property
    def commits(self):
        return [e for e in self.observed if e["kind"] == "committed"]

    @property
    def terminal(self):
        commits = self.commits
        if commits and not commits[-1]["interim"]:
            return commits[-1]

    @property
    def messages(self):
        known = {m["id"] for m in self.before["messages"]}
        return [m for m in self.after["messages"] if m["id"] not in known]

    @property
    def settled(self):
        if not self.terminal or not self.messages:
            return False
        user, *replies = self.messages
        commits = self.commits
        return (self.before["bot"] == self.after["bot"] == self.submission["bot"]
                and self._completed_work(user) and self._ordered_segments(commits)
                and replies == [dict(c["message"], work=None) for c in commits])

    def _completed_work(self, user):
        receipts = [e for e in self.observed if e["kind"] == "receipt"]
        work = [e for e in self.observed if e["kind"] == "work"]
        return (user["role"] == "user" and user["work"] == {"messageId": user["id"], "status": "completed"}
                and user["card"] == self.submission["card"]
                and (user["card"] is not None or user["text_sha256"] == self.submission["text_sha256"])
                and all(e["request_id"] == self.submission["request_id"] and e["message"]["id"] == user["id"]
                        for e in receipts)
                and all(e["message_id"] == user["id"] for e in work))

    def _ordered_segments(self, commits):
        cursors = [e["cursor"] for e in commits]
        segments = [c.get("segment") for c in commits[:-1]]
        # A retry starts a new turn under the same durable message. Keep each attempt's commits together.
        turn_id = None
        for event in self.observed:
            if event["kind"] == "retry":
                if not event["accepted"] or event["message_id"] != self.messages[0]["id"]:
                    return False
                turn_id = None
            elif event["kind"] == "committed":
                if turn_id is not None and turn_id != event["turnId"]:
                    return False
                turn_id = event["turnId"]
        return (all(c["bot"] == self.after["bot"] for c in commits)
                and None not in cursors and self.before["cursor"] < cursors[0] and cursors[-1] <= self.after["cursor"]
                and cursors == sorted(set(cursors)) and all(c["interim"] for c in commits[:-1])
                and None not in segments and segments == sorted(set(segments)))

    def pending(self, question_id):
        """Select only a committed, pending, single text question, never a staged tool result."""
        if self.settled:
            message = self.terminal["message"]
            for card in message["cards"]:
                if (card["kind"] == "question" and card["questions"] == [question_id]
                        and card["id"] in self.after["pending"]):
                    return {"messageId": message["id"], "cardId": card["id"]}


def turns(events):
    """Reconstruct complete observation windows, even when their task is unresolved."""
    before = submission = None
    for event in events:
        if event["kind"] == "snapshot" and event["phase"] == "before":
            before, submission, observed = event, None, []
        elif before and event["kind"] == "submit":
            submission = event
        elif submission and event["kind"] == "snapshot" and event["phase"] == "after":
            yield Turn(before, submission, observed, event)
            before = submission = None
        elif submission:
            observed.append(event)


class Conversation:
    """Observe one Bot. Project only allowlisted facts out of message text."""

    def __init__(self, api, base, key, bot, record, *, facts=lambda text: [], useful=lambda message: False,
                 on_approval=None):
        self.on_approval = on_approval
        self.api, self.base, self.key = api, base, key
        self.bot, self.record, self.facts = bot, record, facts
        self.path = f"/bots/{bot}"
        self.useful = useful

    def message(self, data):
        text = data["text"]
        cards = [self._card(c) for c in data.get("cards", [])]
        response = data.get("cardResponse", {})
        return {"id": data["id"], "role": data["role"], "text_sha256": digest(text),
                "facts": self.facts(text), "cards": cards, "card": response.get("card"),
                "answers": {k: digest(v.get("text")) for k, v in response.get("enteredValues", {}).items()}}

    def _card(self, card):
        facts = []
        for entry in card.get("messages", []):
            for component in entry.get("createSurface", {}).get("components", []):
                if component.get("component") == "Text" and isinstance(component.get("text"), str):
                    facts.extend(self.facts(component["text"]))
        questions = card.get("questions", [])
        text_only = [q["id"] for q in questions] if all(q["kind"] == "text" for q in questions) else []
        return {"id": card["id"], "kind": card["kind"], "questions": text_only, "facts": facts}

    def snapshot(self, phase):
        page = self.api.get_json(self.base, self.path, self.key)
        items = page["items"]
        older = page
        while older["hasEarlier"]:
            path = f"{self.path}/timeline?before={items[0]['position']}&limit=30"
            older = self.api.get_json(self.base, path, self.key)
            items = older["items"] + items
        messages = []
        for item in items:
            if item["kind"] == "message":
                work = item.get("work")
                if work:
                    work = {k: work[k] for k in ("messageId", "status")}
                messages.append(dict(self.message(item["message"]), work=work))
        pending = [s["cardId"] for item in items for s in item.get("cardStates", []) if s["outcome"] == "pending"]
        return self.record("effects", "snapshot", bot=self.bot, phase=phase, cursor=int(page["cursor"]),
                           messages=messages, pending=pending,
                           other=[item["kind"] for item in items if item["kind"] != "message"])

    @contextmanager
    def subscribe(self, after):
        """Open before dispatch. Consumers can also follow work they initiate independently."""
        req = Request(self.base + self.path + "/events", headers={
            "Authorization": f"Bearer {self.key}", "Last-Event-ID": str(after)})
        with self.api.HTTP.open(req, timeout=10) as stream:
            self.record("process", "subscribe", bot=self.bot, after=after)
            yield self._events(stream, after)

    def _events(self, stream, after):
        for cursor, name, data in frames(stream):
            if cursor is not None:
                if cursor <= after:
                    continue
                after = cursor
            if name == "scheduled_tasks":
                yield self.record("process", name, bot=self.bot, cursor=cursor)
            if not isinstance(data, dict):
                continue
            fields = {k: data[k] for k in ("turnId", "segment", "taskId", "runId", "replyEntryId", "background") if k in data}
            if name == "item" and "work" in data:
                yield self.record("process", "work", bot=self.bot, cursor=cursor,
                                  message_id=data["work"]["messageId"], status=data["work"]["status"], **fields)
            elif name == "item" and self.on_approval and "approval" in data:
                yield self.on_approval(data["approval"], cursor)
            elif name == "committed":
                message = self.message(data)
                interim = data.get("interim", False)
                if message["cards"]:
                    question = any(card["kind"] == "question" for card in message["cards"])
                    fields["client_feedback"] = "question" if question else "card"
                elif data["text"].strip():
                    fields["client_feedback"] = "interim" if interim else "terminal"
                yield self.record("reply", name, bot=self.bot, cursor=cursor, message=message,
                                  useful=self.useful(message), interim=interim, **fields)
            elif name in ("activity_status", "error", "fragment", "fragment_snapshot"):
                if name != "error" and (data.get("text") or "").strip():
                    fields["client_feedback"] = "status" if name == "activity_status" else "fragment"
                yield self.record("process", name, bot=self.bot, cursor=cursor,
                                  text_sha256=digest(data.get("text")), **fields)

    def send(self, text, *, on_replay=None, retry_failed=False):
        """With on_replay, disconnect after the first interim and call it on the repeated receipt."""
        return self._submit("messages", {"text": text}, on_replay, retry_failed)

    def answer(self, turn, question_id, text):
        card = turn.pending(question_id)
        if not card or turn.after["bot"] != self.bot:
            raise ValueError("no matching pending question")
        return self._submit("card-responses", {"card": card, "answers": [{"questionId": question_id, "text": text}]})

    def _submit(self, endpoint, body, on_replay=None, retry_failed=False):
        before = self.snapshot("before")
        request_id = str(uuid4())
        url = self.base + self.path + "/" + endpoint
        payload = dict(body, requestId=request_id)
        observed = []
        with self.subscribe(before["cursor"]) as events:
            submission = self.record("process", "submit", bot=self.bot, request_id=request_id,
                                     text_sha256=digest(body.get("text")), card=body.get("card"))
            self.record("process", "dispatch", bot=self.bot, request_id=request_id)
            with self.api.post(url, payload, self.key, timeout=10) as response:
                if endpoint == "card-responses":
                    receipt = self.record("process", "receipt", request_id=request_id,
                                          message=self.message(json.load(response)))
                    observed.append(receipt)
                stopped = self._follow(events, observed, on_replay is not None)
        if not stopped:
            # One bounded reconnect. A snapshot can establish durable effects, but it cannot
            # distinguish a lost terminal commit from an Interim Reply on its own.
            self.snapshot("gap")
            cursor = max((e["cursor"] for e in observed if e.get("cursor")), default=before["cursor"])
            if on_replay is not None and any(e.get("interim") for e in observed):
                with self.api.post(url, payload, self.key, timeout=10) as response:
                    for _, name, data in frames(response):
                        if name == "message":
                            observed.append(self.record("process", "receipt", request_id=request_id,
                                                        message=self.message(data)))
                            on_replay()
            with self.subscribe(cursor) as resumed:
                if not self._follow(resumed, observed, False):
                    self.record("process", "wait_interrupted", scope="conversation", bot=self.bot)
        if retry_failed and observed and observed[-1].get("status") == "failed":
            failed = self.snapshot("failed")
            message_id = observed[-1]["message_id"]
            with self.subscribe(failed["cursor"]) as resumed:
                retry = f"{self.base}{self.path}/work/{message_id}/retry"
                with self.api.post(retry, {}, self.key, timeout=10) as response:
                    observed.append(self.record("process", "retry", bot=self.bot, message_id=message_id,
                                                accepted=response.status == 202))
                if not self._follow(resumed, observed, False):
                    self.record("process", "wait_interrupted", scope="conversation", bot=self.bot)
        return Turn(before, submission, observed, self.snapshot("after"))

    def _follow(self, events, observed, disconnect):
        try:
            for event in events:
                observed.append(event)
                if disconnect and event.get("interim"):
                    break
                if event["kind"] == "work" and event["status"] in ("completed", "failed", "canceled"):
                    return True
        except TimeoutError:
            self.record("process", "wait_timeout", scope="conversation", bot=self.bot)
        except (IncompleteRead, ConnectionError):
            pass
        return False
