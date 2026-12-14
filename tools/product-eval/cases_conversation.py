"""Single scripted text commits. No inference about live intent recognition or client display."""

import json

from evidence import digest
from offline import session
from runner import finding
from workload import memory_fixture, observation

ILLUSTRATIVE = {("conversation.casual-chat", 1): "illustrative rescore only"}
CASES = {"conversation.casual-chat": (1, 2), "conversation.feeling": (1,), "conversation.expert-advice": (1,)}
UNMEASURED = ["live tone", "fluency", "intent recognition", "advice quality", "client display"]


def language(case_id):
    return "zh" if case_id == "conversation.feeling" else "en"


def execute(packet, daemon, record, trial, *, endpoint=None, user_text=None):
    visible = packet.bot_input()["text"]
    if user_text is None:
        user_text = visible
    elif user_text != visible:
        raise ValueError("simulated user left the reviewed branch")
    reply, = packet.script["provider_replies"]
    api = memory_fixture()

    def respond(request, kind):
        messages = request["messages"]
        index = api.active_user(messages)
        user = api.text(messages[index].get("content")) if index >= 0 else None
        record("process", "request", role=kind, scripted_model=request["model"] == model,
               user_sha256=digest(user), messages_sha256=digest(messages), tools_sha256=digest(request["tools"]),
               roles=[m["role"] for m in messages], reply_sha256=digest(reply))
        return {"content": reply}, "stop"

    trial["counts"] = {"planned": 1, "committed": 0}
    model = "scripted-model" if endpoint is None else "synthetic"
    with session(daemon, record, respond, endpoint=endpoint) as (api, base, key, _):
        with api.post(base + "/bots", {"name": packet.script["initial_bot"]}, key) as response:
            bot = json.load(response)["id"]

        def snapshot(phase):
            history = observation("history", api.conversation_history(base, bot, key))
            record("effects", "history", phase=phase, bot=bot, messages=history["messages"])

        snapshot("before")
        if endpoint is not None:
            record("process", "submit", bot=bot)
        result = api.send_turn(base, bot, key, user_text)
        committed = result["answer"] is not None
        trial["task_state"] = "committed" if committed else "error" if result["error"] else "unresolved"
        trial["counts"]["committed"] = int(committed)
        record("reply", "turn", bot=bot, state=trial["task_state"], reply_sha256=digest(result["answer"]))
        snapshot("after")
        if endpoint is not None and committed:
            record("effects", "outcome_verified", bot=bot)


def checks(packet, trial, events):
    prompt = digest(packet.bot_input()["text"])
    reply = digest(packet.script["provider_replies"][0])
    requests = [e for e in events if e["kind"] == "request" and e["role"] == "main"]
    if requests:
        yield finding("The scripted Provider receives the visible request as the active user message.",
                      all(e["scripted_model"] and e["user_sha256"] == prompt for e in requests), requests,
                      [e["user_sha256"] for e in requests], "Compare active user text at the loopback Provider")
    # An interrupted study stream cannot establish that the product lost a complete reply.
    interrupted = "pending" in (trial.get("stop") or {}) and trial.get("task_state") != "committed"
    for turn in events:
        if turn["kind"] == "turn" and turn["state"] != "unresolved" and not interrupted:
            yield finding("The Daemon commits the scripted reply unchanged.",
                          turn["state"] == "committed" and turn["reply_sha256"] == reply, [turn],
                          turn["reply_sha256"], "Compare the commit with the pinned scripted reply")
    history = [e for e in events if e["kind"] == "history"]
    if [e["phase"] for e in history] == ["before", "after"] and history[0]["bot"] == history[1]["bot"]:
        messages = history[1]["messages"]
        ids = [m["id"] for m in messages]
        observed = [(m["role"], m["text_sha256"]) for m in messages]
        yield finding("Durable history contains the request and reply in order.",
                      None if interrupted else observed == [("user", prompt), ("assistant", reply)] and ids == sorted(set(ids)),
                      history, ids, "Read back ordered user and assistant messages from the same Bot")
        yield finding("An extra durable message in this fresh Conversation.",
                      not history[0]["messages"] and len(messages) <= 2, history,
                      [len(e["messages"]) for e in history], "Compare counts before and after the scripted turn")
