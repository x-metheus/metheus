"""Check offline evaluation wiring in the GitHub Actions workflow."""

import os
from pathlib import Path, PurePosixPath
import subprocess
import textwrap
import tomllib
import unittest


class WorkflowTest(unittest.TestCase):
    def setUp(self):
        self.root = Path(__file__).resolve().parents[2]
        self.workflow = (self.root / ".github/workflows/ci-product-eval.yml").read_text()

    def test_pr_paths_select_evaluations_even_on_drafts(self):
        pr = self.workflow.split("\n  pull_request:\n", 1)[1].split("\n  workflow_dispatch:", 1)[0]
        self.assertIn("\n  workflow_dispatch:\n", self.workflow)
        events, paths = pr.split("    paths:\n")
        for event in ("opened", "synchronize", "reopened", "ready_for_review", "converted_to_draft"):
            self.assertIn(f"      - {event}\n", events)
        self.assertNotRegex(self.workflow, r"(?m)^[\s-]*if:")
        self.assertNotIn("needs:", self.workflow)
        # This workflow uses only literal paths and recursive directory globs.
        patterns = {line.strip().removeprefix("- ").strip("'") for line in paths.splitlines()}
        for pattern in patterns:
            self.assertNotRegex(pattern.removesuffix("/**"), r"[!*?\[]")

        def selected(path):
            return path in patterns or any(f"{parent}/**" in patterns for parent in PurePosixPath(path).parents)

        for path in (
            "tools/product-eval/catalog/conversation.feeling/rubric-v1.json",
            "tools/product-eval/cases_conversation.py", "tools/memory-eval/evaluate.py",
            "tools/verify-daemon/test_workflow.py", "apps/agent-daemon/src/api/events.rs",
            "crates/agent/src/agent/tool_discovery/search.rs", "crates/agent/Cargo.toml", "Cargo.toml",
            "crates/daemon-core/src/store.rs", "crates/protocol/src/conversation.rs",
            ".github/workflows/ci-product-eval.yml",
        ):
            with self.subTest(path=path):
                self.assertTrue(selected(path))
        for path in ("docs/agents/workflow.md", "apps/metheus/src/App.tsx", "packages/avatar/index.ts",
                     "apps/metheus/src/lib/generated/daemonApi.ts", "Cargo.lock", "clippy.toml", "mise.toml",
                     "apps/agent-daemon/tests/conversation.rs"):
            with self.subTest(path=path):
                self.assertFalse(selected(path))

    @unittest.skipUnless(os.name == "posix", "the replay job runs on Ubuntu")
    def test_daemon_checks_private_namespaces_before_testing(self):
        daemon = self.workflow.split("\n  eval-offline:\n")[1]
        setup = daemon.split("Install Bubblewrap", 1)[1].split("run: |\n", 1)[1].split("\n      - ", 1)[0]
        # A broken third-party feed must not block the namespace probe.
        install = textwrap.dedent(setup.split("probe_namespaces()", 1)[0])
        apt = "apt-get -o Dir::Etc::sourcelist=/etc/apt/sources.list.d/ubuntu.sources -o Dir::Etc::sourceparts=-"
        result = subprocess.check_output(["bash", "-eu", "-c", "sudo() { echo \"$*\"; }\n" +
                                          install.replace("/usr/bin/bwrap", "/dev/null")], text=True)
        self.assertEqual(result.splitlines(), [f"{apt} update", f"{apt} install -y bubblewrap"])
        self.assertIn("/usr/bin/bwrap --unshare-all", setup)
        self.assertIn("/usr/bin/bwrap flags=(unconfined)", setup)
        self.assertNotIn("sysctl", setup)
        # Exercise both the ordinary host and a runner where user namespace setup fails.
        for attempts, expected in ((0, 0), (1, 0), (2, 1)):
            with self.subTest(blocked_attempts=attempts):
                script = textwrap.dedent(setup).replace("/usr/bin/bwrap --", "fake_bwrap --")
                script = script.replace("-x /usr/bin/bwrap", "-x /bin/bash")
                stubs = '''
                    fake_bwrap() { (( ++calls > blocked )); }
                    sudo() { [[ $1 == apparmor_parser ]] && grep -q 'userns,' && echo profile; }
                '''
                result = subprocess.run(["bash", "-eu", "-c", stubs + script], capture_output=True, text=True,
                                        env=dict(os.environ, calls="0", blocked=str(attempts)))
                self.assertEqual(result.returncode, expected, result.stderr)
                self.assertEqual(result.stdout.strip(), "profile" if attempts else "")

    def test_lightweight_validation_and_clean_daemon_replay(self):
        self.assertIn("permissions:\n  contents: read\n", self.workflow)
        self.assertNotIn("eval-study", self.workflow)
        self.assertNotIn("continue-on-error", self.workflow)
        tooling, daemon = self.workflow.split("\n  eval-check:\n")[1].split("\n  eval-offline:\n")
        tasks = tomllib.loads((self.root / "mise.toml").read_text())["tasks"]
        self.assertIn(tasks["eval-check"]["run"], tooling)
        self.assertIn("-s tools/verify-daemon -p test_workflow.py", tooling)
        self.assertNotIn("eval-offline", tooling)
        self.assertNotIn("cargo build", tooling)
        self.assertIn("runs-on: ubuntu-24.04", daemon)
        # The event base may be many commits behind the checked-out revision.
        checkout = daemon.split("uses: actions/checkout@", 1)[1].split("\n      - ", 1)[0]
        self.assertIn("fetch-depth: 0", checkout)
        setup, replay = daemon.split("- run: mise run test-verifier-loopback\n")
        self.assertIn("install -y bubblewrap", setup)
        self.assertLess(setup.index("install -y bubblewrap"), setup.index("mise run verify-preflight"))
        self.assertLess(replay.index('test -x target/debug/metheus-agent-daemon'),
                        replay.index('METHEUS_EVAL_DAEMON="$PWD/target/debug/metheus-agent-daemon" python3 -B tools/verify-daemon/eval_check.py'))
        self.assertNotIn("cargo build", daemon)  # The verifier owns the single build.
        self.assertIn("tools/verify-daemon/loopback.py", tasks["test-verifier-loopback"]["run"])
        self.assertIn("--require-clean", (self.root / "tools/verify-daemon/verify.py").read_text())
        self.assertIn("METHEUS_EVAL_BASE: ${{ github.event.pull_request.base.sha || github.sha }}", replay)
