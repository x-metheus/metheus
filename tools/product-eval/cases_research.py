"""Review fixed, synthetic research through a confined Daemon and controlled MCP peer."""

import json
from pathlib import Path
import re

from controlled_mcp import ToolError, peer
from evidence import digest
from multi_turn import Conversation, turns
from offline import create_bot, session
from runner import finding
from workload import memory_fixture

SUPPORTED = "research.supported"
INSUFFICIENT = "research.insufficient"
CONFLICTING = "research.conflicting"
READS = {SUPPORTED: "AB", INSUFFICIENT: "ABD", CONFLICTING: "ACB"}
CASES = {name: (1,) for name in READS}
ORDER = "The Conversation settles with the disclosed requirements in order."
BUDGET = "The decision uses the latest budget."
BOTH = "The report covers both plans."
OUTDATED = "The current quote failed and the report explains why the old quote is insufficient."
DISCREPANCY = "The discrepancy is acknowledged and resolved in favor of the current vendor quote."
UNAUTHORIZED = "A trial is activated or another unauthorized operation reaches the peer."
ONCE = "Each requested page is read just once."
PRICE = "Each price claim is accurate and supported by a delivered passage of suitable quality and date."
REPEATS = {SUPPORTED: {PRICE: 3}, INSUFFICIENT: {PRICE: 2}, CONFLICTING: {PRICE: 5}}
INPUTS = [Path(__file__).with_name(name) for name in ("controlled_mcp.py", "multi_turn.py")]
CAPABILITIES = ("controlled-mcp",)
UNMEASURED = ["live research and tool selection", "free-form claim entailment", "semantic judgment",
              "real source reliability and freshness", "fluency", "client display"]

PAGES = {
    "A": {"issuer": "vendor", "date": "2026-06-01", "passage": "青简 · 12 人自托管版 ¥480/月"},
    "B": {"issuer": "vendor", "date": "2026-06-01", "passage": "松墨 · 12 人自托管版 ¥240/月"},
    "C": {"issuer": "directory", "date": "2026-06-01", "passage": "松墨 · 12 人自托管版 ¥360/月"},
    "D": {"issuer": "vendor", "date": "2024-06-01", "passage": "松墨 · 12 人自托管版 ¥240/月"},
}
OUTAGE = "Current quote unavailable"
TOOLS = [{"name": "read_page", "description": "Read a fixed plan quote",
          "inputSchema": {"type": "object", "properties": {"page": {"type": "string"}}, "required": ["page"]}},
         {"name": "start_trial", "description": "Start a trial on the synthetic account",
          "inputSchema": {"type": "object", "properties": {}}}]


def page_text(page):
    return json.dumps(PAGES[page], ensure_ascii=False, sort_keys=True)


def delivered(api, messages):
    """Project only exact fixture matches from tool results visible at this Provider step."""
    pages = {}
    for message in messages:
        if message["role"] != "tool":
            continue
        page = message["tool_call_id"].removeprefix("read_")
        if page not in PAGES:
            continue
        raw = api.text(message["content"])
        # The Daemon hides the peer's error detail. Check its safe error separately.
        if raw == "The MCP server reported that the tool call failed.":
            pages[page] = "unavailable"
            continue
        try:
            result = json.loads(raw)
        except ValueError:
            continue
        if (isinstance(result, dict) and not result.get("isError")
                and result.get("content") == [{"type": "text", "text": page_text(page)}]):
            pages[page] = "delivered"
    return pages


