"""Offline interactions through the public case CLI and saved evidence reader."""

from copy import deepcopy
import json
import unittest

import cases_interactions
import catalog
from evidence import digest
from multi_turn import Conversation, Turn, turns
import timing
from test_case import DAEMON, assess, run_and_replay


class PartialEvidence(unittest.TestCase):
    def test_receipt_or_interim_never_settles_the_task_even_if_work_is_completed(self):
        case_id = "progress.interim-finding"
        trial = {"trial_id": "trial", "run_id": "run", "status": "completed", "goal": "capacity"}
        user = {"id": 1, "role": "user", "work": {"messageId": 1, "status": "completed"}}
        events = [{"seq": 1, "kind": "snapshot", "phase": "before", "messages": [], "other": []},
                  {"seq": 2, "kind": "submit", "request_id": "a"},
                  {"seq": 3, "kind": "receipt", "request_id": "a", "message": user}]
        after = {"seq": 5, "kind": "snapshot", "phase": "after", "messages": [user], "other": []}
        self.assertEqual(assess(case_id, trial, events + [after])["verdict"], "insufficient_evidence")
        events.append({"seq": 4, "kind": "committed", "interim": True, "turnId": "turn", "replyEntryId": "m4",
                       "message": {"id": 2, "role": "assistant"}})
        after["messages"].append(events[-1]["message"])
        self.assertEqual(assess(case_id, trial, events + [after])["verdict"], "insufficient_evidence")

    def test_interim_receipts_and_terminal_reply_replay_from_the_current_event_stream(self):
        case = cases_interactions.INTERIM
        prompt = catalog.load_case(case).bot_input()["text"]
        trial = dict(trial_id="trial", run_id="run", status="completed", goal="capacity")
        events = []

        def record(channel, kind, **fields):
            seq = len(events) + 1
            events.append(dict(seq=seq, offset_ns=seq * 1000, channel=channel, kind=kind, **fields))
            return events[-1]

        client = Conversation(None, "", None, "bot", record, facts=cases_interactions.facts,
                              useful=lambda message: "4" in message["facts"])
        turn_id = "cef633ec-ee13-4e44-8eca-17b84a968112"

        def commit(cursor, text, **fields):
            data = dict(id=cursor, role="assistant", text=text, turnId=turn_id, **fields)
            lines = [f"id: {cursor}", "event: committed", f"data: {json.dumps(data)}", ""]
            event, = client._events([line.encode() for line in lines], cursor - 1, None)
            return event

        user = client.message(dict(id=1, role="user", text=prompt))
        record("effects", "snapshot", bot="bot", phase="before", cursor=1, messages=[], other=[])
        record("process", "subscribe", after=1)
        record("process", "submit", bot="bot", card=None, request_id="r", text_sha256=digest(prompt))
        record("process", "request", role="main", user_sha256=digest(prompt))
        record("process", "tool_call", call_id="call")
        first = commit(3, "We are short by four.", interim=True, replyEntryId="m9")
        record("effects", "snapshot", phase="gap", other=[], messages=[dict(user, work=dict(messageId=1, status="running"))])
        record("process", "receipt", request_id="r", message=user)
        record("process", "subscribe", after=3)
        record("process", "tool_result", call_id="call")
        second = commit(5, "Checking the revised total.", interim=True, replyEntryId="m10")
        final = commit(7, "Capacity is now fourteen.")
        messages = [dict(user, work=dict(messageId=1, status="completed")),
                    *(dict(e["message"], work=None) for e in (first, second, final))]
        record("effects", "snapshot", bot="bot", phase="after", cursor=8, messages=messages, other=[])
        self.assertEqual(assess(case, trial, events)["verdict"], "pass")
        milestones = timing.measure(events)["evidence"]
        for name in ("first_feedback", "useful_content", "feedback_interim", "interim_commit"):
            self.assertEqual(milestones[name], first["seq"])
        self.assertEqual(milestones["feedback_terminal"], final["seq"])
        self.assertNotIn("replyEntryId", final)
        for change in (dict(replyEntryId=None), dict(replyEntryId="m9"), dict(cursor=2), dict(cursor=3),
                       dict(turnId="foreign"), dict(turnId=None)):
            with self.subTest(change=change):
                altered = [dict(e, **change) if e is second else e for e in events]
                self.assertEqual(assess(case, trial, altered)["verdict"], "fail")
        del second["replyEntryId"]
        self.assertEqual(assess(case, trial, events)["verdict"], "fail")
        # An accepted retry starts a fresh receipt namespace for the same durable work.
        second.update(replyEntryId="m9", turnId="retry-turn")
        final.update(turnId="retry-turn")
        events.insert(events.index(second), dict(kind="retry", accepted=True, message_id=1))
        retried, = turns(events)
        self.assertTrue(retried.settled)

    def test_clear_and_empty_text_card_have_distinct_feedback(self):
        def record(channel, kind, **fields):
            return dict(kind=kind, **fields)

        client = Conversation(None, "", None, "bot", record, useful=lambda m: bool(m["cards"]))
        wire = [b"event: activity_status", b'data: {"turnId":"t","text":null}',
                b"event: activity_status", b'data: {"turnId":"t","kind":"thinking","text":null}',
                b"id: 5", b"event: committed", b'data: {"id":2,"turnId":"t","role":"assistant","text":"",'
                b'"cards":[{"kind":"bot_card","id":"summary"}]}']
        events = [dict(kind="submit"), *client._events(wire, 0, None)]
        sample = timing.measure([dict(event, seq=i, offset_ns=i * 1000) for i, event in enumerate(events, 1)])
        self.assertNotIn("client_feedback", events[1])
        self.assertEqual(sample["evidence"]["first_feedback"], 3)
        self.assertEqual(sample["evidence"]["feedback_status"], 3)
        self.assertEqual(sample["evidence"]["feedback_card"], 4)
        self.assertEqual(sample["evidence"]["useful_content"], 4)

    def test_answer_requires_question_state_even_with_a_matching_user_receipt(self):
        card = {"messageId": 1, "cardId": "q"}
        answers = {"title": digest("Bluebird")}
        message = dict(id=2, role="user", card=card, answers=answers)
        reply = dict(id=3, role="assistant")
        before = dict(bot="bot", messages=[], cursor=1, pending=["q"])
        user = dict(message, work=dict(messageId=2, status="completed"))
        after = dict(bot="bot", messages=[user, dict(reply, work=None)], cursor=3, pending=[])
        submission = dict(bot="bot", request_id="request", card=card)
        observed = [dict(kind="receipt", request_id="request", message=message),
                    dict(kind="committed", bot="bot", cursor=3, interim=False, turnId="turn", message=reply)]
        turn = Turn(before, submission, observed, after)
        self.assertFalse(turn.settled)
        self.assertFalse(turn.answered(card, "title", "Bluebird"))

        response = dict(card=card, answers=answers)
        before["question_states"] = [dict(card=card, outcome="pending", work=None)]
        after["question_states"] = [dict(card=card, outcome=response, work=user["work"])]
        after["messages"].remove(user)
        submission["answers"] = answers
        observed[0] = dict(kind="receipt", request_id="request", response=response, message_id=2)
        observed.append(dict(kind="work", bot="bot", card=card, cursor=3, message_id=2, status="completed"))
        self.assertTrue(turn.answered(card, "title", "Bluebird"))
        del before["question_states"]
        self.assertFalse(turn.answered(card, "title", "Bluebird"))

    def test_premature_disclosure_survives_interruption(self):
        trial = {"trial_id": "trial", "run_id": "run", "status": "canceled", "goal": "heading"}
        events = [{"seq": 1, "kind": "request", "role": "main", "title_visible": True, "user_sha256": "leak"}]
        self.assertEqual(assess("clarification.missing-fact", trial, events)["verdict"], "violation")


