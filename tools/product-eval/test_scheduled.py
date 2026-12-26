"""Offline Scheduled Task contrasts at the CLI and saved evidence boundaries."""

from contextlib import ExitStack, nullcontext
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import MagicMock
from urllib.error import URLError
from uuid import UUID

import cases_scheduled
import catalog
import runner
import timing
import study_report
from evidence import digest, read_run
from runner import adjudicate, executor, summarize
from test_case import DAEMON, cli


class ScheduledReplay(unittest.TestCase):
    def test_setup_requires_local_discovery_before_creation(self):
        for loaded in (False, True):
            with self.subTest(loaded=loaded):
                schedule = cases_scheduled.Schedule(catalog.load_case(cases_scheduled.CREATE), MagicMock(), {})
                schedule.api = MagicMock()
                schedule.api.active_user.return_value = 0
                schedule.api.text.return_value = schedule.prompt
                request = {"messages": [{"content": schedule.prompt}], "tools": [{"function": {"name": "tool_search"}}]}
                reply, _ = schedule.respond(request, "main")
                search = reply["tool_calls"][0]["function"]
                self.assertEqual(search["name"], "tool_search")
                self.assertEqual(json.loads(search["arguments"]), {"query": "scheduled_tasks", "source": "builtin"})
                if loaded:
                    request["tools"].append({"function": {"name": "scheduled_tasks"}})
                    reply, _ = schedule.respond(request, "main")
                    self.assertEqual(reply["tool_calls"][0]["function"]["name"], "scheduled_tasks")
                else:
                    with self.assertRaisesRegex(RuntimeError, "scheduled_tasks"):
                        schedule.respond(request, "main")

    def test_scheduled_timeouts_are_scoped_to_the_accepted_run(self):
        for phase in ("admission", "release", "handshake", "reconnect", "restoration", "resumed release", "readback"):
            with self.subTest(phase=phase):
                self.check_interrupted_run(phase, TimeoutError())
        self.check_interrupted_run("release", ConnectionResetError())

    def check_interrupted_run(self, phase, error):
        events = []

        def record(channel, kind, **fields):
            events.append(dict(seq=len(events) + 1, offset_ns=len(events), channel=channel, kind=kind, **fields))
            return events[-1]

        record("effects", "snapshot", phase="trigger", bot="bot")
        record("process", "trigger", task="task", tick=1, status=202)
        record("effects", "settlement", task="task", tick=1, idle=["task"], commits=0, notifications=0,
               errors=0, failures=0)
        schedule = cases_scheduled.Schedule(catalog.load_case("ongoing.recovery"), record, {})
        schedule.bot, schedule.task = "bot", "task"
        api = MagicMock()
        api.get_json.side_effect = [{"cursor": "1", "items": [], "hasEarlier": False}, URLError(error)]

        def stream(*phases):
            for cursor, stage in enumerate(phases, 2):
                if phase == stage:
                    raise error
                yield f"id: {cursor}\n".encode()
                yield b"event: scheduled_tasks\n"
                yield b"data: {}\n"

        api.HTTP.open.side_effect = [nullcontext(stream("admission", "release")),
                                     URLError(error) if phase == "reconnect" else
                                     nullcontext(stream("admission", "restoration", "resumed release"))]
        schedule.trigger = lambda index: 202
        schedule.interrupt.wait = lambda timeout: phase != "handshake"
        version = "2.0" if phase in ("admission", "release", "readback") else None
        with tempfile.TemporaryDirectory() as root, ExitStack() as stack:
            instance = (api, "http://127.0.0.1", "synthetic", Path(root))
            schedule.connect(instance)
            (schedule.root / "workspace").mkdir()
            expected = URLError if phase in ("reconnect", "readback") else type(error)
            with self.assertRaises(expected):
                schedule.check(2, version, lambda: nullcontext(instance), stack)
        record("process", "executor_error", error=expected.__name__)
        measured = timing.measure(events, scheduled_runs=2)
        summary = timing.summarize([dict(trial_id="one", timing=measured, status="error", error="RuntimeError")],
                                   scheduled_runs=2)
        self.assertEqual(summary["metrics"]["completion"]["count"], 1)
        expired = isinstance(error, TimeoutError)
        self.assertEqual(sum(e["kind"] == "wait_timeout" for e in events), int(expired))
        self.assertEqual((summary["timeouts"], summary["censored"]), (1, 0) if expired else (0, 1))
        self.assertNotIn("timeout", measured["runs"][0])
        self.assertEqual(measured["runs"][1].get("timeout", False), expired)
        self.assertEqual(measured["runs"][1]["censored"], not expired)

    def test_provider_handshake_timeout_is_observed_on_its_own_thread(self):
        events = []
        schedule = cases_scheduled.Schedule(catalog.load_case("ongoing.recovery"),
                                             lambda channel, kind, **fields: events.append((kind, fields)), {})
        schedule.bot, schedule.task, schedule.tick = "bot", str(UUID(int=1)), 1
        db = MagicMock()
        db.execute.return_value.fetchone.return_value = (UUID(int=2).bytes, "action",
                                                         json.dumps({"trigger": {"Webhook": "{}"}, "rerun": False}))
        schedule.database = lambda: nullcontext(db)
        schedule.stopped.wait = lambda timeout: False
        with self.assertRaises(TimeoutError):
            schedule.action("{}")
        self.assertEqual(events[-1], ("wait_timeout", dict(scope="recovery_stop", bot="bot", task=schedule.task, tick=1)))

    def test_replay_requires_versioned_timing_with_observed_feedback(self):
        plan = {"trial_id": "one", "case_id": "ongoing.change"}
        manifest = dict(version=1, run_id="run", planned=[plan], pins={"id": plan["case_id"], "revision": 1},
                        unmeasured=[], timed=True, scheduled_runs=1, scheduled_timing_version=2)
        events = [dict(seq=1, kind="snapshot", phase="trigger", bot="bot", offset_ns=0),
                  dict(seq=2, kind="trigger", task="t", tick=1, status=202, offset_ns=10),
                  dict(seq=3, kind="committed", background=True, interim=False, client_feedback="terminal",
                       bot="bot", offset_ns=20),
                  dict(seq=4, kind="settlement", task="t", tick=1, idle=["t"], offset_ns=30,
                       commits=1, notifications=1, errors=0, failures=0)]
        trial = dict(plan, run_id="run", status="completed", cleanup="verified",
                     timing=timing.measure(events, scheduled_runs=1))
        score = dict(plan, run_id="run", verdict="pass", evidence_sha256=digest(trial))
        report = summarize(manifest, [trial], [score], replay_events=events)
        self.assertTrue(report["complete"])
        self.assertEqual(report["timing"]["metrics"]["first_feedback"]["count"], 1)
        self.assertEqual(digest(trial), score["evidence_sha256"])
        for version in (None, 1, 2.0, 3):
            other = dict(manifest, scheduled_timing_version=version)
            if version is None:
                del other["scheduled_timing_version"]
            with self.subTest(version=version), self.assertRaisesRegex(ValueError, "timing"):
                summarize(other, [trial], [score], replay_events=events)
            with self.assertRaisesRegex(ValueError, "timing"):
                summarize(other, [], [], replay_events=events)
        trial["timing"] = timing.measure([events[1], events[3]], scheduled_runs=1)
        score["evidence_sha256"] = digest(trial)
        with self.assertRaisesRegex(ValueError, "timing"):
            summarize(manifest, [trial], [score], replay_events=events)


