import io
from pathlib import Path
import subprocess
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import MagicMock, patch

import evaluate


class DaemonStartupTest(unittest.TestCase):
    def test_rejected_address_reaps_the_child_without_sending_settings(self):
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            cfg = SimpleNamespace(daemon=home / "fixture-daemon", recall_model=None, **dict.fromkeys(evaluate.POLICY))
            process = MagicMock()
            process.__enter__.return_value = process
            process.stdout = io.StringIO("LISTENING http://127.0.0.1:12345@outside.invalid\n")
            process.wait.side_effect = [subprocess.TimeoutExpired("fixture", 5), -9]
            observed = []
            with patch.object(subprocess, "Popen", return_value=process), patch.object(evaluate, "post") as settings:
                with self.assertRaisesRegex(RuntimeError, "loopback"):
                    with evaluate.daemon(cfg, {"model": "fixture-model"}, SimpleNamespace(server_port=12346), home,
                                         observe=lambda kind, value: observed.append((kind, value))):
                        self.fail("invalid readiness must prevent dispatch")
            settings.assert_not_called()
            process.kill.assert_called_once()
            self.assertEqual(observed, [("daemon_stopped", True)])
            self.assertEqual(process.wait.call_args.kwargs, {"timeout": 5})

    def test_each_sample_starts_directly_in_an_isolated_daemon_home(self):
        for with_recall in (False, True):
            with self.subTest(with_recall=with_recall), tempfile.TemporaryDirectory() as directory:
                home = Path(directory).resolve()
                binary = home / "fixture-daemon"
                recall_model = home / "assets" if with_recall else None
                cfg = SimpleNamespace(daemon=binary, recall_model=recall_model, **dict.fromkeys(evaluate.POLICY))
                daemon_home = home / ".metheus"
                process = MagicMock()
                process.__enter__.return_value = process
                base = "http://127.0.0.1:12345"
                process.stdout = io.StringIO(f"LISTENING {base}\n")

                def start(args, *, env, stdout, text):
                    self.assertEqual(args, [str(binary), "--file-logs"])
                    self.assertEqual(env["HOME"], str(home))
                    self.assertEqual(env["USERPROFILE"], str(home))
                    self.assertEqual(env["OPENAI_BASE_URL"], "http://127.0.0.1:12346/v1")
                    self.assertNotIn("OPENAI_API_KEY", env)
                    self.assertNotIn("METHEUS_AGENT_MODEL", env)
                    self.assertEqual(env.get("METHEUS_AGENT_RECALL_MODEL_DIR"), str(recall_model) if with_recall else None)
                    config = (daemon_home / "config.toml").read_text(encoding="utf-8")
                    self.assertEqual(config, "listen_port = 0\nself_update = false\nhost_tools_enabled = true\n")
                    (daemon_home / "settings-token").write_text("fixture-token\n", encoding="utf-8")
                    self.assertEqual(stdout, subprocess.PIPE)
                    self.assertTrue(text)
                    return process

                with (patch.object(subprocess, "run") as run, patch.object(subprocess, "Popen", side_effect=start),
                      patch.object(evaluate, "post") as settings):
                    workload = {"model": "fixture-model", "tool_steps": ["fixture tool"]}
                    provider = SimpleNamespace(server_port=12346)
                    with evaluate.daemon(cfg, workload, provider, home) as running:
                        self.assertEqual(running, (base, "fixture-token", daemon_home))
                        settings.assert_called_once_with(base + "/settings", {
                            "provider": "openai", "model": "fixture-model", "apiKey": evaluate.LOOPBACK_KEY,
                        }, "fixture-token", "PUT")
                    run.assert_not_called()
                    process.terminate.assert_called_once()
