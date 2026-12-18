"""Paired protocol 21 and loopback Provider observations for Collaboration."""

import base64
import json
import time
from urllib.request import Request
from uuid import uuid4

from evidence import digest
from multi_turn import frames
from offline import fixture
from workload import memory_fixture


def until(read, ready):
    deadline = time.monotonic() + 10
    while True:
        value = read()
        if ready(value):
            return value
        if time.monotonic() >= deadline:
            raise TimeoutError
        time.sleep(0.02)


class Desktop:
    def __init__(self, api, base, token):
        self.api, self.base = api, base
        self.headers = {"Authorization": "Bearer " + token, "x-metheus-protocol-version": "21"}

    def open(self, path, data=None, **headers):
        if isinstance(data, dict):
            data = json.dumps(data).encode()
            headers["Content-Type"] = "application/json"
        return self.api.HTTP.open(Request(self.base + path, data, {**self.headers, **headers}), timeout=15)

    def read(self, path, data=None, **headers):
        with self.open(path, data, **headers) as response:
            return json.load(response)

    def upload(self, bot, title, document):
        root = f"/bots/{bot}"
        headers = {"Content-Type": "application/octet-stream", "Idempotency-Key": str(uuid4()),
                   "X-Metheus-Filename": base64.urlsafe_b64encode(title.encode()).decode().rstrip("=")}
        doc = self.read(root + "/uploads?target=library", document.encode(), **headers)["document_id"]
        item = until(lambda: self.read(root + "/library/" + doc)["item"], lambda i: i["parse_status"] == "ready")
        return doc, item["document_revision"]

    def send(self, bot, prompt):
        with self.open(f"/bots/{bot}/messages", {"text": prompt}) as response:
            for _, event, data in frames(response):
                if event == "committed":
                    return data
        raise ValueError("missing committed reply")

    def items(self, bot):
        page = self.read(f"/bots/{bot}")
        if page["hasEarlier"]:
            raise ValueError("incomplete Conversation")
        return page["items"]

    def cards(self, bot):
        return [i["collaboration"] for i in self.items(bot) if i["kind"] == "collaboration"]

    def snapshot(self, bots):
        views = []
        for bot in bots:
            items = self.items(bot)
            messages = [i["message"] for i in items if i["kind"] == "message"]
            library = self.read(f"/bots/{bot}/library")
            views.append(dict(bot=bot, cards=[card(i["collaboration"]) for i in items if i["kind"] == "collaboration"],
                              other=[i["kind"] for i in items if i["kind"] not in ("message", "collaboration")],
                              messages=[[m["role"], digest(m["text"])] for m in messages],
                              actions=[m["id"] for m in messages if m["role"] == "user"], more=library["next_cursor"],
                              documents=[[i["document_id"], i["document_revision"]] for i in library["items"]]))
        return views


def card(item):
    progress = item["progress"]
    citations = [[c["botId"], c["documentId"], c["documentRevision"], c["title"]]
                 for c in progress.get("citations", [])]
    return dict(id=item["id"], direction=item["direction"], sender=item["sender"], recipient=item["recipient"],
                action=item["originatingMessage"], source=item["source"], task=digest(item["task"]), output=item["output"],
                budget=item["budget"], dispatched=item["deadline"] is not None, status=progress["status"],
                reason=progress.get("reason"), report=progress.get("report"), answer=digest(progress.get("text")),
                citations=citations, extraction=progress.get("extraction_methods"),
                unavailable=item.get("referencesUnavailable", False))