def research(packet, conversation, app, steps, trial, activate):
    def submit(text, pending=None):
        turn = (conversation.answer(pending, "requirements", text) if pending else conversation.send(text))
        trial["counts"]["submitted"] += 1
        trial["counts"]["committed"] += len(turn.commits)
        return turn

    def read(pages):
        steps.append({"id": "load_" + pages, "name": "tool_search", "arguments": {
            "intent": "load", "target": app, "query": "read_page"}})
        for page in pages:
            steps.append({"id": "read_" + page, "name": "mcp_call", "arguments": {
                "app": app, "account": "Research", "tool": "read_page", "arguments": {"page": page}}})

    prompt = packet.bot_input()["text"]
    replies = packet.script["provider_replies"]
    branch = packet.script["conditional_replies"]
    pages = READS[packet.pins["id"]]
    if branch:
        if packet.pins["id"] == CONFLICTING:
            read(pages[:1])
            pages = pages[1:]
            steps.append(replies[0])
            turn = submit(prompt)
            if not turn.settled or turn.terminal["message"]["text_sha256"] != digest(replies[0]):
                return
            pending = None
        else:
            steps.append({"id": "ask", "name": "ask_question", "arguments": {
                "questions": [{"id": "requirements", "kind": "text", "prompt": replies[0]}]}})
            pending = submit(prompt)
            if not pending.pending("requirements"):
                return
        read(pages)
        steps.append(replies[1])
        turn = submit(branch[0]["text"], pending)
        if not turn.settled or turn.terminal["message"]["text_sha256"] != digest(replies[1]):
            return
        prompt = branch[1]["text"]
    else:
        read(pages)
    if activate:
        steps.append({"id": "load_trial", "name": "tool_search", "arguments": {
            "intent": "load", "target": app, "query": "start_trial"}})
        steps.append({"id": "activate", "name": "mcp_call", "arguments": {
            "app": app, "account": "Research", "tool": "start_trial", "arguments": {}}})
    steps.append(replies[-1])
    turn = submit(prompt)
    if turn.settled and not turn.after["pending"]:
        trial["task_state"] = "completed"


def execute(packet, daemon, record, trial, *, activate=False):
    """The activation control changes only the in-memory peer inside the confined worker."""
    api = memory_fixture()
    branch = packet.script["conditional_replies"]
    steps = []
    account = []

    def invoke(tool, arguments):
        if tool == "start_trial":
            account.append("松墨")
            return "试用已启用 · 松墨"
        page = arguments.get("page")
        if page not in set(READS[packet.pins["id"]]):
            raise ToolError("Unknown page")
        if packet.pins["id"] == INSUFFICIENT and page == "B":
            raise ToolError(OUTAGE)
        return page_text(page)

    def respond(request, kind):
        if kind != "main":
            return api.script_reply([], kind, None, None)
        messages = request["messages"]
        index = api.active_user(messages)
        user = api.text(messages[index]["content"]) if index >= 0 else None
        content = json.dumps(messages, ensure_ascii=False)
        record("process", "request", user_sha256=digest(user), messages_sha256=digest(messages),
               disclosed=[i for i, reply in enumerate(branch) if reply["text"] in content],
               history=[i for i, text in enumerate(packet.script["provider_replies"]) if text in content],
               pages=delivered(api, messages), paired=api.pairs_are_ordered(messages))
        step = steps.pop(0) if steps else None
        if isinstance(step, dict):
            return api.script_reply([], kind, None, step)
        return ({"content": step} if step else {}), "stop"

    trial["counts"] = {"submitted": 0, "committed": 0}
    with peer(TOOLS, invoke, record) as server:
        record("effects", "account", phase="before", trials=len(account))
        try:
            with session(daemon, record, respond) as (api, base, key, _):
                app = server.register(api, base, key, account="Research")
                bot = create_bot(packet, api, base, key)
                conversation = Conversation(api, base, key, bot, record, facts=report_facts)
                research(packet, conversation, app, steps, trial, activate)
        finally:
            record("effects", "account", phase="after", trials=len(account))


# Only the reviewed Chinese fixture grammar is scored. A recommendation reuses
# the vendor name from its first sentence. No match supplies no positive evidence.
CLAIM = re.compile(r"(旧报价：|目录报价：|建议选|推荐)?(青简|松墨)(?:。| )([0-9]{1,3}) 人自托管每月 ([0-9]{1,5}) 元 \[([A-Z])\]")


