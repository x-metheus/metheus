"""Check offline evaluation wiring in the GitHub Actions workflow."""

import os
from pathlib import Path
import subprocess
import textwrap
import tomllib
import unittest


class WorkflowTest(unittest.TestCase):
    def setUp(self):
        self.root = Path(__file__).resolve().parents[2]
        self.workflow = (self.root / ".github/workflows/checks.yml").read_text()
        self.daemon = self.workflow.split("\n  agent-daemon:\n")[1].split("\n  rig-acl:")[0]

    @unittest.skipUnless(os.name == "posix", "checks runs on Ubuntu")
    def test_daemon_checks_private_namespaces_before_testing(self):
        setup = self.daemon.split("Install Bubblewrap", 1)[1].split("run: |\n", 1)[1].split("\n      - ", 1)[0]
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

    def test_planned_jobs_run_lightweight_validation_and_clean_daemon_replay(self):
        triggers = self.workflow.split("  workflow_dispatch:", 1)[0]
        self.assertNotIn("paths:", triggers)
        self.assertNotIn("paths-ignore:", triggers)
        self.assertIn("tools/ci-plan/plan.py plan", self.workflow)
        self.assertIn("needs.changes.outputs.agent_daemon == 'true'", self.daemon)
        # The event base may be many commits behind the checked-out revision.
        checkout = self.daemon.split("uses: actions/checkout@", 1)[1].split("\n      - ", 1)[0]
        self.assertIn("fetch-depth: 0", checkout)
        self.assertIn("METHEUS_EVAL_BASE: ${{ github.event.pull_request.base.sha || github.sha }}", self.daemon)
        replay = self.daemon.index("mise run eval-offline -- --require-clean")
        self.assertLess(self.daemon.index("install -y bubblewrap"), replay)
        self.assertLess(self.daemon.index("cargo build --locked -p metheus-agent-daemon"), replay)
        tooling = self.workflow.split("\n  tools-python:\n")[1].split("\n  ci-summary:")[0]
        self.assertIn("needs.changes.outputs.tools_python == 'true'", tooling)
        tasks = tomllib.loads((self.root / "mise.toml").read_text())["tasks"]
        self.assertIn(tasks["eval-check"]["run"], tooling)
        self.assertNotIn("eval-offline", tooling)
        self.assertNotIn("eval-study", self.workflow)