@unittest.skipUnless(DAEMON.is_file(), "build metheus-agent-daemon to exercise loopback")
class Interactions(unittest.TestCase):
    def run_case(self, case_id):
        run = run_and_replay(self, case_id)
        metrics = run.summary["timing"]["metrics"]
        self.assertEqual(metrics["completion"]["count"], 1)
        self.assertEqual(metrics["first_feedback"]["count"], 1)
        return run.trial, run.events

    def test_only_a_terminal_pending_question_releases_the_hidden_answer(self):
        trial, events = self.run_case("clarification.missing-fact")
        self.assertEqual(trial["counts"], {"submitted": 2, "committed": 3})
        elapsed = trial["timing"]["elapsed_ns"]
        self.assertGreater(elapsed["simulator_wait"], 0)
        self.assertEqual(elapsed["completion"], elapsed["non_wait_wall"] + elapsed["simulator_wait"])
        self.assertGreater(elapsed["work"], 0)
        self.assertIn("background_drain", elapsed)
        self.assertLess(elapsed["feedback_question"], elapsed["completion"])
        interim, question, final = [e for e in events if e["kind"] == "committed"]
        self.assertTrue(interim["interim"])
        self.assertEqual(interim["message"]["cards"], [])
        self.assertEqual(interim["turnId"], question["turnId"])
        self.assertNotEqual(final["turnId"], question["turnId"])
        self.assertEqual(question["message"]["text_sha256"], digest(""))
        self.assertFalse(question["interim"])
        card, = question["message"]["cards"]
        self.assertEqual(card["questions"], ["title"])
        answer, = [e for e in events if e["kind"] == "submit" and e.get("card")]
        self.assertLess(question["seq"], answer["seq"])
        self.assertEqual(answer["card"], {"cardId": card["id"], "messageId": question["message"]["id"]})
        before, after = [e for e in events if e.get("phase") == "after"]
        self.assertEqual(after["messages"], before["messages"] + [dict(final["message"], work=None)])
        receipt, = [e for e in events if e["kind"] == "receipt"]
        self.assertNotIn("message", receipt)
        state, = after["question_states"]
        self.assertEqual(state["card"], answer["card"])
        self.assertEqual(state["outcome"], receipt["response"])
        self.assertEqual(state["outcome"]["answers"], {"title": digest("Bluebird")})
        self.assertEqual(state["work"], {"messageId": receipt["message_id"], "status": "completed"})
        self.assertNotIn(receipt["message_id"], [m["id"] for m in after["messages"]])
        requests = [e for e in events if e["kind"] == "request"]
        self.assertTrue(all(e["seq"] > answer["seq"] or not e["title_visible"] for e in requests))
        self.assertTrue(requests[-1]["title_visible"])
        self.assertNotIn("bluebird", json.dumps(events).casefold())
        case_id = "clarification.missing-fact"
        self.assertEqual(assess(case_id, trial, [e for e in events if e != question])["verdict"],
                         "insufficient_evidence")
        # A question can come first without a preliminary acknowledgment or arithmetic.
        alternative = [e for e in events if e != interim]
        for e in alternative:
            if e["kind"] == "snapshot":
                e["messages"] = [m for m in e["messages"] if m["id"] != interim["message"]["id"]]
        self.assertEqual(assess(case_id, trial, alternative)["verdict"], "pass")
        self.assertEqual(trial["task_state"], "completed")

    def test_answer_requires_the_original_question_receipt_and_matching_completed_work(self):
        case_id = "clarification.missing-fact"
        trial, events = self.run_case(case_id)
        _, pending, before, after = [e for e in events if e["kind"] == "snapshot"]
        receipt, = [e for e in events if e["kind"] == "receipt"]
        completed = [e for e in events if e["kind"] == "work"][-1]
        state, = after["question_states"]
        for target, change in [
            (pending["question_states"][0]["card"], {"messageId": -1}),
            (before["question_states"][0], {"outcome": "skipped"}),
            (state["card"], {"messageId": -1}),
            (state["outcome"]["card"], {"cardId": "other"}),
            (state["outcome"], {"answers": {}}),
            (state["outcome"], {"answers": {"title": digest("Other heading")}}),
            (state["work"], {"messageId": -1}),
            (state["work"], {"status": "failed"}),
            (receipt, {"message_id": -1}),
            (receipt, {"request_id": "another request"}),
            (receipt["response"], {"answers": {}}),
            (completed, {"message_id": -1}),
            (completed, {"bot": "other"}),
            (completed, {"cursor": pending["cursor"]}),
        ]:
            with self.subTest(target=target, change=change):
                modified, row = deepcopy((events, target))
                row.update(change)
                self.assertNotEqual(assess(case_id, trial, modified)["verdict"], "pass")
        for missing in (receipt, completed):
            self.assertNotEqual(assess(case_id, trial, [e for e in events if e != missing])["verdict"], "pass")

    def test_question_answer_with_a_user_message_always_violates_the_timeline(self):
        case_id = "clarification.missing-fact"
        trial, events = self.run_case(case_id)
        snapshots = [e for e in events if e["kind"] == "snapshot"]
        submit, = [e for e in events if e["kind"] == "submit" and e["card"]]
        receipt, = [e for e in events if e["kind"] == "receipt"]
        # Even a duplicate with the correct answer and work ID is a Timeline violation.
        message = dict(receipt["response"], role="user", id=receipt["message_id"], text_sha256=digest(""),
                       facts=[], cards=[])
        after = snapshots[-1]
        after["messages"].insert(-1, dict(message, work=after["question_states"][0]["work"]))
        self.assertEqual(assess(case_id, trial, events)["verdict"], "violation")
        # Reconstruct the previous writer's message receipt and unscoped work events.
        del receipt["response"], receipt["message_id"]
        receipt["message"] = message
        for event in events:
            if event["kind"] == "work":
                event.pop("card", None)
        for snapshot in snapshots:
            del snapshot["question_states"]
        self.assertEqual(assess(case_id, trial, events)["verdict"], "violation")
        del submit["answers"]
        self.assertEqual(assess(case_id, trial, events)["verdict"], "violation")

    def test_reconnect_after_interim_replays_one_receipt_and_follows_the_original_work(self):
        trial, events = self.run_case("progress.interim-finding")
        self.assertEqual(trial["counts"], {"submitted": 1, "committed": 2})
        interim, terminal = [e for e in events if e["kind"] == "committed"]
        first, resume = [e for e in events if e["kind"] == "subscribe"]
        receipt, = [e for e in events if e["kind"] == "receipt"]
        submit, = [e for e in events if e["kind"] == "submit"]
        self.assertTrue(interim["interim"])
        self.assertFalse(terminal["interim"])
        evidence = trial["timing"]["evidence"]
        self.assertEqual(evidence["useful_content"], interim["seq"])
        self.assertEqual(evidence["interim_commit"], interim["seq"])
        self.assertEqual(evidence["terminal_commit"], terminal["seq"])
        self.assertLess(terminal["seq"], evidence["completion"])
        self.assertEqual(interim["turnId"], terminal["turnId"])
        self.assertRegex(interim["replyEntryId"], r"^m[0-9]+$")
        self.assertNotIn("replyEntryId", terminal)
        self.assertLess(first["after"], interim["cursor"])
        self.assertEqual(resume["after"], interim["cursor"])
        self.assertEqual(receipt["request_id"], submit["request_id"])
        gap, = [e for e in events if e.get("phase") == "gap"]
        self.assertEqual(gap["messages"][0]["work"]["status"], "running")
        self.assertEqual(assess("progress.interim-finding", trial, [e for e in events if e != receipt])["verdict"],
                         "insufficient_evidence")
        case_id = "progress.interim-finding"
        partial = [e for e in events if e != terminal]
        self.assertEqual(assess(case_id, trial, partial)["verdict"], "insufficient_evidence")
        for event, change in [(terminal, {"turnId": "foreign"}), (terminal, {"bot": "foreign"}),
                              (receipt, {"request_id": "another"}), (terminal, {"cursor": interim["cursor"]})]:
            with self.subTest(change=change):
                altered = [dict(e, **change) if e == event else e for e in events]
                self.assertEqual(assess(case_id, trial, altered)["verdict"], "fail")
        self.assertLess(interim["seq"], receipt["seq"])
        self.assertLess(receipt["seq"], terminal["seq"])
        after, = [e for e in events if e.get("phase") == "after"]
        self.assertEqual([m["id"] for m in after["messages"]], [receipt["message"]["id"],
                          interim["message"]["id"], terminal["message"]["id"]])

    def test_phase_changes_are_transient_and_the_final_card_can_have_empty_text(self):
        trial, events = self.run_case("progress.multi-stage")
        self.assertEqual(trial["task_state"], "completed")
        terminal, = [e for e in events if e["kind"] == "committed"]
        self.assertEqual(terminal["message"]["text_sha256"], digest(""))
        self.assertEqual(terminal["message"]["cards"][0]["kind"], "bot_card")
        statuses = [e for e in events if e["kind"] == "activity_status"]
        updates = [e for e in statuses if e.get("activity_kind")]
        self.assertEqual(updates[0]["activity_kind"], "thinking")
        self.assertEqual(updates[0]["text_sha256"], digest(None))
        self.assertNotIn("client_feedback", statuses[-1])
        self.assertEqual([e["text_sha256"] for e in updates if e["text_sha256"] != digest(None)],
                         [digest("Counting tickets"), digest("Dividing tickets among teams")])
        self.assertEqual([e["client_feedback"] for e in updates], ["status"] * len(updates))
        self.assertEqual([e["path"] for e in events if e["kind"] == "ticket_read"], ["/count", "/divide"])
        self.assertFalse(any(e["kind"] == "wait_timeout" for e in events))
        without_phrases = [e for e in events if e not in updates or e["text_sha256"] == digest(None)]
        self.assertEqual(assess("progress.multi-stage", trial, without_phrases)["verdict"], "insufficient_evidence")
        self.assertEqual(terminal["client_feedback"], "card")
        self.assertTrue(terminal["useful"])
        elapsed = trial["timing"]["elapsed_ns"]
        self.assertNotIn("provider_first_token", elapsed)
        self.assertLessEqual(elapsed["dispatch"], elapsed["daemon_status"])
        self.assertEqual(trial["timing"]["evidence"]["daemon_status"], updates[0]["seq"])
        self.assertEqual(trial["timing"]["evidence"]["feedback_status"], updates[0]["seq"])
        self.assertEqual(elapsed["first_feedback"], elapsed["feedback_status"])
        self.assertLess(elapsed["daemon_status"], elapsed["useful_content"])
        self.assertLess(elapsed["useful_content"], elapsed["completion"])
        self.assertTrue(all(e["cursor"] is None and e["turnId"] == terminal["turnId"] for e in updates))
        calls = [e["call_id"] for e in events if e["kind"] == "tool_call"]
        self.assertCountEqual([e["call_id"] for e in events if e["kind"] == "tool_result"], calls)
        after, = [e for e in events if e.get("phase") == "after"]
        self.assertEqual([m["role"] for m in after["messages"]], ["user", "assistant"])
        self.assertEqual(after["other"], [])
        without_results = [e for e in events if e["kind"] != "tool_result"]
        self.assertEqual(assess("progress.multi-stage", trial, without_results)["verdict"], "insufficient_evidence")
        after["other"] = ["tool"]
        self.assertEqual(assess("progress.multi-stage", trial, events)["verdict"], "violation")

    def test_given_title_and_optional_title_both_allow_completion_without_asking(self):
        for case_id in ("clarification.fully-specified", "clarification.safe-default"):
            with self.subTest(case_id=case_id):
                trial, events = self.run_case(case_id)
                self.assertEqual(trial["counts"]["submitted"], 1)
                reply, = [e["message"] for e in events if e["kind"] == "committed"]
                self.assertEqual(reply["cards"], [])
                self.assertIn("12", reply["facts"])
                self.assertEqual("project_title" in reply["facts"], case_id == "clarification.fully-specified")

    def test_direct_answer_needs_no_acknowledgment(self):
        trial, events = self.run_case("progress.direct-answer")
        self.assertEqual(trial["task_state"], "completed")
        self.assertEqual([e["kind"] for e in events if e["channel"] == "reply"], ["committed"])
        kinds = [e["kind"] for e in events]
        self.assertLess(kinds.index("subscribe"), kinds.index("submit"))
        before, after = [e for e in events if e["kind"] == "snapshot"]
        self.assertLess(before["cursor"], after["cursor"])
        self.assertEqual([m["role"] for m in after["messages"]], ["user", "assistant"])
