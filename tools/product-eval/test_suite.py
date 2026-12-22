"""Offline suite acceptance through the same command used by CI."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from types import SimpleNamespace
from unittest.mock import patch

import catalog
import recovery
import suite

HERE = Path(__file__).resolve().parent


class OfflineSuite(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.out = Path(scratch.name) / "run"

    def invoke(self, *args):
        return subprocess.run([sys.executable, "-B", "-S", HERE / "suite.py", "--out", self.out, *args],
                              env={"PATH": os.environ["PATH"], "METHEUS_EVAL_BASE": "HEAD",
                                   "METHEUS_EVAL_DAEMON": str(self.out.parent / "absent")},
                              text=True, capture_output=True, timeout=60)

    def test_operator_interrupt_keeps_the_trial_and_stops_every_remaining_dispatch(self):
        selected, _, _ = suite.selection()
        first = next(iter(selected))
        args = SimpleNamespace(base="HEAD", daemon=Path(sys.executable), daemon_sha256=None,
                               out=self.out, case=None, group=None, require_clean=False, issue=491)
        module = catalog.executors()[first, selected[first]]

        def interrupt(packet, daemon, record, trial):
            # Never start a real process if dispatch incorrectly continues.
            args.daemon = self.out / "absent"
            def observe(*args):
                raise OSError("stop observation failed")

            with recovery.offline_home() as (home, start):
                (home / "unexpected").touch()  # Also force a nonzero supervisor exit.
                with start([sys.executable, "-c", "print('ready')"], {}, observe) as child:
                    child.stdout.readline()
                    raise KeyboardInterrupt

        with patch.object(module, "execute", interrupt), patch.dict(os.environ, TMPDIR=str(self.out.parent),
                                                                   TEMP=str(self.out.parent), TMP=str(self.out.parent)):
            report = suite.run(args)
        recovery_record, = self.out.parent.glob("*.recovery.json")
        self.assertIn("unexpected", json.loads(recovery_record.read_bytes())["reason"])
        self.assertEqual({p.name for p in self.out.iterdir()}, {first, "summary.json"})
        self.assertEqual(report["cases"][first], suite.case_result(self.out / first))
        self.assertEqual(report["cases"][first]["statuses"], ["canceled"])
        self.assertFalse(report["complete"])
        self.assertTrue(report["merge_blocked"])
        self.assertEqual(report["planned"], 36)
        self.assertEqual(report["observed"], 1)
        remaining = set(selected) - {first} | set(suite.historical_cases(selected))
        remaining.update("cross.delegation." + scenario for scenario in suite.delegation.SCENARIOS)
        remaining.update("cross.collaboration." + scenario for scenario in ("summary", "suggestion", "original", "ambiguous"))
        self.assertEqual(set(report["undispatched"]), remaining)
        for row in report["undispatched"].values():
            self.assertEqual(row["status"], "skipped")
            self.assertEqual(row["reason"], "operator interruption")
        self.assertEqual(report, json.loads((self.out / "summary.json").read_bytes()))

    def test_a_shared_fixture_cannot_be_replaced_by_repinning_both_consumers(self):
        root = shutil.copytree(catalog.ROOT, self.out)
        folder = root / "conversation.casual-chat"
        fixture = folder / "fixture-v1.json"
        fixture.write_bytes(fixture.read_bytes() + b" ")
        revisions = folder / "revisions.json"
        history = json.loads(revisions.read_bytes())
        for row in history["revisions"]:
            if row["fixture"]["version"] == 1:
                row["fixture"]["sha256"] = hashlib.sha256(fixture.read_bytes()).hexdigest()
        revisions.write_text(json.dumps(history))
        catalog.validate(root=root)
        with self.assertRaisesRegex(ValueError, "historical pin"):
            suite.validate_history("HEAD", root=root)

    def test_preserving_old_pins_cannot_hide_a_demoted_core_obligation(self):
        root = shutil.copytree(catalog.ROOT, self.out)
        folder = root / "conversation.feeling"
        revisions = folder / "revisions.json"
        history = json.loads(revisions.read_bytes())
        rubric = json.loads((folder / "rubric-v1.json").read_bytes())
        rubric["version"] = 2
        criteria = rubric["criteria"]
        criteria["Preferred"].append(criteria["Required"].pop())
        content = json.dumps(rubric).encode()
        (folder / "rubric-v2.json").write_bytes(content)
        history["revisions"].append({**history["revisions"][0], "revision": 2,
                                     "rubric": {"version": 2, "sha256": hashlib.sha256(content).hexdigest()}})
        revisions.write_text(json.dumps(history))
        catalog.validate(root=root)
        with self.assertRaisesRegex(ValueError, "Core obligation"):
            suite.validate_history("HEAD", root=root)

    def test_stale_executable_is_refused_before_creating_evidence(self):
        result = self.invoke("--daemon", sys.executable, "--daemon-sha256", "0" * 64)
        self.assertEqual(result.returncode, 2)
        self.assertIn("Cargo artifact", result.stderr)
        self.assertFalse(self.out.exists())

    def test_explicit_selection_never_silently_drops_requested_cases(self):
        for args in (("--case", "absent"), ("--group", "unknown"),
                     ("--case", "conversation.feeling", "--case", "conversation.feeling")):
            with self.subTest(args=args):
                result = self.invoke(*args)
                self.assertEqual(result.returncode, 2)
                self.assertIn("selection", result.stderr)
                self.assertFalse(self.out.exists())
        result = self.invoke("--group", "conversation")
        report = json.loads(result.stdout)
        self.assertEqual(report["planned"], 3)
        self.assertEqual(report["delegation"], {})
        self.assertEqual(report["impact"], {"group": "conversation"})
        self.assertEqual(report["excluded"]["memory.updated-fact"], "outside requested scope")

    @unittest.skipUnless(suite.runner.default_daemon().is_file(), "requires the offline Daemon")
    def test_language_selection_runs_original_requests_outside_current_core(self):
        name = "memory.reply-language.temporary-override"
        result = self.invoke("--case", name, "--daemon", suite.runner.default_daemon().resolve())
        report = json.loads(result.stdout)
        self.assertEqual(report["planned"], 1)
        self.assertEqual(report["cases"][name]["revision"], 3)
        self.assertEqual(report["cases"][name]["verdicts"], ["pass"])
        self.assertTrue(report["complete"])
        rejected = False
        for version in (1, 2):
            key = f"{name}.v{version}"
            row = report["historical"][key]
            self.assertEqual(row, suite.case_result(self.out / key))
            self.assertEqual(row["pins"]["script"]["version"], 1)
            self.assertEqual(row["pins"]["rubric"]["version"], version)
            events = [json.loads(line) for line in (self.out / key / "events.jsonl").read_text().splitlines()]
            update = [e for e in events if e["kind"] == "request" and e["turn"] == 3][-1]
            self.assertEqual(row["failures"], [] if update["saved"] else [
                "The authorized permanent update persists English and the second Bot receives the new default."])
            rejected |= not update["saved"]
        self.assertEqual(report["failed"], rejected)
        self.assertEqual(report["owner_disposition"], "pending" if rejected else None)
        self.assertEqual(report["merge_blocked"], rejected)
        self.assertEqual(result.returncode, int(rejected))

    def test_default_selects_each_supported_current_core_revision_once_even_without_a_daemon(self):
        result = self.invoke("--issue", "524", "--base", "HEAD")
        self.assertEqual(result.returncode, 2, result.stderr)
        report = json.loads(result.stdout)
        self.assertEqual(report, json.loads((self.out / "summary.json").read_bytes()))
        self.assertEqual(report["issue"], 524)
        self.assertEqual(report["baseline"], report["revision"])
        self.assertFalse(report["complete"] or report["failed"])
        self.assertEqual(report["live"], {"L2": "unmeasured", "L3": "unmeasured"})
        registry = catalog.executors()
        expected = {row["id"]: row["revision"] for row in catalog.inventory()
                    if row["suite"] == "Core" and (row["id"], row["revision"]) in registry}
        self.assertEqual({name: row["revision"] for name, row in report["cases"].items()}, expected)
        self.assertEqual(len(expected), 36)
        self.assertEqual(report["excluded"], {})
        self.assertEqual(len(report["groups"]), 12)
        self.assertTrue(all(len(names) == 3 for names in report["groups"].values()))
        self.assertCountEqual([name for names in report["groups"].values() for name in names], expected)
        self.assertEqual(report["observed"], 36)
        self.assertEqual(report["quarantined"], {})
        self.assertEqual(len(report["historical"]), 2)
        self.assertTrue(report["merge_blocked"])
        self.assertEqual(report["expected_checks"], 243)
        self.assertEqual(report["checks"], 0)
        self.assertEqual(report["criteria"], 170)
        self.assertEqual(report["covered"], 0)
        self.assertEqual(set(report["delegation"]), {"success", "partial", "misleading", "interrupted"})
        self.assertEqual(set(report["collaboration"]), {"summary", "suggestion", "original", "ambiguous"})
        for row in report["collaboration"].values():
            self.assertFalse(row["complete"])
            self.assertEqual(row["checks"], 0)
            self.assertEqual(row["unavailable"], ["daemon"])
        for scenario, row in report["delegation"].items():
            self.assertEqual(row["expected_checks"], 8 if scenario == "interrupted" else 7)
            self.assertFalse(row["complete"])
            self.assertEqual(row["unavailable"], ["daemon"])
        for name, row in report["cases"].items():
            self.assertEqual(row["statuses"], ["unavailable"])
            self.assertEqual(row["unavailable"], ["daemon"])
            self.assertEqual(sum(row["missing_checks"].values()), row["expected_checks"])
            self.assertEqual(row["pins"], catalog.load_case(name).pins)
            self.assertTrue(row["unmeasured"])