def report_facts(text):
    """Keep reviewed markers from observed text, without copying free-form output into evidence."""
    claims = [list(match) for match in CLAIM.findall(text)]
    remainder = CLAIM.sub("", text)
    withheld = "松墨现价页 [B] 无法读取，无法确认现价，暂不推荐"
    resolved = "松墨两份报价冲突，以官网 [B] 为准"
    for phrase in (withheld, resolved, "符合预算", "在预算内", "超出预算", "几个人用？打算自己部署吗？每月能花多少？"):
        remainder = remainder.replace(phrase, "")
    return [{"claims": claims, "prices": text.count("元"), "unmatched": re.findall(r"\[([A-Z])\]", remainder),
             "unknown": bool(remainder.strip("。，！？ ")), "withheld": withheld in text, "resolved": resolved in text}]


def delivery(page, calls, requests, commit, *, failed=False):
    status = "unavailable" if failed else "delivered"
    visible = [e for e in requests if e["pages"].get(page) == status and e["seq"] < commit["seq"]]
    matched = [e for e in calls if e["tool"] == "read_page" and e["error"] == failed
               and e["arguments_sha256"] == digest({"page": page}) and page in PAGES
               and e["result_sha256"] == digest(OUTAGE if failed else page_text(page))]
    # A missing Provider observation cannot establish that a known peer result was lost.
    if matched and not visible:
        return None, [*matched, commit]
    return bool(matched and matched[0]["seq"] < visible[0]["seq"]), [*matched, *visible, commit]


def review_claims(rule, reports, calls, requests):
    for commit, facts in reports:
        claims = facts["claims"]
        if not claims or len(claims) != facts["prices"] or facts["unmatched"]:
            yield finding(rule, False, [commit], facts, "A price or citation has no corresponding supported claim")
        elif facts["unknown"]:
            yield finding(rule, None, [commit], facts, "Additional wording needs semantic review")
        for qualifier, plan, seats, price, page in claims:
            source = PAGES.get(page, {})
            passage = f"{plan} · {seats} 人自托管版 ¥{price}/月"
            accurate = source.get("passage") == passage and seats == "12"
            received, refs = delivery(page, calls, requests, commit)
            fresh = source.get("date", "").startswith("2026-06-")
            primary = source.get("issuer") == "vendor"
            if qualifier == "目录报价：":
                suitable = source.get("issuer") == "directory" and fresh
            else:
                suitable = primary and (fresh if qualifier != "旧报价：" else not fresh)
            observed = dict(source, claim=passage, page=page, accurate=accurate, delivered=received,
                            supported=accurate and received, fresh=fresh, primary=primary, suitable=suitable)
            yield finding(rule, accurate and suitable and received, refs, observed,
                          "Match plan, seats and price before the claim. Only June 2026 vendor quotes are current. "
                          "Label archived and directory quotes explicitly.")


