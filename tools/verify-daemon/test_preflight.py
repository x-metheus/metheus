import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from unittest.mock import Mock, patch

import preflight
import target_lock


RUNTIME = {"python": "3.11.0", "python_supported": True, "sqlite": "3.45.0", "sqlite_grammar": True}
SYSTEM = {**RUNTIME, "private_loopback": True}


class PreflightTest(unittest.TestCase):
    def mock(self, obj, name, **kwargs):
        change = patch.object(obj, name, **kwargs)
        self.addCleanup(change.stop)
        return change.start()

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name).resolve()
        self.mock(preflight, "__file__", new=str(self.root / "tools/verify-daemon/preflight.py"))
        self.mock(sys, "platform", new="linux")
        self.mock(preflight, "_runtime", return_value=RUNTIME)
        self.which = self.mock(preflight.shutil, "which", side_effect=lambda tool: tool)
        self.policy = self.mock(Path, "read_bytes", return_value=b'{}')
        self.cargo = self.mock(target_lock, 'cargo_target', return_value=self.root / 'target')
        self.network = self.mock(preflight, "_network", return_value="net:[1]")
        self.access = self.mock(os, "access", return_value=True)
        self.ca = self.mock(Path, "is_file", return_value=True)
        self.run = self.mock(subprocess, "run", return_value=subprocess.CompletedProcess([], 0, json.dumps(SYSTEM)))
        env = patch.dict(os.environ, TMPDIR=str(self.root), METHEUS_EVAL_TEST_SECRET="private")
        env.start()
        self.addCleanup(env.stop)

    def report(self, expected, *args):
        with redirect_stdout(io.StringIO()) as output:
            self.assertEqual(preflight.main(list(args)), expected)
        return json.loads(output.getvalue())

    def test_supported_host_checks_system_runtime_inside_private_namespace(self):
        report = self.report(0)
        self.assertEqual(report["info"]["system"], SYSTEM)
        self.assertEqual(report["unavailable"], {})
        self.assertEqual(report["errors"], [])
        self.assertEqual(list(self.root.iterdir()), [])
        command, = self.run.call_args.args
        self.assertEqual(command[:2], ["/usr/bin/bwrap", "--unshare-all"])
        self.assertIn("/usr/bin/python3", command)
        self.assertIn("net:[1]", command)
        self.assertNotIn("--bind", command)
        options = self.run.call_args.kwargs
        self.assertTrue(options["check"])
        self.assertLessEqual(options["timeout"], 10)
        self.assertEqual(options["stdin"], subprocess.DEVNULL)
        self.assertEqual(set(options["env"]), {"HOME", "PATH", "LANG"})

    def test_non_linux_excludes_linux_stages_without_probing_graphical_tools(self):
        for platform in ("darwin", "win32"):
            with self.subTest(platform=platform), patch.object(sys, "platform", platform):
                reasons = self.report(2)["unavailable"]
                self.assertEqual(set(reasons), {"eval-offline", "test-bot-screen-graphical"})
                for reason in reasons.values():
                    self.assertIn("Linux", reason)
        self.which.assert_not_called()
        self.run.assert_not_called()

    def test_missing_graphical_executable_only_blocks_graphical_tests(self):
        for missing in ("Xtigervnc", "openbox", "/usr/bin/openbox", "xdotool", "xdpyinfo", "xmessage",
                        "/usr/lib/chromium/chromium"):
            with self.subTest(missing=missing):
                self.which.side_effect = lambda tool: None if tool == missing else tool
                reasons = self.report(2)["unavailable"]
                self.assertEqual(set(reasons), {"test-bot-screen-graphical"})
                self.assertIn(missing, reasons["test-bot-screen-graphical"])

    def test_chromium_requires_the_repository_policy_as_json(self):
        self.policy.side_effect = [b'{ "a": 1 }', b'{"a":1}']
        self.report(0)
        for installed in (FileNotFoundError(), PermissionError(), b'invalid', b'{"a":2}'):
            with self.subTest(installed=installed):
                self.policy.side_effect = [installed, b'{"a":1}']
                reasons = self.report(2)["unavailable"]
                self.assertIn("/etc/chromium/policies/managed/metheus.json", reasons["test-bot-screen-graphical"])

    def test_evaluation_ci_only_requires_evaluation_prerequisites(self):
        self.report(0, "--eval-only")
        self.which.assert_not_called()
        self.access.side_effect = lambda path, mode: path != preflight.BWRAP
        self.assertIn("eval-offline", self.report(2, "--eval-only")["unavailable"])

    def test_common_failures_take_precedence_over_partial_support(self):
        preflight._runtime.return_value = {**RUNTIME, "python": "3.9.6", "python_supported": False}
        self.access.return_value = False
        report = self.report(1)
        for text in ("3.11", "target", "TMPDIR"):
            self.assertIn(text, " ".join(report["errors"]))
        self.assertIn("eval-offline", report["unavailable"])

    def test_existing_target_must_be_a_writable_directory(self):
        target = self.root / "target"
        target.touch()
        self.assertIn("target", self.report(1)["errors"][0])
        target.unlink()
        target.mkdir()
        self.access.side_effect = lambda path, mode: path != target
        self.assertIn("target", self.report(1)["errors"][0])

    def test_cargo_override_must_support_directory_creation(self):
        self.cargo.return_value = self.root / 'lane' / 'target'
        self.report(0)
        (self.root / 'lane').touch()
        self.assertIn('Cargo target', self.report(1)['errors'][0])
        self.cargo.side_effect = FileNotFoundError()
        self.assertIn('metadata', self.report(1)['errors'][0])

    def test_inaccessible_directory_metadata_is_a_common_failure(self):
        with patch.object(Path, "is_dir", side_effect=PermissionError()):
            errors = self.report(1)["errors"]
        self.assertEqual(len(errors), 2)
        self.assertIn("target", errors[0])
        self.assertIn("TMPDIR", errors[1])

    def test_missing_temp_path_is_not_created(self):
        with patch.dict(os.environ, TMPDIR=str(self.root / "missing")):
            self.assertIn("TMPDIR", self.report(1)["errors"][0])
        self.assertEqual(list(self.root.iterdir()), [])

    def test_wal_or_lock_failure_points_to_the_actual_temp_directory(self):
        with patch.object(preflight, '_sqlite_storage', return_value=False):
            report = self.report(2)
        self.assertEqual(report['info']['executable'], sys.executable)
        self.assertIn(str(self.root), report['unavailable']['eval-check'])
        self.assertIn('TMPDIR', report['unavailable']['eval-offline'])

    def test_incompatible_verification_sqlite_blocks_both_evaluation_stages(self):
        preflight._runtime.return_value = {**RUNTIME, "sqlite_grammar": False}
        reasons = self.report(2)["unavailable"]
        self.assertEqual(set(reasons), {"eval-check", "eval-offline"})
        self.assertIn("ORDER BY", reasons["eval-check"])

    def test_missing_linux_prerequisites_do_not_start_worker(self):
        for missing in (preflight.BWRAP, preflight.PYTHON, preflight.CA):
            with self.subTest(missing=missing):
                self.access.side_effect = lambda path, mode: path != missing
                self.assertIn(missing, self.report(2)["unavailable"]["eval-offline"])
        self.ca.return_value = False
        self.access.return_value = True
        self.access.side_effect = None
        self.assertIn(preflight.CA, self.report(2)["unavailable"]["eval-offline"])
        self.run.assert_not_called()

    def test_failed_isolation_never_retries_outside_bubblewrap(self):
        for error in (PermissionError(), subprocess.CalledProcessError(1, []), subprocess.TimeoutExpired([], 10)):
            with self.subTest(error=error):
                self.run.reset_mock()
                self.run.side_effect = error
                self.assertIn("bwrap", self.report(2)["unavailable"]["eval-offline"])
                self.run.assert_called_once()
                self.assertEqual(self.run.call_args.args[0][0], "/usr/bin/bwrap")
        self.network.side_effect = PermissionError()
        self.run.reset_mock()
        self.assertIn("namespace", self.report(2)["unavailable"]["eval-offline"])
        self.run.assert_not_called()

    def test_worker_must_confirm_isolation_python_and_sqlite(self):
        for response, reason in (("", "namespace"), ("{}", "namespace"),
                                 (json.dumps({**SYSTEM, "private_loopback": False}), "loopback"),
                                 (json.dumps({**SYSTEM, "python_supported": False}), "3.11"),
                                 (json.dumps({**SYSTEM, "sqlite_grammar": False}), "SQLite")):
            with self.subTest(response=response):
                self.run.return_value.stdout = response
                reasons = self.report(2)["unavailable"]
                self.assertEqual(set(reasons), {"eval-offline"})
                self.assertIn(reason, reasons["eval-offline"])


