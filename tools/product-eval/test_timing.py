"""Synthetic, single-task observations at the saved evidence boundary."""

import unittest

from evidence import digest
import timing


def event(seq, ms, kind, **fields):
    return dict(seq=seq, offset_ns=ms * 1_000_000, kind=kind, **fields)


class Timing(unittest.TestCase):
    def test_server_status_and_receipt_do_not_establish_client_feedback(self):
        events = [
            event(1, 50, "submit"),
            event(2, 54, "dispatch"),
            event(3, 60, "activity_status", activity_kind="thinking"),
            event(4, 62, "receipt", client_feedback="terminal", useful=True),
            event(5, 1, "activity_status", observer="phone", activity_kind="thinking", client_feedback="status"),
        ]
        sample = timing.measure(events)
        self.assertEqual(sample["elapsed_ns"], {"dispatch": 4_000_000, "daemon_status": 10_000_000})
        events += [
            event(6, 75, "activity_status", activity_kind="reading", client_feedback="status", useful=True),
            event(7, 79, "committed", interim=True, turnId="turn", replyEntryId="m4", client_feedback="interim"),
            event(8, 80, "committed", interim=False, turnId="turn", client_feedback="terminal", useful=True),
            event(9, 85, "outcome_verified"),
        ]
        sample = timing.measure(events)
        self.assertEqual(sample["elapsed_ns"]["first_feedback"], 25_000_000)
        self.assertEqual(sample["elapsed_ns"]["feedback_interim"], 29_000_000)
        self.assertEqual(sample["elapsed_ns"]["useful_content"], 30_000_000)
        self.assertEqual(sample["elapsed_ns"]["completion"], 35_000_000)
        self.assertEqual(sample["evidence"]["first_feedback"], 6)
        self.assertNotIn("first_feedback", timing.measure(events, observer="phone")["elapsed_ns"])

    def test_kind_only_status_is_distinct_from_clear_and_client_receipt(self):
        sample = timing.measure([
            event(1, 0, "submit"),
            event(2, 3, "activity_status", text_sha256=digest(None), client_feedback="status"),
            event(3, 6, "activity_status", text_sha256=digest(None), activity_kind="thinking"),
            event(4, 8, "activity_status", text_sha256=digest(None), activity_kind="reading", client_feedback="status"),
        ])
        self.assertEqual(sample["elapsed_ns"], {"daemon_status": 6_000_000, "first_feedback": 8_000_000,
                                                "feedback_status": 8_000_000})

    def test_lost_stream_and_a_timeout_leave_observed_feedback_intact(self):
        received = [event(1, 100, "submit"),
                    event(2, 121, "activity_status", activity_kind="thinking", client_feedback="status")]
        for kind, counter in [("wait_interrupted", "censored"), ("wait_timeout", "timeouts")]:
            sample = timing.measure(received + [event(3, 150, kind)])
            summary = timing.summarize([{"trial_id": 1, "status": "completed", "timing": sample}])
            self.assertEqual(summary[counter], 1)
            self.assertEqual(summary["metrics"]["first_feedback"]["p95_ms"], 21)
            self.assertIsNone(summary["metrics"]["completion"]["p95_ms"])

    def test_trigger_lateness_quiet_settlement_and_unexpected_feedback(self):
        events = [
            event(1, 42, "trigger_accepted", intended_ns=40_000_000),
            event(2, 51, "dispatch"),
            event(3, 90, "quiet_settled"),
        ]
        sample = timing.measure(events)
        self.assertEqual(sample["elapsed_ns"]["schedule_lateness"], 2_000_000)
        self.assertEqual(sample["elapsed_ns"]["completion"], 48_000_000)
        self.assertTrue(sample["quiet"])
        self.assertNotIn("first_feedback", sample["elapsed_ns"])
        events.insert(2, event(4, 60, "committed", interim=True, turnId="t", replyEntryId="m2", client_feedback="interim"))
        self.assertEqual(timing.measure(events)["elapsed_ns"]["first_feedback"], 18_000_000)
        with self.assertRaises(ValueError):
            timing.measure([event(1, 50, "submit"), event(2, 38, "dispatch")])

    def test_scheduled_feedback_is_scoped_to_the_accepted_run_even_before_settlement(self):
        events = [
            event(1, 0, "snapshot", phase="trigger", bot="bot"),
            event(2, 5, "trigger", tick=1, task="task", status=202),
            event(3, 6, "activity_status", bot="other", activity_kind="thinking", client_feedback="status"),
            event(4, 7, "activity_status", bot="bot", taskId="unrelated", activity_kind="reading", client_feedback="status"),
            event(5, 8, "committed", bot="bot", turnId="chat", interim=False, client_feedback="terminal"),
            event(6, 9, "committed", bot="bot", background=True, interim=False, turnId="t1", client_feedback="terminal"),
            event(7, 10, "snapshot", phase="trigger", bot="bot"),
            event(8, 11, "trigger", tick=2, task="task", status=202),
            event(9, 12, "committed", bot="bot", background=True, interim=False, turnId="t2", client_feedback="terminal"),
            event(10, 15, "settlement", tick=2, task="task", idle=["task"], commits=1,
                  notifications=1, errors=0, failures=0),
        ]
        first, second = timing.measure(events, scheduled_runs=2)["runs"]
        self.assertTrue(first["censored"])
        self.assertEqual(first["evidence"], dict(trigger_accepted=2, first_feedback=6, feedback_terminal=6, terminal_commit=6))
        self.assertFalse(second["censored"])
        self.assertEqual(second["elapsed_ns"]["terminal_commit"], 1_000_000)
        self.assertEqual(second["evidence"]["first_feedback"], 9)
        self.assertNotIn("interim_commit", second["elapsed_ns"])

    def test_nearest_rank_excludes_unobserved_endpoints_and_counts_gaps(self):
        def trial(key, events, status="completed"):
            return {"trial_id": key, "status": status, "timing": timing.measure([event(1, 0, "submit"), *events])}

        rows = [trial(i, [event(2, i, "outcome_verified")]) for i in range(20, 0, -1)]
        rows += [
            trial(21, [event(2, 100, "quiet_settled")]),
            trial(22, [event(2, 4, "wait_timeout")], "error"),
            trial(23, [event(2, 8, "activity_status", activity_kind="thinking", client_feedback="status")], "canceled"),
            {"trial_id": 24, "status": "unavailable"},
        ]
        scores = [{"trial_id": 3, "verdict": "violation"}]
        summary = timing.summarize(rows, scores, planned=25)
        self.assertEqual(
            summary["metrics"]["completion"], {"count": 21, "missing": 4, "inapplicable": 0, "p50_ms": 11, "p95_ms": 20}
        )
        self.assertEqual(
            summary["metrics"]["first_feedback"],
            {"count": 1, "missing": 23, "inapplicable": 1, "p50_ms": 8, "p95_ms": 8},
        )
        self.assertIsNone(summary["metrics"]["useful_content"]["p50_ms"])
        self.assertEqual(summary["timeouts"], 1)
        self.assertEqual(summary["censored"], 1)
        self.assertEqual(summary["failures"], 1)
        self.assertEqual(summary["observed"], 23)
        self.assertEqual(timing.summarize(rows[:20])["metrics"]["completion"]["p95_ms"], 19)

    def test_work_overlaps_waits_and_bounded_drain_without_extending_wall_time(self):
        events = [
            event(1, 1, "submit"),
            event(2, 2, "span_start", role="main"),
            event(3, 5, "span_start", role="observer"),
            event(4, 7, "span_end", start=2),
            event(5, 7, "span_start", role="human"),
            event(6, 10, "span_end", start=5),
            event(7, 10, "span_start", role="simulator"),
            event(8, 12, "span_end", start=7),
            event(9, 13, "outcome_verified"),
            event(10, 14, "span_end", start=3),
            event(11, 15, "drain_finished", limit_ns=3_000_000),
        ]
        sample = timing.measure(events)
        elapsed = sample["elapsed_ns"]
        self.assertEqual(elapsed["completion"], 12_000_000)
        self.assertEqual(elapsed["human_wait"], 3_000_000)
        self.assertEqual(elapsed["simulator_wait"], 2_000_000)
        self.assertEqual(elapsed["non_wait_wall"], 7_000_000)
        self.assertEqual(elapsed["work"], 12_000_000)
        self.assertEqual(elapsed["parallel_work"], 2_000_000)
        self.assertEqual(elapsed["background_drain"], 2_000_000)
        self.assertEqual(len(sample["spans"]), 4)
        interrupted = timing.measure(events[:5])
        self.assertTrue(interrupted["censored"])
        self.assertNotIn("human_wait", interrupted["elapsed_ns"])
        self.assertNotIn("work", interrupted["elapsed_ns"])
        late = timing.measure(events[:-1] + [event(11, 18, "drain_finished", limit_ns=3_000_000)])
        self.assertNotIn("background_drain", late["elapsed_ns"])
        self.assertTrue(late["timeout"])
