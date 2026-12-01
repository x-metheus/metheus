import io
from pathlib import Path
import subprocess
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import MagicMock, patch

import evaluate


class DaemonStartupTest(unittest.TestCase):
    def test_current_and_historical_binaries_start_in_isolated_homes(self):
        for legacy in (False, True):
            with self.subTest(legacy=legacy), tempfile.TemporaryDirectory() as directory:
                home = Path(directory).resolve()
                binary = home / "fixture-daemon"
                daemon_home = home / ("daemon" if legacy else ".metheus")
                token_path = daemon_home / ("secrets/settings-token" if legacy else "settings-token")
                command = [str(binary)]
                if legacy:
                    command += ["--instance-root", str(daemon_home)]
                cfg = SimpleNamespace(daemon=binary, legacy_daemon_env=legacy, recall_model=None,
                                      **dict.fromkeys(evaluate.POLICY))
                process = MagicMock()
                process.__enter__.return_value = process
                process.stdout = io.StringIO("LISTENING http://127.0.0.1:12345\n")

                def initialize(args, **kwargs):
                    self.assertEqual(args, [*command, "--init"])
                    self.assertEqual(kwargs["env"]["HOME"], str(home))
                    token_path.parent.mkdir(parents=True)

                def start(args, *, env, stdout, text):
                    self.assertEqual(args, [*command, "--file-logs"])
                    self.assertEqual(env["HOME"], str(home))
                    self.assertEqual(env["USERPROFILE"], str(home))
                    model_var = "OMARCHY_AGENT_MODEL" if legacy else "METHEUS_AGENT_MODEL"
                    self.assertEqual(env[model_var], "fixture-model")
                    config = (daemon_home / "config.toml").read_text(encoding="utf-8")
                    self.assertIn("listen_port = 0\n", config)
                    self.assertIn("host_tools_enabled = true\n", config)
                    self.assertEqual("layout_version" in config, legacy)
                    token_path.write_text("fixture-token\n", encoding="utf-8")
                    self.assertEqual(stdout, subprocess.PIPE)
                    self.assertTrue(text)
                    return process

                with patch.object(subprocess, "run", side_effect=initialize) as init, \
                     patch.object(subprocess, "Popen", side_effect=start):
                    workload = {"model": "fixture-model", "tool_steps": ["fixture tool"]}
                    provider = SimpleNamespace(server_port=12346)
                    with evaluate.daemon(cfg, workload, provider, home) as running:
                        self.assertEqual(running, ("http://127.0.0.1:12345", "fixture-token", daemon_home))
                    self.assertEqual(init.call_count, int(legacy))
                    process.terminate.assert_called_once()
