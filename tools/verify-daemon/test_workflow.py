"""Exercise the actual checks workflow selector with a case-only change."""

from fnmatch import fnmatchcase
import os
from pathlib import Path
import re
import subprocess
import textwrap
import unittest


class WorkflowTest(unittest.TestCase):
    @unittest.skipUnless(os.name == "posix", "checks runs on Ubuntu")
    def test_case_only_change_selects_tooling_and_scripted_daemon(self):
        workflow = (Path(__file__).resolve().parents[2] / ".github/workflows/checks.yml").read_text()
        paths = workflow.split("    paths:\n", 1)[1].split("  workflow_dispatch:", 1)[0]
        patterns = re.findall(r"- '([^']+)'", paths)
        selector = workflow.split("          echo \"Changed files:\"", 1)[1].split("\n  rig-acl:", 1)[0]
        for path in ("tools/product-eval/catalog/conversation.feeling/rubric-v1.json",
                     "tools/product-eval/cases_conversation.py", "tools/memory-eval/evaluate.py"):
            with self.subTest(path=path):
                self.assertTrue(any(fnmatchcase(path, pattern) for pattern in patterns))
                result = subprocess.check_output(["bash", "-eu", "-c", textwrap.dedent(selector)], text=True,
                                                 env=dict(os.environ, changed=path, GITHUB_OUTPUT="/dev/stdout"))
                self.assertEqual({line for line in result.splitlines() if line.endswith("=true")},
                                 {"tooling=true", "agent_daemon=true"})
        daemon = workflow.split("\n  agent-daemon:\n")[1].split("\n  windows-check:")[0]
        # The event base may be many commits behind the checked-out revision.
        checkout = daemon.split("uses: actions/checkout@", 1)[1].split("\n      - ", 1)[0]
        self.assertIn("fetch-depth: 0", checkout)
        self.assertIn("METHEUS_EVAL_BASE: ${{ github.event.pull_request.base.sha || github.sha }}", daemon)
        self.assertLess(daemon.index("apt-get install -y bubblewrap"), daemon.index("mise run eval-offline"))
        self.assertLess(daemon.index("cargo build --locked -p metheus-agent-daemon"),
                        daemon.index("mise run eval-offline"))
        self.assertIn("mise run eval-check", workflow.split("\n  tooling:\n")[1])
        self.assertNotIn("eval-study", workflow)
