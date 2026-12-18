import hashlib
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import patch

import eval_check
import target_lock
import verify


def command(output, code=0):
    return [sys.executable, "-c", f"print({output!r}); raise SystemExit({code})"]


class VerificationTest(unittest.TestCase):
    require_loopback = False
    retain = None

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.directory = Path(folder.name).resolve()

    def run_checks(self, *checks, end=("abc123", True)):
        with patch.object(verify, "checks", return_value=checks), redirect_stdout(io.StringIO()):
            with patch.object(verify, "checkout", return_value=end), redirect_stderr(io.StringIO()) as errors:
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

    def test_nested_launcher_result_is_not_an_extra_workspace_suite(self):
        output = """     Running unittests src/main.rs (target/debug/deps/metheus)
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 156 filtered out;
test result: ok. 156 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out;
     Running tests/conversation.rs (target/debug/deps/conversation)
test result: ok. 2 passed; 0 failed; 0 ignored;
   Doc-tests metheus
test result: ok. 3 passed; 0 failed; 0 ignored;"""
        counts = verify.test_counts(output.splitlines(), "test-workspace")
        self.assertEqual(counts, {"passed": 161, "failed": 0, "ignored": 1})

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

    def test_workspace_runs_bindings_once_and_checks_the_generated_diff(self):
        plan = dict(verify.checks("pr"))
        self.assertNotIn("gen-types", plan)
        executor = "metheus-bot-screen-executor"
        self.assertEqual(plan["test-workspace"], (
            ["cargo", "test", "--workspace", "--locked", "--exclude", executor],
            ["cargo", "test", "--locked", "-p", executor, "--bins"],
        ))
        self.assertEqual(plan["test-bot-screen-graphical"], [
            "cargo", "test", "--locked", "-p", executor, "--test", "graphical", "--", "--test-threads=1",
        ])
        self.assertLess(list(plan).index("test-workspace"), list(plan).index("generated-diff"))
        self.assertIn("--exit-code", plan["generated-diff"])
        self.assertIn("apps/metheus/src/lib/generated", plan["generated-diff"])
        self.assertIn("apps/metheus/tests/helpers/conversation-snapshot-wire.ts", plan["generated-diff"])

    def build_fixture(self):
        binary = self.directory / "metheus-agent-daemon"
        binary.write_bytes(b"synthetic build")
        binary.chmod(0o700)
        artifact = dict(reason="compiler-artifact", target=dict(name="metheus-agent-daemon", kind=["bin"]),
                        executable=str(binary))
        return binary, ("build-eval-daemon", command(json.dumps(artifact)))

    def test_pr_ignores_an_inherited_daemon_and_rechecks_cargo_artifact_on_retry(self):
        binary, build = self.build_fixture()
        probe = [sys.executable, "-c", "import os,sys; print(sys.argv[sys.argv.index('--daemon')+1]); "
                 "assert 'METHEUS_EVAL_DAEMON' not in os.environ"]
        with patch.dict(os.environ, METHEUS_EVAL_DAEMON="stale"):
            _, report, _ = self.run_checks(build, ("eval-offline", probe))
        checks = report["checks"]
        self.assertEqual((self.directory / checks["eval-offline"]["log"]).read_text().strip(), str(binary))
        self.assertEqual(checks["build-eval-daemon"]["artifact"]["path"], str(binary))
        report.update(plan="pr", dirty=False, end_dirty=False)
        artifact = checks["build-eval-daemon"]["artifact"]
        checks["eval-offline"].update(status="passed", report="synthetic", reason=None, artifact=artifact, revision="abc123")
        path = self.directory / "summary.json"
        path.write_text(json.dumps(report))
        with patch.object(verify, "offline_result", return_value=dict(revision="abc123", artifact=artifact)):
            reused = verify.resume_checks(path, "abc123", False)
            self.assertEqual(set(reused), set(checks))
            self.assertEqual(reused["eval-offline"]["artifact"]["path"], str(binary))
            checks["eval-offline"]["artifact"] = dict(artifact, sha256="stale")
            path.write_text(json.dumps(report))
            self.assertFalse(verify.resume_checks(path, "abc123", False))
            checks["eval-offline"]["artifact"] = artifact
            path.write_text(json.dumps(report))
        binary.write_bytes(b"stale build")
        with patch.object(verify, "offline_result") as proof:
            self.assertFalse(verify.resume_checks(path, "abc123", False))
            proof.assert_not_called()

    def test_tool_tests_receive_the_pinned_artifact_and_reject_a_replacement(self):
        binary, build = self.build_fixture()
        plan = list(dict(verify.checks('pr')))
        self.assertLess(plan.index('build-eval-daemon'), plan.index('eval-check'))
        artifact = verify.run_check(*build, self.directory)['artifact']
        probe = [sys.executable, '-c', 'import os,sys; assert os.environ["METHEUS_EVAL_DAEMON"] == sys.argv[1]; '
                 'print("Ran 1 test in 0.1s\\n\\nOK")', str(binary)]
        with patch.dict(os.environ, METHEUS_EVAL_DAEMON='stale'):
            self.assertEqual(verify.run_check('eval-check', probe, self.directory, artifact=artifact)['status'], 'passed')
            binary.write_bytes(b'changed')
            self.assertEqual(verify.run_check('eval-check', probe, self.directory, artifact=artifact)['status'], 'failed')

    def test_linux_tool_coverage_rejects_required_skips(self):
        result = unittest.TestResult()
        result.testsRun = 3
        result.skipped.append(('inspect', 'opt-in pinned Inspect environment'))
        self.assertTrue(eval_check.complete(result))
        result.skipped.append(('metering', 'requires the Linux fixture Daemon'))
        with redirect_stderr(io.StringIO()):
            self.assertFalse(eval_check.complete(result))

    def test_pr_builds_before_offline_replay_and_rejects_success_without_evidence(self):
        plan = dict(verify.checks("pr"))
        self.assertLess(list(plan).index("build-eval-daemon"), list(plan).index("eval-offline"))
        self.assertIn("eval-check", plan)
        self.assertFalse(any("eval-study" in args for args in plan.values()))
        _, build = self.build_fixture()
        code, report, _ = self.run_checks(build, ("eval-offline", command('{"complete": true, "planned": 0}')))
        self.assertEqual(code, 1)
        check = report["checks"]["eval-offline"]
        self.assertEqual(check["exit_code"], 0)
        self.assertIn("evidence", check["reason"])

    def test_offline_failure_identifies_rules_even_when_the_suite_prints_a_large_report(self):
        _, build = self.build_fixture()
        failed = dict(complete=True, failed=True, failures=["required outcome"], violations=["forbidden effect"],
                      statuses=["completed"], inputs={"private": "x" * 6000})
        summary = dict(planned=36, observed=36, covered=36, criteria=170, expected_checks=243, checks=243,
                       failed_checks=2, complete=True, failed=True, merge_blocked=True, live={}, owner_disposition=None,
                       revision="abc", baseline="base", issue=491, cases={"early.case": failed}, historical={},
                       delegation={"partial": dict(failed, matched=True)}, padding="private data" * 500)
        probe = [sys.executable, "-c", (
            "import pathlib, sys\n"
            "out = pathlib.Path(sys.argv[sys.argv.index('--out') + 1])\n"
            "out.mkdir()\n"
            "(out / 'summary.json').write_text(sys.argv[1])\n"
            "print(sys.argv[1])\n"
            "sys.exit(1)"
        ), json.dumps(summary)]
        with patch.object(tempfile, "gettempdir", return_value=str(self.directory)):
            code, report, errors = self.run_checks(build, ("eval-offline", probe))
        self.assertEqual(code, 1)
        self.assertEqual(report["checks"]["eval-offline"]["failed_checks"], 2)
        for detail in ("early.case", "required outcome", "forbidden effect"):
            self.assertIn(detail, errors[-4000:])
        for detail in ("private", "partial"):
            self.assertNotIn(detail, errors)

    def test_offline_diagnostic_explains_non_case_failures_without_printing_private_logs(self):
        daemon = self.directory / "daemon"
        daemon.write_bytes(b"original")
        log = self.directory / "offline.log"
        log.write_text("private trial detail")
        report = self.directory / "offline.json"
        report.write_text(json.dumps(dict(planned=36, observed=36, covered=36, criteria=170,
            expected_checks=243, checks=243, failed_checks=0, complete=True, failed=False, merge_blocked=False,
            live={}, owner_disposition=None, revision="abc", baseline="base", issue=491, historical={},
            version=1, dirty=True, end_dirty=True)))
        artifact = {"path": str(daemon), "sha256": hashlib.sha256(daemon.read_bytes()).hexdigest()}
        for expected in ("dirty", "Daemon digest mismatch"):
            result = verify.offline_result(report, log, artifact)
            self.assertEqual(result["status"], "failed")
            self.assertEqual(result["problems"], {})
            diagnostic = verify.offline_diagnostic(result)
            self.assertIn(expected, diagnostic)
            self.assertNotIn("private trial detail", diagnostic)
            daemon.write_bytes(b"changed")

    def test_missing_offline_report_never_copies_private_log_to_ci(self):
        _, build = self.build_fixture()
        code, report, errors = self.run_checks(build, ("eval-offline", command("private raw trial", 1)))
        self.assertEqual(code, 1)
        self.assertIn("offline report", errors)
        self.assertNotIn("private raw trial", errors)
        log = self.directory / report["checks"]["eval-offline"]["log"]
        self.assertIn("private raw trial", log.read_text())

    def test_offline_diagnostic_includes_missing_history_and_unmatched_controls(self):
        missing = {"missing_checks": {"original rule": 1}, "unavailable": ["workspace"]}
        unexpected = {"verdicts": ["pass"]}
        summary = {"cases": {"ok": {"complete": True, "failed": False}},
                   "historical": {"case.v1": dict(missing, complete=False)},
                   "delegation": {"misleading": dict(unexpected, matched=False)},
                   "collaboration": {"original": dict(missing, complete=False)}}
        self.assertEqual(verify.offline_problems(summary),
                         {"case.v1": missing, "cross.delegation.misleading": unexpected,
                          "cross.collaboration.original": missing})

    def test_tooling_requires_runnable_tests_even_if_discovery_exits_zero(self):
        for count, skipped in ((0, 0), (2, 2), (3, 1)):
            with self.subTest(count=count, skipped=skipped):
                output = f"Ran {count} tests in 0.121s\n\nOK (skipped={skipped})"
                code, report, _ = self.run_checks(("eval-check", command(output)))
                self.assertEqual(code, int(count == skipped))
                self.assertEqual(report["checks"]["eval-check"]["passed"], count - skipped)

    def test_lightweight_zero_exit_still_requires_a_successful_result(self):
        for tail in ("", "FAILED (failures=1)", "FAILED (errors=1)"):
            with self.subTest(tail=tail):
                code, _, _ = self.run_checks(("eval-check", command("Ran 3 tests in 1s\n" + tail)))
                self.assertEqual(code, 1)

    def test_lightweight_retry_rejects_a_changed_log_or_invented_test_counts(self):
        stage = verify.run_check("eval-check", command("Ran 3 tests in 1s\n\nOK (skipped=1)"), self.directory)
        report = self.directory / "summary.json"
        data = {"plan": "pr", "status": "passed", "revision": "abc", "end_revision": "abc",
                "dirty": False, "end_dirty": False, "checks": {"eval-check": stage}}
        report.write_text(json.dumps(data))
        self.assertEqual(verify.resume_checks(report, "abc", False)["eval-check"]["passed"], 2)
        stage["passed"] = 3
        report.write_text(json.dumps(data))
        self.assertFalse(verify.resume_checks(report, "abc", False))
        stage["passed"] = 2
        report.write_text(json.dumps(data))
        (self.directory / stage["log"]).write_text("Ran 2 tests in 1s\n\nOK")
        self.assertFalse(verify.resume_checks(report, "abc", False))

    def test_offline_retry_requires_a_retained_report_even_with_an_existing_log(self):
        log = self.directory / "eval-offline.log"
        log.write_text("old output")
        report = self.directory / "summary.json"
        report.write_text(json.dumps({
            "plan": "pr", "status": "passed", "revision": "abc", "end_revision": "abc",
            "dirty": False, "end_dirty": False, "checks": {
                "eval-offline": {"status": "passed", "log": log.name, "report": str(self.directory / "absent")},
            },
        }))
        self.assertFalse(verify.resume_checks(report, "abc", False))

    def test_loopback_is_optional_only_during_discovery(self):
        host = {'errors': [], 'unavailable': {'eval-offline': 'requires private namespaces'}}
        with patch.object(verify.preflight, 'probe', return_value=host), patch.object(target_lock, 'hold') as hold:
            with self.assertRaisesRegex(unittest.SkipTest, 'private namespaces'):
                self.check_loopback_host()
            self.require_loopback = True
            with self.assertRaisesRegex(AssertionError, 'private namespaces'):
                self.check_loopback_host()
            hold.assert_not_called()

    def check_loopback_host(self):
        host = verify.preflight.probe()
        if host['errors']:
            self.fail('; '.join(host['errors']))
        if reason := host['unavailable'].get('eval-offline'):
            if self.require_loopback:
                self.fail(reason)
            self.skipTest(reason)

    def test_mandatory_loopback_also_requires_the_delayed_submission_regression(self):
        import loopback

        artifact = self.directory / "custom" / "debug" / "daemon"

        def run(case):
            if isinstance(case, VerificationTest):
                case.daemon = artifact

        with (patch.dict(os.environ, CARGO_TARGET_DIR=str(self.directory)),
              patch.object(loopback, "run_required", side_effect=run) as required):
            loopback.run()
        self.assertEqual(required.call_count, 2)
        delayed = required.call_args_list[1].args[0]
        self.assertEqual(type(delayed).__name__, "BackstopTest")
        self.assertEqual(delayed.daemon, artifact)

    def test_required_regression_rejects_skips_and_empty_suites(self):
        import loopback

        with redirect_stderr(io.StringIO()):
            for test in (unittest.TestSuite(), unittest.FunctionTestCase(lambda: self.skipTest("no binary"))):
                with self.assertRaises(ValueError):
                    loopback.run_required(test)

    def test_clean_loopback_proof_can_be_reused_only_while_all_evidence_survives(self):
        if not self.require_loopback and not (verify.ROOT / "target/debug/metheus-agent-daemon").is_file():
            self.skipTest("requires a local Cargo Daemon build")
        self.check_loopback_host()
        revision, dirty = verify.checkout()
        if dirty:
            self.skipTest("PR evidence requires a clean checkout")
        stages = [(name, args) for name, args in verify.checks("pr") if name in ("build-eval-daemon", "eval-offline")]
        if not self.require_loopback:
            stages[0][1].append("--offline")
        self.enterContext(target_lock.hold("verifier-loopback"))
        output = io.StringIO()
        with patch.object(verify, "checks", return_value=stages), redirect_stdout(output), redirect_stderr(output), \
                patch.object(tempfile, "gettempdir", return_value=str(self.directory)), \
                patch.dict(os.environ, METHEUS_EVAL_DAEMON="stale"):
            code = verify.verify(self.directory, revision, False, "pr")
        report = self.directory / "summary.json"
        checks = json.loads(report.read_bytes())["checks"]
        if self.retain:
            # Snapshot the original logs and bundles before any destructive negative control.
            shutil.copytree(self.directory, self.retain)
        result = checks.get("eval-offline", {})
        diagnostic = verify.offline_diagnostic(result) if result else output.getvalue()[-4000:]
        self.assertEqual(code, 0, diagnostic)
        self.assertEqual(result["artifact"], checks["build-eval-daemon"]["artifact"])
        self.daemon = Path(result["artifact"]["path"])
        self.assertFalse(result["merge_blocked"])
        self.assertIsNone(result["owner_disposition"])
        self.assertEqual(len(result["historical"]), 2)
        for row in result["historical"].values():
            self.assertTrue(row["complete"])
            self.assertEqual(row["verdicts"], ["pass"])
        self.assertTrue(verify.resume_checks(report, revision, False)["eval-offline"]["reused"])
        self.assertEqual(result["checks"], 243)
        self.assertEqual((result["planned"], result["observed"]), (36, 36))
        path = Path(result["report"])
        log = self.directory / result["log"]
        proof = json.loads(path.read_bytes())
        self.assertEqual(proof["covered"], 36)
        self.assertEqual({key: row["failed_checks"] for key, row in proof["delegation"].items()},
                         {"success": 0, "partial": 1, "misleading": 2, "interrupted": 0})
        self.assertTrue(all(row["matched"] for row in proof["delegation"].values()))
        contacts = proof["collaboration"]
        self.assertEqual({key: row["checks"] for key, row in contacts.items()},
                         {"summary": 7, "suggestion": 7, "original": 6, "ambiguous": 5})
        self.assertTrue(all(row["complete"] and row["verdicts"] == ["pass"] for row in contacts.values()))
        # Recompute verification from each modified report, independently of the outer digest.
        path.chmod(0o600)
        original = path.read_bytes()
        for key, replacement, reason in [("delegation", {}, "inventory"), ("cases", {}, "inventory"),
                                         ("collaboration", {}, "inventory"),
                                         ("collaboration", dict(contacts, summary=contacts["original"]), "summary"),
                                         ("historical", {}, "historical"), ("checks", 0, "coverage"),
                                         ("end_revision", "stale", "revision"), ("baseline", "stale", "baseline"),
                                         ("covered", 35, "coverage"), ("expected_checks", 242, "coverage"),
                                         ("issue", -1, "issue"), ("end_dirty", True, "dirty")]:
            with self.subTest(key=key):
                path.write_text(json.dumps({**proof, key: replacement}))
                rejected = verify.offline_result(path, log, result["artifact"])
                self.assertEqual(rejected["status"], "failed")
                self.assertIn(reason, rejected["reason"])
        path.write_bytes(original)
        saved_log = log.read_bytes()
        log.write_text("truncated")
        self.assertFalse(verify.resume_checks(report, revision, False))
        log.write_bytes(saved_log)
        with patch.dict(os.environ, METHEUS_EVAL_DAEMON=str(log)):
            self.assertTrue(verify.resume_checks(report, revision, False))
        with patch.dict(os.environ, METHEUS_EVAL_ISSUE="1234567"):
            self.assertFalse(verify.resume_checks(report, revision, False))
        source = path.parent / "cross.collaboration.summary/events.jsonl"
        source.rename(source.with_suffix(".missing"))
        self.assertFalse(verify.resume_checks(report, revision, False))
        self.assertIn("Collaboration", verify.offline_result(path, log, result["artifact"])["reason"])
        source.with_suffix(".missing").rename(source)
        evidence = Path(result["report"]).parent / "conversation.feeling/events.jsonl"
        evidence.chmod(0o600)
        evidence.unlink()
        self.assertFalse(verify.resume_checks(report, revision, False))
        diagnostic = verify.offline_diagnostic(verify.offline_result(path, log, result["artifact"]))
        self.assertIn("conversation.feeling", diagnostic)
        self.assertNotIn(str(self.directory), diagnostic)

    def test_workspace_generates_snapshots_only_during_workspace_tests(self):
        probe = [sys.executable, "-c", (
            "import os\n"
            "assert os.environ['UPDATE_TAURI_BINDINGS'] == os.environ['UPDATE_DAEMON_API'] == '1'\n"
            "print('test result: ok. 2 passed; 0 failed; 0 ignored;')"
        )]
        with patch.dict(os.environ, UPDATE_TAURI_BINDINGS="0", UPDATE_DAEMON_API="0"):
            unit = command("test result: ok. 1 passed; 0 failed; 0 ignored;")
            code, report, _ = self.run_checks(("test-workspace", (probe, unit)))
            self.assertEqual(code, 0)
            self.assertEqual(report["checks"]["test-workspace"]["passed"], 3)
            self.assertEqual(os.environ["UPDATE_DAEMON_API"], "0")

    def test_either_workspace_command_can_fail_the_stage(self):
        ok = command("test result: ok. 1 passed; 0 failed; 0 ignored;")
        failed = command("error", 101)
        for steps in ((ok, failed), (failed, ok)):
            with self.subTest(steps=steps):
                code, report, _ = self.run_checks(("test-workspace", steps))
                self.assertEqual(code, 1)
                self.assertEqual(report["checks"]["test-workspace"]["exit_code"], 101)

    def test_graphical_stage_requires_passing_tests(self):
        for passed, expected in ((0, 1), (1, 0)):
            output = f"test result: ok. {passed} passed; 0 failed; 0 ignored;"
            code, report, _ = self.run_checks(("test-bot-screen-graphical", command(output)))
            self.assertEqual(code, expected)
            self.assertEqual(report["checks"]["test-bot-screen-graphical"]["passed"], passed)

    @unittest.skipUnless(os.name == "posix", "Unix-only integration tests")
    def test_ignored_test_guard_requires_one_pass_and_a_successful_cargo_exit(self):
        script = Path(__file__).with_name("test-ignored.sh")
        for count, status in [(0, 0), (1, 1), (1, 0)]:
            with self.subTest(count=count, status=status):
                output = f"test result: ok. {count} passed; 0 failed; 0 ignored;"
                result = subprocess.run([
                    "bash", "-c", f'cargo() {{ echo "{output}"; return {status}; }}; source "$1"',
                    "test", str(script),
                ], capture_output=True)
                self.assertEqual(result.returncode == 0, count == 1 and status == 0)

    def test_bun_counts_passes_skips_and_failures(self):
        code, report, _ = self.run_checks(("desktop-tests", command(" 23 pass\n 2 skip\n 1 fail", 1)))
        self.assertEqual(code, 1)
        result = report["checks"]["desktop-tests"]
        self.assertEqual((result["passed"], result["skipped"], result["failed"]), (23, 2, 1))

    def test_missing_target_group_cannot_hide_behind_another_passing_group(self):
        output = "test host_tools::works ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored;"
        code, report, _ = self.run_checks(("test-execution-targets", command(output)))
        self.assertEqual(code, 1)
        self.assertIn("desktop_tools::", report["checks"]["test-execution-targets"]["reason"])

    def test_revision_change_invalidates_success(self):
        code, report, _ = self.run_checks(("docs", command("ok")), end=("def456", False))
        self.assertEqual(code, 1)
        self.assertEqual(report["end_revision"], "def456")
        self.assertEqual(report["status"], "stale")

    def test_explicit_retry_reuses_only_successful_stages_of_the_same_clean_checkout(self):
        previous = self.directory / "first"
        previous.mkdir()
        checks = [("format", command("ok")), ("docs", command("failed", 1))]
        with patch.object(verify, "checks", return_value=checks), patch.object(
            verify, "checkout", return_value=("abc123", False)
        ), redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
            self.assertEqual(verify.verify(previous, "abc123", False, "pr"), 1)
            report = previous / "summary.json"
            for revision, dirty in [("other", False), ("abc123", True)]:
                with self.assertRaises(ValueError):
                    verify.resume_checks(report, revision, dirty)
            passed = verify.resume_checks(report, "abc123", False)
            self.assertEqual(list(passed), ["format"])
            with patch.object(verify, "run_check", return_value={"status": "passed"}) as run:
                self.assertEqual(verify.verify(self.directory, "abc123", False, "pr", passed), 0)
                run.assert_called_once_with("docs", checks[1][1], self.directory)
            summary = json.loads((self.directory / "summary.json").read_text())
            self.assertEqual(Path(summary["checks"]["format"]["log"]), previous / "format.log")
            (previous / "format.log").unlink()
            self.assertFalse(verify.resume_checks(report, "abc123", False))
