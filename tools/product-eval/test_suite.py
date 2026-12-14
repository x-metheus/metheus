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

import catalog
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
        self.assertEqual(report["impact"], {"group": "conversation"})
        self.assertEqual(report["excluded"]["memory.updated-fact"], "outside requested scope")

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
        self.assertEqual(len(report["excluded"]) + len(expected), 36)
        self.assertEqual(report["observed"], len(expected))
        for name, row in report["cases"].items():
            self.assertEqual(row["statuses"], ["unavailable"])
            self.assertEqual(row["pins"], catalog.load_case(name).pins)
            self.assertTrue(row["unmeasured"])
