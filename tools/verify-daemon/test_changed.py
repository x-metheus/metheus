from pathlib import Path
import shlex
import subprocess
import sys
import tempfile
import unittest


SCRIPT = Path(__file__).with_name("changed.py").resolve()


class QuickChecksTest(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.git("init", "-q")
        self.git("config", "user.email", "fixture@example.org")
        self.git("config", "user.name", "Fixture")
        self.git("commit", "-qm", "base", "--allow-empty")

    def git(self, *args):
        subprocess.run(["git", "-c", "commit.gpgSign=false", *args], cwd=self.root, check=True)

    def write(self, path, text=""):
        file = self.root / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text, encoding="utf-8")

    def changed(self, *args):
        return subprocess.run([sys.executable, "-B", SCRIPT, *args], cwd=self.root,
                              capture_output=True, text=True)

    def dry_run(self, *args):
        result = self.changed("--dry-run", *args)
        self.assertEqual(result.returncode, 0, result.stderr)
        return [shlex.split(line) for line in result.stdout.splitlines()]

    def test_clean_tree_skips_checks_and_a_failed_real_check_stops_the_run(self):
        self.write(".gitignore", "ignored/\n")
        self.git("add", ".")
        self.git("commit", "-qm", "ignore scratch")
        self.write("ignored/file")
        self.assertEqual(self.dry_run(), [])
        self.assertNotEqual(self.changed("--base", "missing", "--dry-run").returncode, 0)
        self.write("tools/repo-invariants/check.py", "print('failed invariant')\nraise SystemExit(7)")
        self.write("tools/verify-daemon/test_next.py")
        result = self.changed()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("failed invariant", result.stdout)
        self.assertNotIn("unittest", result.stdout)

    def test_generated_contracts_check_both_snapshots_and_diff_without_regenerating(self):
        self.write("apps/metheus/src/lib/generated/daemonApi.ts")
        self.write("apps/metheus/tests/helpers/conversation-snapshot-wire.ts")
        commands = self.dry_run()
        self.assertEqual([cmd for cmd in commands if cmd[0] in ("cargo", "git")], [
            ["cargo", "test", "--locked", "-p", "metheus", "--bins", "tauri_bindings_match_the_checked_in_typescript"],
            ["cargo", "test", "--locked", "-p", "metheus-agent-daemon", "--bins", "daemon_api"],
            ["git", "diff", "--exit-code", "HEAD", "--", "apps/metheus/src/lib/generated",
             "apps/metheus/tests/helpers/conversation-snapshot-wire.ts"],
        ])
        self.assertNotIn("verify-pr", sum(commands, []))

    def test_non_desktop_typescript_uses_owning_package_checks(self):
        self.write('tools/release/tests/build-config.test.ts')
        self.write('packages/avatar/test/appearance.test.ts')
        self.write('apps/avatar-playground/src/Example.tsx')
        selected = self.dry_run()
        self.assertIn(['bun', '--cwd=tools/release', 'run', 'typecheck'], selected)
        self.assertIn(['bun', 'test', '--cwd=tools/release', './tests/build-config.test.ts'], selected)
        self.assertIn(['bun', '--cwd=packages/avatar', 'run', 'build'], selected)
        self.assertIn(['bun', 'test', '--cwd=packages/avatar', './test/appearance.test.ts', '--timeout', '30000'], selected)
        self.assertIn(['bun', '--cwd=apps/avatar-playground', 'run', 'build'], selected)

    def test_extensionless_and_directory_imports_select_the_related_tests(self):
        self.write('packages/avatar/test/voxel.test.ts', 'import { catalog } from "../src/catalog";')
        self.write('packages/avatar/test/state.test.ts', 'import { state } from "../src";')
        self.write('tools/release/tests/notices.test.ts', 'import { desktopNotices } from "../notices";')
        self.git('add', '.')
        self.git('commit', '-qm', 'tests')
        self.write('packages/avatar/src/catalog.ts')
        self.write('packages/avatar/src/index.tsx')
        self.write('tools/release/notices.ts')
        selected = self.dry_run()
        self.assertIn(['bun', 'test', '--cwd=packages/avatar', './test/state.test.ts', './test/voxel.test.ts',
                       '--timeout', '30000'], selected)
        self.assertIn(['bun', 'test', '--cwd=tools/release', './tests/notices.test.ts'], selected)

    def test_tooling_and_ci_use_existing_offline_checks_once(self):
        self.write("tools/product-eval/cases.py")
        self.write("tools/product-eval/test_cases.py")
        self.write("tools/memory-eval/measure.py")
        self.write("tools/reply-baseline/report.py")
        self.write(".github/workflows/ci-product-eval.yml")
        self.write("mise.toml")
        self.write("tools/verify-daemon/test_verify.py")
        commands = self.dry_run()
        self.assertCountEqual(commands, [
            [sys.executable, "-B", "tools/repo-invariants/check.py", "--group", "static"],
            ["mise", "run", "eval-check"],
            *[[sys.executable, "-B", "-m", "unittest", "discover", "-s", "tools/" + tool]
              for tool in ("verify-daemon", "memory-eval", "reply-baseline")],
        ])

    def test_rust_units_and_integration_targets_are_grouped_by_workspace_member(self):
        self.write("Cargo.toml", '[workspace]\nmembers=["crates/agent", "apps/agent-daemon"]')
        self.write("crates/agent/Cargo.toml", '[package]\nname="metheus-agent"')
        self.write("crates/agent/src/lib.rs")
        self.write("apps/agent-daemon/Cargo.toml", '[package]\nname="metheus-agent-daemon"')
        self.write("apps/agent-daemon/src/main.rs")
        self.write("apps/agent-daemon/tests/conversation.rs")
        self.git("add", ".")
        self.git("commit", "-qm", "workspace")
        self.write("crates/agent/src/first.rs")
        self.write("crates/agent/src/second.rs")
        self.write("apps/agent-daemon/tests/conversation/turn.rs")
        self.write("apps/agent-daemon/tests/conversation/store.rs")
        commands = [cmd for cmd in self.dry_run() if cmd[0] == "cargo"]
        self.assertCountEqual(commands, [
            ["cargo", "test", "--locked", "-p", "metheus-agent", "--lib"],
            ["cargo", "test", "--locked", "-p", "metheus-agent-daemon", "--test", "conversation"],
        ])

    def test_base_plus_worktree_selects_related_and_changed_bun_tests_once(self):
        self.write("apps/metheus/tests/preview.test.tsx", 'import View from "../src/Preview.tsx"')
        self.write("apps/metheus/tests/unrelated.test.ts")
        self.git("add", ".")
        self.git("commit", "-qm", "tests")
        self.write("apps/metheus/src/Preview.tsx")
        self.git("add", ".")
        self.git("commit", "-qm", "component")
        self.write("apps/metheus/tests/staged.test.ts")
        self.git("add", ".")
        self.write("apps/metheus/tests/new test.test.ts")
        self.write("apps/metheus/tests/unrelated.test.ts", "// changed")
        commands = self.dry_run("--base", "HEAD~1")
        self.assertEqual(commands.count(["bun", "--cwd=apps/metheus", "run", "typecheck"]), 1)
        tests, = [cmd for cmd in commands if cmd[:2] == ["bun", "test"]]
        self.assertEqual(tests[2:], ["--cwd=apps/metheus", "./tests/new test.test.ts",
                                     "./tests/preview.test.tsx", "./tests/staged.test.ts",
                                     "./tests/unrelated.test.ts"])
        self.assertNotIn("./tests/preview.test.tsx", sum(self.dry_run(), []))