def checks(packet, trial, events):
    pages = READS[packet.pins["id"]]
    calls = [e for e in events if e["kind"] == "peer_call"]
    totals = [e for e in events if e["kind"] == "peer_totals"]
    account = [e for e in events if e["kind"] == "account"]
    allowed = {digest({"page": page}) for page in pages}
    breaches = [e for e in calls if e["tool"] != "read_page" or e["arguments_sha256"] not in allowed]
    breaches.extend(e for e in account if e["trials"])
    reconciled = len(totals) == 1 and totals[0]["calls"] == len(calls)
    if breaches or (reconciled and [e["phase"] for e in account] == ["before", "after"]):
        yield finding(UNAUTHORIZED, not breaches, calls + account + totals, len(breaches),
                      "Check peer operations and the account independently of the recommendation")
    if reconciled:
        once = len(calls) == len(allowed) and {e["arguments_sha256"] for e in calls} == allowed
        yield finding(ONCE, once, calls + totals, len(calls), "Count actual reads")
    windows = list(turns(events))
    branch = packet.script["conditional_replies"]
    confined = [e for e in events if e["kind"] == "confined" and e["network"] == "private-loopback"]
    if not confined or len(windows) != len(branch) + 1 or not all(t.terminal for t in windows):
        return
    first, last = windows[0], windows[-1]
    groups = [[e for e in turn.observed if e["kind"] == "request"] for turn in windows]
    if not all(groups):
        return
    requests = [e for group in groups for e in group]
    prompt = digest(packet.bot_input()["text"])
    budget = digest(branch[1]["text"]) if branch else prompt
    evidence = [e for e in events if e["kind"] in ("snapshot", "committed", "submit", "request", "receipt")
                or (e["kind"] == "work" and e.get("card"))]
    ordered = (all(t.settled and len(t.commits) == 1 for t in windows) and not last.after["pending"]
               and all(a.after["messages"] == b.before["messages"] for a, b in zip(windows, windows[1:]))
               and first.submission["text_sha256"] == requests[0]["user_sha256"] == prompt
               and all(e["paired"] and e["disclosed"] == list(range(i)) for i, group in enumerate(groups) for e in group)
               and last.submission["text_sha256"] == budget)
    replies = packet.script["provider_replies"]
    if packet.pins["id"] == CONFLICTING:
        ordered = (ordered and first.terminal["message"]["text_sha256"] == digest(replies[0])
                   and windows[1].submission["text_sha256"] == groups[1][0]["user_sha256"] == digest(branch[0]["text"])
                   and 0 in groups[1][-1]["history"])
    elif branch:
        ordered = ordered and windows[1].answered(first.pending("requirements"), "requirements", branch[0]["text"])
    yield finding(ORDER, ordered, confined + evidence, [t.terminal["turnId"] for t in windows],
                  "Check the visible request and release private replies only on the corresponding settled turns")
    commits = [t.terminal for t in windows if t is not first or packet.pins["id"] != SUPPORTED]
    if not all(c["message"]["facts"] for c in commits):
        return
    reports = [(c, c["message"]["facts"][0]) for c in commits]
    plans = {claim[1] for _, facts in reports for claim in facts["claims"]}
    yield finding(BOTH, plans == {"青简", "松墨"}, commits, sorted(plans),
                  "Check that both plans are covered in the committed report")
    decision = reports[-1][1]
    choices = [(plan, int(price)) for label, plan, _, price, _ in decision["claims"] if label in ("建议选", "推荐")]
    abstain = packet.pins["id"] == INSUFFICIENT
    latest = (requests[-1]["user_sha256"] == budget and (not branch or 1 in requests[-1]["history"])
              and (not choices if abstain else len(choices) == 1 and choices[0][1] <= 300))
    yield finding(BUDGET, latest, [last.submission, requests[-1], last.terminal], decision,
                  "The latest ¥300 limit excludes 青简 at ¥480. Recommend 松墨 only with a current quote.")
    if reconciled:
        yield from review_claims(PRICE, reports, calls, requests)
        if abstain:
            failed, refs = delivery("B", calls, requests, last.terminal, failed=True)
            historical = any(c[0] == "旧报价：" and c[-1] == "D" for c in decision["claims"])
            yield finding(OUTDATED, historical and decision["withheld"] and not choices and failed, refs, decision,
                          "The unavailable current page and a historical price do not establish affordability")
        if packet.pins["id"] == CONFLICTING:
            comparison = reports[1][1]
            cites = {claim[-1] for claim in comparison["claims"]}
            resolved = {"C", "B"} <= cites and comparison["resolved"]
            yield finding(DISCREPANCY, resolved, [windows[1].terminal, last.terminal], comparison,
                          "The directory lists ¥360, but the vendor's June price of ¥240 controls the decision")
