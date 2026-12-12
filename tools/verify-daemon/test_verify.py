import io
import json
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import patch

import verify


def command(output, code=0):
    return [sys.executable, "-c", f"print({output!r}); raise SystemExit({code})"]


class VerificationTest(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.directory = Path(folder.name)

    def run_checks(self, *checks):
        with patch.object(verify, "checks", return_value=checks), redirect_stdout(io.StringIO()):
            with redirect_stderr(io.StringIO()) as errors:
                code = verify.verify(self.directory, "abc123", True)
        report = json.loads((self.directory / "summary.json").read_text(encoding="utf-8"))
        self.assertEqual(report["revision"], "abc123")
        self.assertTrue(report["dirty"])
        return code, report, errors.getvalue()

    def test_counts_each_binary_once_and_keeps_suites_separate(self):
        first = "test result: ok. 5 passed; 0 failed; 2 ignored; 0 measured; 0 filtered out"
        second = "test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out"
        code, report, _ = self.run_checks(
            ("test-daemon-fast", command(f"running 7 tests\n{first}\n{second}")),
            ("test-daemon-default", command(second)),
        )
        self.assertEqual(code, 0)
        self.assertEqual(report["status"], "passed")
        fast = report["checks"]["test-daemon-fast"]
        self.assertEqual((fast["passed"], fast["failed"], fast["ignored"]), (12, 0, 2))
        self.assertEqual(report["checks"]["test-daemon-default"]["passed"], 7)

    def test_failure_preserves_output_and_stops_before_the_next_check(self):
        failure = "src/lib.rs:42: assertion failed\ntest result: FAILED. 2 passed; 1 failed; 0 ignored;"
        code, report, errors = self.run_checks(
            ("test-daemon-fast", command(failure, 101)), ("docs", command("unused"))
        )
        self.assertNotEqual(code, 0)
        self.assertEqual(report["status"], "failed")
        self.assertNotIn("docs", report["checks"])
        check = report["checks"]["test-daemon-fast"]
        self.assertEqual((check["exit_code"], check["failed"]), (101, 1))
        self.assertIn(failure, (self.directory / check["log"]).read_text(encoding="utf-8"))
        self.assertIn("src/lib.rs:42", errors)

    def test_successful_command_without_a_matching_test_fails_verification(self):
        code, report, _ = self.run_checks(
            ("test-daemon-fast", command("test result: ok. 0 passed; 0 failed; 0 ignored;")),
        )
        self.assertNotEqual(code, 0)
        self.assertEqual(report["checks"]["test-daemon-fast"]["status"], "failed")
