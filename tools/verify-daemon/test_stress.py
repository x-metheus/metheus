import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


SCRIPT = Path(__file__).with_name("stress.py").resolve()


class StressTest(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=SCRIPT.parent)
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)

    def stress(self, *args, env=os.environ):
        return subprocess.run(
            [sys.executable, "-B", SCRIPT, *args], cwd=self.root, capture_output=True, text=True,
            env=dict(env, PRIVATE_TOKEN="do-not-log", RUST_BACKTRACE="0"),
        )

    def report(self):
        summary, = self.root.glob("target/test-stress/*/summary.json")
        if os.name == "posix":
            for path in [summary.parent, *summary.parent.iterdir()]:
                self.assertEqual(path.stat().st_mode & 0o077, 0)
        return summary.parent, json.loads(summary.read_text(encoding="utf-8"))

    @unittest.skipUnless(shutil.which("cargo"), "Cargo is optional in docs-and-tools CI")
    def test_exact_cargo_test_logs_the_test_binary_and_rejects_zero_matches(self):
        (self.root / "Cargo.toml").write_text(
            '[workspace]\n[package]\nname="fixture"\nversion="0.0.0"\nedition="2021"\n'
        )
        (self.root / "src").mkdir()
        (self.root / "src/lib.rs").write_text(
            '#[test] fn chosen() {}\n#[test] fn chosen_too() { panic!("unexpected test") }\n'
        )
        env = dict(os.environ, CARGO_TARGET_DIR=str(self.root / "target"), CARGO_NET_OFFLINE="true")
        subprocess.run(["cargo", "generate-lockfile"], cwd=self.root, env=env, check=True)
        args = ["--repeat", "2", "-p", "fixture", "--lib", "--exact"]
        result = self.stress(*args, "chosen", env=env)
        self.assertEqual(result.returncode, 0, result.stderr)
        directory, report = self.report()
        self.assertEqual(len(report["runs"]), 2)
        for run in report["runs"]:
            self.assertIn("test chosen ... ok", (directory / run["log"]).read_text())
            binary = Path(run["executable"])
            self.assertTrue(binary.name.startswith("fixture-"))
            self.assertEqual(run["sha256"], hashlib.sha256(binary.read_bytes()).hexdigest())
        missing = self.stress(*args, "chos", env=env)
        self.assertNotEqual(missing.returncode, 0)
        self.assertIn("expected one passing test", missing.stdout)

    def test_invalid_or_ambiguous_commands_are_rejected_before_launch(self):
        for args in [("--repeat", "0", "--", sys.executable), ("--repeat", "1"),
                     ("--repeat", "1", "--exact", "chosen", "--", sys.executable),
                     ("--repeat", "1", "--exact", "chosen", "-p", "package")]:
            with self.subTest(args=args):
                self.assertEqual(self.stress(*args).returncode, 2)
        self.assertFalse((self.root / "target").exists())

    def test_missing_executable_leaves_failure_evidence_for_each_attempt(self):
        result = self.stress("--repeat", "2", "--", "./missing-test")
        self.assertNotEqual(result.returncode, 0)
        directory, report = self.report()
        self.assertEqual([run["status"] for run in report["runs"]], ["failed", "failed"])
        for run in report["runs"]:
            self.assertIn("missing-test", (directory / run["log"]).read_text())

    def test_real_argv_repeats_and_preserves_first_failure_and_diagnostics(self):
        child = """
import os, pathlib, sys
print(sys.argv[1], os.environ['RUST_BACKTRACE'], file=sys.stderr)
if not pathlib.Path('marker').exists():
    pathlib.Path('marker').touch()
    raise SystemExit(17)
"""
        result = self.stress("--repeat", "2", "--", sys.executable, "-c", child, "a; $(echo b)")
        self.assertNotEqual(result.returncode, 0)
        directory, report = self.report()
        self.assertIn(str(directory), result.stdout)
        self.assertEqual(report["status"], "failed")
        self.assertNotIn("do-not-log", json.dumps(report))
        self.assertEqual(report["environment"]["RUST_BACKTRACE"], "1")
        self.assertEqual([run["exit_code"] for run in report["runs"]], [17, 0])
        for run in report["runs"]:
            self.assertGreater(run["seconds"], 0)
            self.assertEqual(run["sha256"], hashlib.sha256(Path(sys.executable).read_bytes()).hexdigest())
            self.assertIn("a; $(echo b) 1", (directory / run["log"]).read_text())