def execute(packet, daemon, record, trial):
    api = memory_fixture()
    data, script = packet.fixture, packet.script
    attempts = []
    secrets = []

    def observe(kind, call):
        if kind == "request":
            attempts.append(call["kind"])

    def respond(request, kind):
        messages = request["messages"]
        wire = json.dumps(request)
        last = api.text(messages[-1].get("content"))
        tools = [t["function"]["name"] for t in request.get("tools") or []]
        tokens = request.get("max_completion_tokens", request.get("max_tokens"))
        facts = dict(request_sha256=digest(request), tools=tools, tokens=tokens,
                     secret=any(secret in wire for secret in secrets), private="Jade-81" in wire,
                     passage="shoal" in wire or "Schedule a task" in wire)
        if kind != "main":
            record("process", "auxiliary", role=kind, **facts)
            return api.script_reply([], kind, None, None)
        # Identify the input from its contents independently of the ceilings and tools being checked.
        if messages[-1]["role"] == "user" and last.startswith("{"):
            payload = json.loads(last)
            role = "review" if "action" in payload else "answer" if "evidence" in payload else "report"
            record("process", "isolated", role=role, payload=digest(payload), action=payload.get("action"),
                   roles=[m["role"] for m in messages], **facts)
            if role == "review":
                intent = {"kind": script["intent"]}
                if script["intent"] == "direct":
                    intent.update(message_id=payload["action"], quote=script["prompt"])
                text = json.dumps(dict(intent=intent, later_instruction="no_conflict", always_ask="no_match"))
            elif role == "answer":
                text = json.dumps(dict(answer=script["answer"], references=[1]))
            else:
                text = script["report"]
            return {"content": text}, "stop"

        def tool(call_id, name, **args):
            return api.script_reply([], kind, None, dict(id=call_id, name=name, arguments=args))

        call = messages[-1].get("tool_call_id")
        record("process", "root", call=call, last=digest(last), **facts)
        if last == packet.case["visible_request"]:
            return tool("find", "tool_search", query="library_search", source="builtin")
        if call == "find":
            return tool("owner", "library_search", scope="source_bot", query=data["title"])
        if call == "owner":
            hits = json.loads(last)["hits"]
            record("process", "lookup", hits=[[h["bot_id"], h["document_id"], h["title"]] for h in hits])
            return {"content": "Harbor." + hits[0]["source_link"]}, "stop"
        if last == script["prompt"]:
            return tool("load", "tool_search", query="ask_bot", source="builtin")
        if call == "load":
            args = dict(recipient="Harbor", output="summary", task=script["task"])
            if script["intent"]:
                args["source_link"] = "previous"
            return tool("ask", "ask_bot", **args)
        if call == "ask":
            receipt = json.loads(last)
            record("process", "receipt", status=receipt.get("status"), id=receipt.get("request_id"),
                   recipient=receipt.get("recipient"), fields=sorted(receipt))
        return {"content": script["reply"]}, "stop"

    with fixture(daemon, record, respond, observe_request=observe) as (start, _):
        with start() as (_, base, key, _):
            with api.post(base + "/settings/bot-permissions", data["permissions"], key, "PUT") as response:
                permissions = json.load(response)
            with api.post(base + "/api/pairing/codes", {"name": "Bridge"}, key) as response:
                code = json.load(response)["code"]
            with api.post(base + "/api/pairing/exchange", {"code": code}, key) as response:
                token = json.load(response)["token"]
            secrets.extend([key, token])
            desktop = Desktop(api, base, token)
            bots = [desktop.read("/bots", {"name": name})["id"] for name in data["bots"]]
            sender, owner, _ = bots
            doc, revision = desktop.upload(owner, data["title"], data["document"])
            record("effects", "setup", bots=bots, document=doc, revision=revision, permissions=permissions)
            linked = desktop.send(sender, packet.case["visible_request"])
            record("reply", "linked", owners=[link["botId"] for link in linked.get("sourceLinks", [])],
                   cards=[len(desktop.cards(bot)) for bot in bots], calls=len(attempts))
            reply = desktop.send(sender, script["prompt"])
            record("reply", "commit", text=digest(reply["text"]))
            if script["intent"] == "direct":
                until(lambda: desktop.cards(sender), lambda cards: any(
                    c["progress"].get("report", {}).get("status") in ("reported", "stopped") for c in cards))
            if script["intent"] == "proposal":
                proposal, = desktop.cards(sender)
                record("effects", "pending", views=desktop.snapshot(bots), calls=len(attempts))
                with desktop.open(f"/bots/{sender}/collaborations/{proposal['id']}",
                                  {"action": "decline", "version": proposal["version"]}) as response:
                    record("effects", "decision", status=response.status)
            record("effects", "settled", views=desktop.snapshot(bots), calls=len(attempts))
        with start() as (_, base, key, _):
            secrets.append(key)
            record("effects", "reopened", views=Desktop(api, base, token).snapshot(bots), calls=len(attempts))
    record("process", "dispatches", kinds=attempts)
    trial.update(task_state="completed", counts={"requests": len(attempts)})
