"""Issue #517. Exercise only frozen synthetic product plans and saved observations."""

from pathlib import Path
import sys
import tempfile
import time
import unittest

import budget
import contrasts
import evidence
import model_profiles
import plan
import runner
import study
import study_report
from workload import file_digest


DAEMON = runner.default_daemon().resolve()
LINUX_DAEMON = sys.platform == "linux" and DAEMON.is_file()


class Contrasts(unittest.TestCase):
    def activate(self, profile):
        preview = plan.prepare(profile)
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        out = Path(directory.name) / "run"
        summary = study.run(preview, approved=profile, request_sha256=evidence.digest(preview),
                            expires_at=int(time.time()) + 1800, daemon=DAEMON,
                            daemon_sha256=file_digest(DAEMON), out=out)
        return summary, study_report.read(out)

    @unittest.skipUnless(LINUX_DAEMON, "requires the Linux fixture Daemon")
    def test_native_requests_reach_the_meter_and_replay_with_the_same_followups(self):
        profile = contrasts.example_profile(study.example_profile(), "request_language")
        summary, report = self.activate(profile)
        self.assertTrue(summary["complete"], summary)
        self.assertEqual(len(summary["received"]), 27)
        self.assertEqual([pair["both_pass"] for pair in report["comparisons"]], [3, 3])
        self.assertEqual(report["decision"], "abstain")
        self.assertEqual(report["comparisons"][0]["pairs"][0]["languages"], {"zh": "zh", "en": "en"})
        sizes = set()
        for sample in report["samples"].values():
            row = sample["planned"]
            requests = [e for e in sample["events"] if e["kind"] == "request"]
            self.assertEqual([e["user_sha256"] for e in requests], [row["request_sha256"],
                             evidence.digest("把它改成英文，只给我英文版本。"), evidence.digest("再用中文说说你为什么这样改。")])
            observations = [e for e in sample["events"] if e["kind"] == "exposure"]
            self.assertEqual(len(observations), 3)
            first = observations[0]
            sizes.add(first["user_bytes"])
            self.assertEqual(first["user_sha256"], row["request_sha256"])
            self.assertEqual(first["discovery_calls"], 0)
            self.assertEqual(first["tool_calls"], 0)
            self.assertIn("tool_search", first["schemas"])
            self.assertGreater(first["schemas"]["tool_search"]["bytes"], 0)
            self.assertEqual(first["wire_role"], "user")
            self.assertTrue(first["prefix_sha256"])
            self.assertTrue(first["instructions_sha256"])
            self.assertGreater(first["wire_tokens_estimate"], 0)
            self.assertEqual(first["derived_input"], 149999)
            capacity, = [e for e in sample["events"] if e["kind"] == "capacity"]
            self.assertEqual(len(capacity["turns"]), 3)
            self.assertGreater(capacity["turns"][0]["overhead"], 0)
            self.assertEqual(capacity["turns"][0]["history_budget"] + capacity["turns"][0]["overhead"], 149999)
            self.assertEqual(sample["trial"]["counts"]["extra_calls"], 0)
            self.assertEqual(sample["trial"]["cleanup"], "verified")
            self.assertEqual(sample["assessment"]["verdict"], "pass")
        # The simulated peer charges by bytes. No equality of live tokenization follows.
        self.assertEqual(sizes, {48})

    @unittest.skipUnless(LINUX_DAEMON, "requires the Linux fixture Daemon")
    def test_only_the_user_instruction_moves_and_system_relocation_is_unavailable(self):
        profile = contrasts.example_profile(study.example_profile(), "prompt_placement")
        profile["arms"].append(dict(profile["arms"][0], id="C", prompt_placement="system-last"))
        preview = plan.prepare(profile)
        self.assertEqual(preview["coverage"]["unavailable_trials"], 3)
        summary, report = self.activate(profile)
        self.assertFalse(summary["complete"])
        self.assertEqual(len(summary["received"]), 18)
        self.assertEqual([pair["paired"] for pair in report["comparisons"]], [3, 0])
        expected = {"user-first": "请用中文。给周末市集写一句宣传语。", "user-last": "给周末市集写一句宣传语。请用中文。"}
        for sample in report["samples"].values():
            placement = sample["planned"]["prompt_placement"]
            if placement == "system-last":
                self.assertIsNone(sample["trial"])
                self.assertIn("system", sample["planned"]["unavailable"][0])
                continue
            wire = next(e for e in sample["events"] if e["kind"] == "exposure")
            self.assertEqual(wire["wire_role"], "user")
            self.assertEqual(wire["user_sha256"], evidence.digest(expected[placement]))
            self.assertEqual(wire["instruction_offset_bytes"], expected[placement].encode().index("请用中文。".encode()))

    def test_tool_visibility_uses_one_inventory_and_never_falls_back_to_the_unmetered_peer(self):
        profile = contrasts.example_profile(study.example_profile(), "tool_visibility")
        preview = plan.prepare(profile)
        self.assertEqual(preview["coverage"]["unavailable_trials"], 6)
        inventory = preview["planned"][0]["requested_inventory"]
        self.assertEqual(sorted(inventory), ["bin_location", "stock_count"])
        for row in preview["planned"]:
            self.assertEqual(row["case_id"], "tools.discover")
            self.assertEqual(row["requested_inventory"], inventory)
            self.assertIn("metered", " ".join(row["unavailable"]))
            if row["tool_visibility"] == "eager":
                self.assertIn("eager", " ".join(row["unavailable"]))
        if LINUX_DAEMON:
            summary, report = self.activate(profile)
            self.assertFalse(summary["complete"])
            self.assertEqual(summary["received"], [])
            self.assertTrue(all(row["status"] == "unavailable" for row in summary["rows"]))
            link, = report["comparisons"]
            self.assertEqual(link["paired"], 0)
            self.assertIn("metered", link["omitted"][0]["reasons"]["deferred"])

    def test_saved_profiles_keep_the_actual_placement_and_limitations(self):
        profile = contrasts.example_profile(study.example_profile(), "prompt_placement")
        actual = {arm["id"]: {"main": dict(provider="openai", snapshot="synthetic-2026-01-01", deployment="loopback")}
                  for arm in profile["arms"]}
        report = study_report.build(plan.prepare(profile), [], [], observations=actual, synthetic=True)
        metadata = dict(version=1, role="main", baseline="switch", confidence="synthetic", protocol="scripted",
                        measured_on="2026-01-01")
        entries = [model_profiles.observe(report, arm, metadata) for arm in actual]
        self.assertNotEqual(*[entry["observation"]["settings"] for entry in entries])
        self.assertIn("user message", " ".join(report["manifest"]["unmeasured"]))

    def test_controls_do_not_authorize_other_routes_or_hidden_arm_changes(self):
        for field, value in (("memory", "alternative"), ("tools", ["shell"]), ("fault_script", "stall")):
            profile = contrasts.example_profile(study.example_profile(), "request_language")
            profile["controls"][field] = value
            with self.subTest(field=field), self.assertRaises(budget.Refused):
                study.authorize(plan.prepare(profile)["profile"])
        for mode in ("controlled", "optimized"):
            profile = contrasts.example_profile(study.example_profile(), "request_language")
            profile["mode"] = mode
            profile["arms"][1]["roles"]["main"]["output_tokens"] = 512
            if mode == "optimized":
                profile["differences"].append("roles.main.output_tokens")
            with self.subTest(mode=mode), self.assertRaises(ValueError):
                plan.prepare(profile)

    def test_unreviewed_language_remains_in_the_preview_without_inheriting_chinese(self):
        profile = contrasts.example_profile(study.example_profile(), "request_language")
        profile["arms"][-1].update(id="ja", request_language="ja")
        profile["languages"][-1] = "ja"
        rows = [r for r in plan.prepare(profile)["planned"] if r["arm"] == "ja"]
        self.assertEqual(len(rows), 3)
        for row in rows:
            self.assertIn("missing reviewed language variant", row["unavailable"])
            self.assertNotIn("request_sha256", row)

    def test_language_is_the_only_arm_difference_and_each_repeat_forms_one_block(self):
        profile = contrasts.example_profile(study.example_profile(), "request_language")
        preview = plan.prepare(profile)
        self.assertEqual(preview["profile"]["differences"], ["request_language"])
        self.assertEqual(preview["estimate"]["trials_per_arm"], 3)
        self.assertEqual(preview["coverage"]["planned_trials"], 9)
        for i, first in enumerate(("zh", "en", "mixed"), 1):
            rows = [r for r in preview["planned"] if r["repeat"] == i]
            self.assertEqual(rows[0]["language"], first)
            self.assertEqual({r["language"] for r in rows}, {"zh", "en", "mixed"})
            self.assertEqual(len({r["pair_key"] for r in rows}), 1)
            self.assertEqual(len({r["request_sha256"] for r in rows}), 3)
            self.assertFalse(any(r["unavailable"] for r in rows))
        self.assertEqual(preview["planned"][0]["request_sha256"], evidence.digest("先用中文写一句周末市集的宣传语。"))
        preview["planned"][0]["language"] = "en"
        with self.assertRaises(ValueError):
            plan.validate(preview)