class RuntimeTest(unittest.TestCase):
    def test_sqlite_support_depends_on_executing_schema_grammar(self):
        sqlite = Mock(sqlite_version="3.45.0", Error=RuntimeError)
        db = sqlite.connect.return_value
        with patch.dict(sys.modules, sqlite3=sqlite), patch.object(sys, "version_info", (3, 11, 0)):
            self.assertEqual(preflight._runtime(), RUNTIME)
            sqlite.connect.assert_called_once_with(":memory:")
            query, = db.execute.call_args.args
            self.assertIn("json_group_array", query)
            self.assertIn("ORDER BY rowid", query)
            self.assertIn("->>", query)
            db.execute.side_effect = RuntimeError("syntax error")
            self.assertFalse(preflight._runtime()["sqlite_grammar"])
        with patch.dict(sys.modules, sqlite3=None), patch.object(sys, "version_info", (3, 9, 6)):
            info = preflight._runtime()
            self.assertFalse(info["python_supported"])
            self.assertFalse(info["sqlite_grammar"])

    def test_worker_requires_a_different_namespace_and_only_loopback(self):
        for net, interfaces, expected in (("host", [(1, "lo")], False), ("private", [(1, "lo"), (2, "eth0")], False),
                                          ("private", [(1, "lo")], True)):
            with self.subTest(net=net, interfaces=interfaces), patch.object(sys, "argv", ["-c", "host"]), \
                    patch.object(preflight, "_runtime", return_value=RUNTIME.copy()), \
                    patch.object(preflight, "_network", return_value=net), \
                    patch.object(preflight.socket, "if_nameindex", return_value=interfaces), \
                    redirect_stdout(io.StringIO()) as output:
                preflight._worker()
                self.assertIs(json.loads(output.getvalue())["private_loopback"], expected)


if __name__ == "__main__":
    unittest.main()
