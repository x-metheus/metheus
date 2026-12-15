"""Offline acceptance tests for the study preview and frozen manifest."""

from copy import deepcopy
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import workload

import catalog
import evidence
import plan


PROFILE = Path(__file__).parent / "fixtures/study.json"
WORKED = "memory.reply-language.temporary-override"


class StudyPlan(unittest.TestCase):
    def setUp(self):
        self.profile = json.loads(PROFILE.read_text(encoding="utf-8"))

    def test_new_catalog_revision_needs_a_fresh_plan_without_mutating_history(self):
        with tempfile.TemporaryDirectory() as directory:
            root = shutil.copytree(catalog.ROOT, Path(directory) / "catalog")
            old = plan.prepare(self.profile, root=root)
            history = root / "manifest.json"
            data = json.loads(history.read_bytes())
            pins = old["cases"][WORKED]["pins"]
            data["revisions"].append({**pins, "revision": pins["revision"] + 1})
            history.write_text(json.dumps(data))
            with self.assertRaises(ValueError):
                plan.validate(old, root=root)
            fresh = plan.prepare(self.profile, root=root)
            self.assertNotEqual(fresh["planned"][0]["pair_key"], old["planned"][0]["pair_key"])
            self.assertEqual(old["cases"][WORKED]["pins"], catalog.load_case(WORKED).pins)

    def test_preview_and_import_need_no_secrets_and_never_start_work(self):
        with tempfile.TemporaryDirectory() as directory:
            work = Path(directory)
            profile = work / "local-study"
            profile.write_bytes(PROFILE.read_bytes())

            def invoke(*args):
                return subprocess.run([sys.executable, "-B", "-S", *args], env={}, cwd=work,
                                      text=True, capture_output=True, timeout=10)

            guard = ("import sys,runpy\n"
                     "def offline(event, args):\n"
                     "    if event.startswith(('socket.', 'subprocess.', 'os.system')): raise AssertionError(event)\n"
                     "sys.addaudithook(offline)\n"
                     f"sys.path.insert(0, {str(PROFILE.parents[1])!r})\n"
                     "import plan\n")
            idle = invoke("-c", guard)
            self.assertEqual(idle.returncode, 0, idle.stderr)
            self.assertEqual(idle.stdout, "")
            preview = invoke("-c", guard + "plan.main()", "--profile", profile, "--level", "L2", "--group", "memory")
            self.assertEqual(preview.returncode, 0, preview.stderr)
            self.assertEqual(json.loads(preview.stdout), plan.prepare(self.profile, group="memory"))
            self.assertEqual(list(work.iterdir()), [profile])
            out = work / "study.json"
            saved = invoke(plan.__file__, "--profile", profile, "--case", WORKED, "--out", out)
            self.assertEqual(saved.returncode, 0, saved.stderr)
            self.assertEqual(plan.load_plan(out, expected_sha256=saved.stdout.strip()), plan.prepare(self.profile))
            self.assertNotEqual(invoke(plan.__file__, "--profile", profile, "--out", out).returncode, 0)
            self.assertNotEqual(invoke(plan.__file__, "--profile", profile, "--execute").returncode, 0)
            profile.write_text('{"schema":1,"schema":1,"secret":"private-value"}')
            rejected = invoke(plan.__file__, "--profile", profile)
            self.assertNotEqual(rejected.returncode, 0)
            self.assertIn("duplicate", rejected.stderr)
            self.assertNotIn("private-value", rejected.stderr)
            self.assertEqual(rejected.stdout, "")

    def test_frozen_manifest_reconciles_and_rejects_reordered_or_changed_inputs(self):
        manifest = plan.prepare(self.profile)
        approved = evidence.digest(manifest)
        self.assertEqual(plan.validate(manifest), approved)
        self.assertEqual(len(evidence.reconcile(manifest, [], [])["missing"]), 18)
        altered = deepcopy(manifest)
        altered["planned"].reverse()
        with self.assertRaises(ValueError):
            plan.validate(altered)
        altered = deepcopy(manifest)
        altered["cases"][WORKED]["pins"]["fixture"]["sha256"] = "0" * 64
        with self.assertRaises(ValueError):
            plan.validate(altered)
        self.profile["limits"]["retries"] = 1
        self.assertEqual(plan.validate(manifest, expected_sha256=approved), approved)
        with self.assertRaises(ValueError):
            plan.validate(plan.prepare(self.profile), expected_sha256=approved)

    def test_small_text_component_keeps_its_own_identity_and_inputs(self):
        p = self.profile
        p.update(scope="component", mode="diagnostic", cases=["small-text"], repeats=2, arms=p["arms"][:1],
                 languages=["en"], counterexample=None, differences=[], goal="Check the wire budget")
        p["arms"][0]["roles"]["main"].update(model="scripted-model", snapshot=None, pricing_fixture=None)
        preview = plan.prepare(p)
        self.assertEqual(len(preview["planned"]), 2)
        self.assertEqual(preview["planned"][0]["case_id"], "small-text")
        self.assertEqual(preview["planned"][0]["goal"], "Check the wire budget")
        self.assertEqual(preview["cases"]["small-text"]["suite"], "component")
        self.assertIn("workloads.json", preview["cases"]["small-text"]["pins"])
        self.assertEqual(len(preview["coverage"]["excluded_cases"]), 36)
        source = workload.memory_fixture().FIXTURES
        fixtures = json.loads(source.read_bytes())
        original = Path.read_bytes
        for key, value in [("switch_model", "another-model"), ("tool_steps", [{"id": "read"}])]:
            changed = deepcopy(fixtures)
            next(w for w in changed["workloads"] if w["name"] == "small-text")[key] = value
            with self.subTest(key=key), patch.object(
                    Path, "read_bytes", lambda path: json.dumps(changed).encode() if path == source else original(path)):
                with self.assertRaisesRegex(ValueError, "offline small-text"):
                    plan.prepare(p)
                with tempfile.TemporaryDirectory() as tmp, self.assertRaisesRegex(ValueError, "offline small-text"):
                    workload.run(Path(tmp) / "unused", Path(tmp) / "run")
        with self.assertRaises(ValueError):
            plan.prepare({**p, "scope": "product"})

    def test_preview_prices_synthetic_work_without_promising_an_upper_bound(self):
        preview = plan.prepare(self.profile)
        estimate = preview["estimate"]
        self.assertEqual(estimate["requests"], 36)
        self.assertEqual(estimate["tokens"], 293400)
        self.assertEqual(estimate["input_tokens"], 288000)
        self.assertEqual(estimate["output_tokens"], 5400)
        self.assertEqual(preview["profile"]["limits"]["task_seconds"], 120)
        self.assertEqual(estimate["known_nanos"], 262800000)
        self.assertEqual(estimate["total_nanos"], 262800000)
        self.assertIsNone(estimate["upper_bound_nanos"])
        self.assertIn("estimate.upper_bound_nanos", preview["unknowns"])
        self.assertEqual(estimate["roles"][0]["tariffs"][0]["version"], "example-v1")
        self.assertEqual(preview["profile"]["recipients"]["simulator"]["effects"], ["test-home-writes"])
        self.assertEqual(preview["profile"]["needs"]["grader"], "offline rubric")
        self.assertIn("requests", plan.prepare(self.profile, level="L3")["estimate"]["over_limit"])

        p = self.profile
        p["limits"]["seconds"] = None
        p["mode"] = "composition"
        p["arms"][1]["roles"]["grader"] = {**p["arms"][1]["roles"]["main"],
                                            "snapshot": None, "pricing_fixture": None}
        p["differences"].append("roles.grader")
        preview = plan.prepare(p)
        self.assertIn("limits.seconds", preview["unknowns"])
        self.assertIn("B.grader.snapshot", preview["unknowns"])
        self.assertIn("B.grader.price", preview["unknowns"])
        self.assertEqual(preview["estimate"]["known_nanos"], 262800000)
        for field in ("total_nanos", "requests", "tokens", "upper_bound_nanos"):
            self.assertIsNone(preview["estimate"][field])

    def test_one_diagnostic_can_run_once_but_comparisons_require_a_contrast_and_replication(self):
        p = self.profile
        p.update(mode="diagnostic", repeats=1, arms=p["arms"][:1], languages=["en"],
                 counterexample=None, differences=[])
        preview = plan.prepare(p)
        self.assertEqual(len(preview["planned"]), 1)
        self.assertEqual(preview["interpretation"], "diagnostic only")
        for change in ({"level": "L3"}, {"mode": "controlled"}, {"repeats": True}, {"languages": []}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                plan.prepare({**p, **change})

    def test_one_model_treatment_can_pin_a_distinct_snapshot_and_price(self):
        p = self.profile
        candidate = p["arms"][1]["roles"]["main"]
        candidate.update(model="synthetic-new", snapshot="synthetic-new-01", temperature=1)
        p["differences"] = ["roles.main.model", "roles.main.snapshot"]
        preview = plan.prepare(p)
        self.assertIn("B.main.price", preview["unknowns"])
        self.assertIsNone(preview["estimate"]["total_nanos"])
        self.assertEqual(preview["estimate"]["known_nanos"], 131400000)
        candidate["temperature"] = 0
        p["differences"].append("roles.main.temperature")
        with self.assertRaises(ValueError):
            plan.prepare(p)

    def test_comparisons_freeze_every_undeclared_arm_setting(self):
        p = self.profile
        self.assertEqual(plan.prepare(p)["interpretation"], "descriptive only")
        for change in ({"repeats": 2}, {"counterexample": None}, {"languages": ["en", "en"]},
                       {"arms": p["arms"] * 2}, {"differences": []}, {"differences": ["roles.main.model"]}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                plan.prepare({**p, **change})
        p["arms"][1]["roles"]["main"]["output_tokens"] = 1
        with self.assertRaisesRegex(ValueError, "difference"):
            plan.prepare(p)
        p["differences"].append("roles.main.output_tokens")
        p["mode"] = "optimized"
        self.assertEqual(plan.prepare(p)["profile"]["differences"], p["differences"])

    def test_no_implicit_limits_unpinned_builds_or_credentials(self):
        for invalid in (None, [], {}, {"level": "L3"}):
            with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                plan.prepare(invalid)
        for field, value in (("schema", True), ("runner_revision", "HEAD"), ("level", "L1"),
                             ("limits", {}), ("question", ""), ("api_key", "private-value"),
                             ("question", "Bearer synthetic-example")):
            with self.subTest(field=field), self.assertRaises(ValueError):
                plan.prepare({**self.profile, field: value})
        for field, value in (("seconds", True), ("tokens", -1), ("requests", 1.5)):
            with self.subTest(field=field), self.assertRaises(ValueError):
                plan.prepare({**self.profile, "limits": {**self.profile["limits"], field: value}})
        for endpoint in ("https://private-value@host", "https://host/?key=private-value"):
            p = deepcopy(self.profile)
            p["recipients"]["simulator"]["endpoint"] = endpoint
            with self.assertRaises(ValueError):
                plan.prepare(p)

    def test_full_core_keeps_gaps_and_targeted_scope_discloses_omissions(self):
        self.profile["capabilities"].remove("user-memory")
        full = plan.prepare(self.profile, level="L3")
        self.assertEqual(len(full["cases"]), 36)
        self.assertEqual({case["suite"] for case in full["cases"].values()}, {"Core"})
        self.assertEqual(len(full["planned"]), 648)
        self.assertEqual(full["coverage"]["excluded_cases"], [])
        self.assertEqual(full["coverage"]["other_suites"], {"Extended": "excluded", "Holdout": "excluded"})
        for row in full["planned"]:
            case = full["cases"][row["case_id"]]
            self.assertEqual("missing definition" in row["unavailable"], case["revision"] is None)
            if row["case_id"] == WORKED:
                self.assertEqual(row["unavailable"], ["missing capability: user-memory"])
        group = plan.prepare(self.profile, group="memory")
        self.assertEqual(len(group["cases"]), 3)
        self.assertEqual(len(group["coverage"]["excluded_cases"]), 33)
        self.assertEqual(group["coverage"]["excluded_trials"], 594)
        self.assertEqual(group["coverage"]["unavailable_trials"], 54)
        for args in ({"group": "absent"}, {"cases": ["absent"]}, {"level": "L3", "group": "memory"}):
            with self.subTest(args=args), self.assertRaises(ValueError):
                plan.prepare(self.profile, **args)

    def test_worked_contrast_has_nine_independent_pairs_in_alternating_order(self):
        manifest = plan.prepare(self.profile)
        trials = manifest["planned"]
        self.assertEqual(len(trials), 18)
        self.assertEqual(len({row["trial_id"] for row in trials}), 18)
        self.assertEqual(len({row["pair_key"] for row in trials}), 9)
        self.assertEqual([row["arm"] for row in trials], ["A", "B", "B", "A"] * 4 + ["A", "B"])
        self.assertEqual({(row["language"], row["repeat"]) for row in trials},
                         {(lang, i) for lang in ("en", "zh", "ja") for i in (1, 2, 3)})
        for a, b in zip(trials[::2], trials[1::2]):
            self.assertEqual(a["pair_key"], b["pair_key"])
            self.assertEqual(a["case_id"], WORKED)
        self.assertEqual(manifest["cases"][WORKED]["pins"], catalog.load_case(WORKED).pins)
        self.assertNotIn("private_intent", json.dumps(manifest))
        self.assertEqual(manifest, plan.prepare(self.profile))