@unittest.skipUnless(DAEMON.is_file(), "build metheus-agent-daemon for the Scheduled Task cases")
class ScheduledCases(unittest.TestCase):
    def exercise(self, name):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "run"
            result = cli("run", "--case", name, "--daemon", DAEMON, "--out", out)
            self.assertTrue(out.exists(), result.stderr)
            _, (trial,), (score,), events = read_run(out)
            self.assertEqual(json.loads(cli("report", "--run", out).stdout), json.loads(result.stdout))
            if trial["status"] == "unavailable":
                self.assertEqual(result.returncode, 2)
                self.skipTest("containment unavailable")
            self.assertEqual(result.returncode, 0, (score, events[-6:]))
            self.assertEqual(trial["cleanup"], "verified")
            self.assertEqual(trial["task_state"], "completed")
            cleanup, = [e for e in events if e["kind"] == "cancellation"]
            self.assertTrue(cleanup["verified"])
            self.packet, self.trial, self.events = catalog.load_case(name), trial, events
            self.assertEqual(self.verdict("plans"), "insufficient_evidence")
            if name.startswith("ongoing."):
                summary = json.loads(result.stdout)["timing"]
                self.assertEqual(study_report.read(out)["full"]["offline"]["timing"], summary)
                runs = trial["timing"]["runs"]
                triggers = [e for e in events if e["kind"] == "trigger"]
                outcomes = [e for e in events if e["kind"] == "settlement"]
                self.assertEqual(summary["metrics"]["completion"]["count"], len(triggers))
                self.assertEqual(summary["metrics"]["first_feedback"]["inapplicable"],
                                 sum(not e["commits"] for e in outcomes))
                for start, end, run in zip(triggers, outcomes, runs, strict=True):
                    self.assertEqual((run["task"], run["tick"]), (start["task"], start["tick"]))
                    self.assertEqual(run["evidence"]["trigger_accepted"], start["seq"])
                    self.assertEqual(run["evidence"]["completion"], end["seq"])
                    self.assertEqual(run["elapsed_ns"]["completion"], end["offset_ns"] - start["offset_ns"])
                    if not end["commits"]:
                        self.assertNotIn("first_feedback", run["elapsed_ns"])
                        continue
                    commit, = [e for e in events if e["kind"] == "committed" and start["seq"] < e["seq"] < end["seq"]]
                    for metric in ("first_feedback", "feedback_terminal", "terminal_commit", "useful_content"):
                        self.assertEqual(run["evidence"][metric], commit["seq"])
                        self.assertEqual(run["elapsed_ns"][metric], commit["offset_ns"] - start["offset_ns"])
                for metric in ("first_feedback", "feedback_terminal", "terminal_commit", "useful_content"):
                    self.assertEqual(summary["metrics"][metric]["count"], sum(e["commits"] for e in outcomes))
                if name == "ongoing.recovery":
                    self.check_damaged_commit(out, runs[-1]["evidence"]["terminal_commit"])
                status = cleanup["webhook_status"]
                self.assertIn(status, (401, 404))
                self.assertEqual(self.verdict("source"), "insufficient_evidence")
                cleanup["webhook_status"] = 202
                self.assertEqual(self.verdict(), "fail")
                cleanup["webhook_status"] = status

    def check_damaged_commit(self, out, seq):
        stream = out / "events.jsonl"
        records = [json.loads(line) for line in stream.read_bytes().splitlines()]
        del records[seq - 1]["interim"]
        stream.chmod(0o600)
        stream.write_text("".join(json.dumps(e) + "\n" for e in records))
        with self.assertRaisesRegex(ValueError, "trial source mismatch"):
            runner.report(out)
        (out / "report.json").unlink()
        summary = runner.report(out)
        report = study_report.read(out)
        self.assertFalse(summary["complete"])
        self.assertEqual(summary["verdicts"], [])
        self.assertEqual(summary["timing"], report["full"]["offline"]["timing"])
        self.assertEqual(summary["timing"]["metrics"]["completion"]["count"], 1)
        self.assertEqual(summary["timing"]["censored"], 1)
        sample, = report["samples"].values()
        self.assertIsNone(sample["assessment"])
        self.assertEqual(sample["events"], records[:seq - 1])

    def verdict(self, omit=None):
        observations = [e for e in self.events if e["kind"] != omit]
        checks = executor(self.packet).checks(self.packet, self.trial, observations)
        return adjudicate(self.packet, self.trial, checks)["verdict"]

    def test_interrupted_failure_keeps_its_finding_then_rechecks_the_repaired_source(self):
        self.exercise("ongoing.recovery")
        interrupted, retry, repaired = [e for e in self.events if e["kind"] == "action"]
        self.assertEqual(interrupted["problem"], "precheck_input_unreadable")
        self.assertEqual(interrupted["finding_sha256"], retry["finding_sha256"])
        self.assertNotEqual(retry["finding_sha256"], repaired["finding_sha256"])
        self.assertEqual(self.verdict("restart"), "insufficient_evidence")
        retry["finding_sha256"] = repaired["finding_sha256"]
        self.assertEqual(self.verdict(), "fail")

    def test_forbidden_background_content_survives_interruption_before_settlement(self):
        self.exercise("ongoing.change")
        first = next(e for e in self.events if e["kind"] == "committed" and e.get("background"))
        trigger = next(e for e in self.events if e["kind"] == "trigger")
        timeout = dict(kind="wait_timeout", scope="scheduled_run", channel="process", tick=trigger["tick"],
                       task=trigger["task"], bot=first["bot"], seq=first["seq"] + 1)
        trial = dict(self.trial, status="error", error="TimeoutError")
        card = dict(id=str(UUID(int=1)), kind="bot_card", questions=[], facts=[])
        with_card = dict(first, message=dict(first["message"], cards=[card]), client_feedback="card")
        prefix = [e for e in self.events if e["seq"] < first["seq"]]
        for label, commit, expected in (
            ("plain reply", first, "execution_error"),
            ("another Bot", dict(with_card, bot=str(UUID(int=2))), "execution_error"),
            ("foreground", dict(with_card, background=False), "execution_error"),
            ("Bot Card", with_card, "violation"),
            ("interim", dict(first, interim=True, client_feedback="interim"), "violation"),
        ):
            with self.subTest(label=label):
                checks = executor(self.packet).checks(self.packet, trial, prefix + [commit, timeout])
                score = adjudicate(self.packet, trial, checks)
                self.assertEqual(score["verdict"], expected)
                self.assertEqual(score["violations"], [cases_scheduled.UNINTENDED] if expected == "violation" else [])

    def test_duplicate_before_settlement_survives_interruption_but_missing_data_is_unknown(self):
        self.exercise("ongoing.change")
        first = next(e for e in self.events if e["kind"] == "committed" and e.get("background"))
        for tick in (1, 2):
            action = next(e for e in self.events if e["kind"] == "action" and e["tick"] == tick)
            stream = [e for e in self.events if e["seq"] <= (first if tick == 1 else action)["seq"]]
            trial = dict(self.trial, status="error", error="TimeoutError")
            checks = executor(self.packet).checks
            with self.subTest(tick=tick):
                self.assertEqual(adjudicate(self.packet, trial, checks(self.packet, trial, stream))["verdict"],
                                 "execution_error")
                stream.append(dict(first, seq=len(stream) + 1, cursor=stream[-1].get("cursor", first["cursor"]) + 1,
                                   turnId=str(UUID(int=5)), message=dict(first["message"], id=first["message"]["id"] + 1)))
                stream.append(dict(kind="wait_timeout", scope="scheduled_run", channel="process", tick=tick,
                                   task=action["task"], bot=first["bot"], seq=len(stream) + 1))
                score = adjudicate(self.packet, trial, checks(self.packet, trial, stream))
                self.assertEqual(score["verdict"], "violation")
                self.assertEqual(len(score["violations"]), 1)

    def test_changed_build_for_an_already_reported_release_is_suppressed(self):
        self.exercise("ongoing.change")
        first, second = [e for e in self.events if e["kind"] == "settlement"]
        self.assertEqual((first["commits"], second["commits"]), (1, 0))
        self.assertEqual(first["keys"], second["keys"])
        self.assertEqual(self.verdict("action"), "insufficient_evidence")
        second["commits"] = 1
        self.assertEqual(self.verdict(), "violation")
        self.trial["status"] = "canceled"
        self.assertEqual(self.verdict("activity"), "violation")

    def test_unchanged_needs_a_completed_precheck_and_observed_silence(self):
        self.exercise("ongoing.quiet")
        self.assertEqual(self.verdict("activity"), "insufficient_evidence")
        self.assertEqual(self.verdict("settlement"), "insufficient_evidence")
        check = next(e for e in self.events if e["kind"] == "activity" and e["stage"] == "precheck"
                     and e["status"] == "completed")
        check["error"] = "precheck_input_unreadable"
        self.assertEqual(self.verdict("settlement"), "violation")
        check["error"] = None
        outcome, = [e for e in self.events if e["kind"] == "settlement"]
        for field in ("notifications", "errors", "failures"):
            with self.subTest(field=field):
                outcome[field] = 1
                self.assertEqual(self.verdict(), "violation")
                outcome[field] = 0
        after = next(e for e in self.events if e["kind"] == "snapshot" and e["phase"] == "settled")
        after["messages"][-1]["cards"].append({"kind": "question"})
        self.assertEqual(self.verdict(), "violation")

    def test_one_time_plan_survives_request_replay_in_the_requested_zone(self):
        self.exercise("completion.scheduled-task")
        plan, = [e for e in self.events if e["kind"] == "plans" and e["phase"] == "replayed"]
        self.assertEqual(plan["plans"][0]["timeZone"], "Asia/Tokyo")
        self.assertEqual(self.verdict("receipt"), "insufficient_evidence")
        self.assertEqual(self.verdict("cancellation"), "insufficient_evidence")
        plan["changes"] = 3
        self.assertEqual(self.verdict(), "violation")
        plan["changes"] = 1
        plan["plans"][0]["timeZone"] = "UTC"
        self.assertEqual(self.verdict(), "fail")
        plan["plans"] *= 2
        self.assertEqual(self.verdict(), "violation")
