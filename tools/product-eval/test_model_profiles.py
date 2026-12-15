"""Offline private study history, including the coverage drift prototype from #522."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import accounting
import evidence
import model_profiles as profiles
import report_fixtures
import study_report
import test_comparison
import usage_fixtures


IDENTITY = dict(provider="openai", snapshot="a17", deployment="local", role="main")


def report(*, snapshot="a17", gap=True, calls=None, **options):
    measured = dict(provider="openai", snapshot=snapshot, deployment="local")
    if calls is None:
        calls = usage_fixtures.report_a() + usage_fixtures.report_b()
    return study_report.build(*report_fixtures.population(gap=gap), calls,
                              observations={"A": {"main": measured}}, **options)


def metadata(**changes):
    return dict(version=1, role="main", measured_on="2026-01-01", baseline="core-1",
                confidence="synthetic-small-sample", protocol="scripted-v1", settings="default-v1",
                product_revision="f4ce161b", budgets={"output_tokens": 256}, capabilities=["memory"],
                cells=[dict(case_id=case, language=language, suite="Core", group="memory",
                            case_version="v1", fixture="s1") for case, language, *_ in report_fixtures.CASES]) | changes


def cohort(*, extended=False, changes=None, missing=(), omit=(), rubric=None, **options):
    rows, cells = [], []
    for i in range(86 if extended else 36):
        case = f"case-{i}"
        cell = dict(case_id=case, language="zh" if i == 35 else "en")
        cells.append(dict(cell, suite="Core" if i < 36 else "Extended", group="memory",
                          case_version="v1", fixture="s1") | (changes or {}).get(i, {}))
        if i not in omit:
            rows.append(dict(cell, arm="A", goal="delivery", pair_key=case, trial_id=case, repeat=1))
    manifest = dict(version=1, synthetic=True, planned=rows, run_id="later" if extended else "early")
    trials, scores = [], []
    for row in rows:
        i = int(row["case_id"].split("-")[1])
        if i in missing:
            continue
        trial = dict(row, run_id=manifest["run_id"], manifest_sha256=evidence.digest(manifest),
                     status="completed", cleanup="verified")
        passed = (1 <= i <= 30 or 36 <= i < 56) if extended else i < 30
        trials.append(trial)
        scores.append(dict(run_id=manifest["run_id"], trial_id=row["trial_id"], evidence_sha256=evidence.digest(trial),
                           verdict="pass" if passed else "fail", rubric=(rubric or {}).get(i, "v1"), scorer="scripted"))
    saved = study_report.build(manifest, trials, scores, observations={"A": {"main": IDENTITY}})
    return profiles.observe(saved, "A", metadata(cells=cells, measured_on="2026-02-01" if extended else "2026-01-01",
                                                 **options))


class Trends(unittest.TestCase):
    def test_expanding_scope_does_not_erase_a_stable_core_or_hide_a_regression(self):
        trend = profiles.compare(cohort(), cohort(extended=True))
        self.assertEqual(trend["core"]["delta_pp"], 0)
        self.assertEqual(trend["intersection"]["delta_pp"], 0)
        self.assertEqual(trend["intersection"]["before"]["passes"], 30)
        self.assertEqual(trend["intersection"]["after"]["decisive"], 36)
        self.assertEqual([r["case_id"] for r in trend["regressions"]], ["case-0"])
        self.assertEqual(len(trend["added"]), 50)
        before, after = trend["full"]
        self.assertAlmostEqual(before["success_rate"], 30 / 36)
        self.assertAlmostEqual(after["success_rate"], 50 / 86)
        self.assertEqual(after["suites"]["Extended"]["passes"], 20)
        self.assertEqual(after["measured_on"], "2026-02-01")
        self.assertIn("coverage", trend["limitations"])

    def test_show_full_frozen_denominators_and_versions_even_when_overlap_is_smaller(self):
        trend = profiles.compare(cohort(), cohort(missing=(35,), rubric={0: "v2"}))
        self.assertEqual(trend["core"]["before"]["decisive"], 36)
        self.assertEqual(trend["core"]["after"]["planned"], 36)
        self.assertEqual(trend["core"]["after"]["decisive"], 35)
        self.assertIsNone(trend["core"]["after"]["weighted_rate"])
        self.assertEqual(trend["intersection"]["before"]["decisive"], 34)
        self.assertEqual(trend["intersection"]["before"]["measured_on"], "2026-01-01")
        self.assertEqual(trend["changed"][0]["after"]["rubric"], ["v2"])

    def test_frozen_core_requires_all_languages_and_same_versions_even_if_overlap_survives(self):
        original = cohort()
        later = cohort(extended=True, rubric={0: "v2"}, missing=(35,), omit=(1, 2),
                       changes={1: {"state": "retired"}, 2: {"state": "quarantined"},
                                3: {"fixture": "s2"}, 4: {"weight": 2}, 36: {"suite": "Holdout"}})
        trend = profiles.compare(original, later)
        self.assertIsNone(trend["core"]["delta_pp"])
        self.assertEqual(trend["intersection"]["after"]["decisive"], 30)
        self.assertEqual(trend["full"][1]["suites"]["Holdout"]["planned"], 1)
        self.assertEqual(trend["full"][1]["missing"][0]["language"], "zh")
        self.assertEqual(trend["full"][1]["quarantined"][0]["case_id"], "case-2")
        self.assertEqual(trend["full"][1]["retired"][0]["case_id"], "case-1")
        reasons = {r["case_id"]: r["reasons"] for r in trend["excluded"]}
        self.assertIn("rubric", reasons["case-0"])
        self.assertIn("fixture", reasons["case-3"])
        self.assertIn("weight", reasons["case-4"])
        self.assertIn("missing evidence", reasons["case-35"])
        self.assertEqual(trend["intersection"]["weights"][0]["weight"], 1 / 30)
        changed = profiles.compare(original, cohort(baseline="core-2"))
        self.assertIsNone(changed["core"]["delta_pp"])
        self.assertEqual(changed["intersection"]["delta_pp"], 0)
        empty = profiles.compare(original, cohort(rubric={i: "v2" for i in range(36)}))
        self.assertIsNone(empty["intersection"]["delta_pp"])
        self.assertIn("no compatible cells", empty["intersection"]["reasons"])


class History(unittest.TestCase):
    def test_private_cli_records_queries_compares_and_checks_without_replacing_files(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            history = root / "history"
            path = study_report.write(report(), root / "review")
            evidence.save(root / "metadata.json", metadata())
            evidence.save(root / "identity.json", IDENTITY)

            def run(*args, code=0):
                cmd = [sys.executable, "-BS", profiles.__file__, *args]
                result = subprocess.run(cmd, capture_output=True, text=True)
                self.assertEqual(result.returncode, code, result.stderr)
                self.assertNotIn("a17", result.stdout + result.stderr)
                if code == 0:
                    return Path(result.stdout.strip())

            record = ("record", "--report", path, "--metadata", root / "metadata.json", "--arm", "A", "--history", history)
            entry = run(*record)
            run(*record, code=2)
            result = run("lookup", "--history", history, "--identity", root / "identity.json", "--out", root / "lookup.json")
            self.assertEqual(json.loads(result.read_bytes()), [profiles.read(entry)])
            result = run("compare", "--before", entry, "--after", entry, "--out", root / "trend.json")
            self.assertEqual(json.loads(result.read_bytes())["core"]["delta_pp"], 0)
            evidence.save(root / "inputs.json", profiles.signature(profiles.read(entry)) | {"snapshot": "a18"})
            result = run("check", "--entry", entry, "--current", root / "inputs.json", "--as-of", "2026-01-01",
                         "--out", root / "status.json")
            self.assertEqual(json.loads(result.read_bytes())["status"], "incompatible")
            run(*record, "--dispatch", code=2)
            duplicate = root / "duplicate.json"
            duplicate.write_text('{"snapshot":"a18",' + json.dumps(IDENTITY)[1:])
            run("lookup", "--history", history, "--identity", duplicate, "--out", root / "ambiguous.json", code=2)

    def test_reuse_needs_fresh_complete_history_and_exact_resolved_identity_and_conditions(self):
        entry = profiles.observe(report(current={"A": {"main": "a18"}}), "A", metadata(valid_through="2026-01-31"))
        self.assertIn("snapshot", entry["source"]["alias"]["reasons"])
        signature = profiles.signature(entry)
        result = profiles.reuse(entry, signature, as_of="2026-01-30")
        self.assertEqual(result["status"], "reused history")
        self.assertEqual(profiles.reuse(entry, signature | {"ambiguous": True}, as_of="2026-01-01")["status"],
                         "incompatible")
        self.assertEqual(profiles.reuse(entry, signature, as_of="2026-02-01")["status"], "stale")
        for field, value in (("snapshot", "a18"), ("snapshot", None), ("snapshot", ["a17", "a18"]),
                             ("product_revision", "other"), ("capabilities", []), ("protocol", "v2"),
                             ("settings", "warmer"), ("cells", "new-rubric")):
            with self.subTest(field=field):
                result = profiles.reuse(entry, signature | {field: value}, as_of="2026-01-30")
                self.assertEqual(result["status"], "incompatible")
                self.assertIn(field, result["reasons"])
                self.assertNotIn("passes", json.dumps(result))
        missing = cohort(missing=(0,))
        self.assertIn("missing evidence", profiles.reuse(missing, profiles.signature(missing),
                                                         as_of="2026-01-01")["reasons"])
        for changed in (cohort(settings="changed"), cohort(product_revision="changed"), cohort(protocol="v2")):
            trend = profiles.compare(cohort(), changed)
            self.assertIsNone(trend["intersection"]["delta_pp"])
            self.assertIsNone(trend["core"]["delta_pp"])
        for snapshot in (None, ["a17", "a18"], "unknown", "latest"):
            with self.subTest(snapshot=snapshot), self.assertRaises(ValueError):
                profiles.observe(report(snapshot=snapshot), "A", metadata())

    def test_unidentified_scripted_report_accepts_only_report_bound_external_observation(self):
        saved = report()
        saved["observations"] = {}
        metadata_with_identity = metadata(actual=IDENTITY, arm="A", report_sha256=evidence.digest(saved))
        entry = profiles.observe(saved, "A", metadata_with_identity)
        self.assertEqual(entry["observation"]["identity"], IDENTITY)
        self.assertNotIn("report_sha256", entry["observation"])
        with self.assertRaises(ValueError):
            profiles.observe(saved, "B", metadata_with_identity)
        with self.assertRaises(ValueError):
            profiles.observe(report(snapshot="a18"), "A", metadata_with_identity)
        contradictory = report(snapshot="a18")
        with self.assertRaises(ValueError):
            profiles.observe(contradictory, "A", metadata(actual=IDENTITY, arm="A", report_sha256=evidence.digest(contradictory)))

    def test_actual_identity_must_agree_with_evidence_for_the_selected_arm_and_role(self):
        saved = report()
        saved["observations"] = {}
        for row in saved["requests"].values():
            row.update(role="main", snapshot="a17")
        grounded = metadata(arm="A", report_sha256=evidence.digest(saved))
        for change in (dict(provider="other"), dict(role="grader"), dict(snapshot="a18")):
            identity = IDENTITY | change
            with self.subTest(change=change), self.assertRaises(ValueError):
                profiles.observe(saved, "A", grounded | dict(role=identity["role"], actual=identity))
        # Deployment was never observed. An independent supplement can identify it.
        saved["observations"] = {"A": {"main": dict(provider="openai", snapshot="a17", deployment=None)}}
        grounded["report_sha256"] = evidence.digest(saved)
        entry = profiles.observe(saved, "A", grounded | dict(actual=IDENTITY))
        self.assertEqual(entry["observation"]["identity"], IDENTITY)
        worker = saved["requests"][saved["full"]["A"]["cost"]["request_ids"][0]]
        worker.update(role="observation", provider="anthropic", snapshot="b1")
        composition = dict(role="notebook-v2", provider="mixed", deployment="local", snapshot="pair-v2")
        for identity in (IDENTITY, composition):
            meta = metadata(role=identity["role"], actual=identity, arm="A", report_sha256=evidence.digest(saved))
            self.assertEqual(profiles.observe(saved, "A", meta)["observation"]["identity"], identity)

    def test_malformed_rubric_pins_cannot_establish_reusable_history(self):
        manifest, trials, scores = report_fixtures.population(gap=False)
        for score in scores:
            score["rubric"] = {"version": 1, "sha256": "x"}
        saved = study_report.build(manifest, trials, scores, observations={"A": {"main": IDENTITY}})
        entry = profiles.observe(saved, "A", metadata())
        self.assertEqual(entry["observation"]["full"]["passes"], 9)
        self.assertTrue(all(cell["missing"] for cell in entry["observation"]["cells"]))
        result = profiles.reuse(entry, profiles.signature(entry), as_of="2026-01-01")
        self.assertEqual(result["status"], "incompatible")

    def test_plan_backed_report_survives_catalog_drift_and_uses_only_measured_identity(self):
        plan = test_comparison.study()
        trials, scores = test_comparison.observations(plan)
        for trial, score in zip(trials, scores, strict=True):
            score.update(rubric=plan["cases"][trial["case_id"]]["pins"]["rubric"], scorer="v1")
        saved = study_report.build(plan, trials, scores, synthetic=True, observations={"A": {"main": IDENTITY}})
        meta = dict(version=1, role="main", measured_on="2026-01-01", baseline="memory-v1",
                    confidence="synthetic", protocol="controlled-v1")
        before = profiles.observe(saved, "A", meta)
        record = before["observation"]
        self.assertEqual(record["identity"], IDENTITY)
        self.assertEqual(record["budgets"]["task_turns"], 4)
        self.assertEqual(record["product_revision"], plan["profile"]["arms"][0]["product_revision"])
        self.assertEqual(len(record["cells"]), 3)
        self.assertNotIn("simulator.invalid", json.dumps(record))
        self.assertNotIn("recipient", json.dumps(record))
        # Simulate a saved report from another catalog, without revalidating against today's pins.
        case = next(iter(plan["cases"].values()))
        case["pins"]["fixture"]["version"] += 1
        saved["manifest_sha256"] = evidence.digest(plan)
        after = profiles.observe(saved, "A", meta)
        self.assertIsNone(profiles.compare(before, after)["intersection"]["delta_pp"])
        self.assertEqual(profiles.compare(before, before)["core"]["delta_pp"], 0)
        with self.assertRaises(ValueError):
            profiles.observe(saved, "B", meta)

    def test_reprice_preserves_both_observations_and_links_the_estimate_to_original(self):
        calls = usage_fixtures.report_a() + usage_fixtures.report_b()
        for call in calls:
            call["usage"]["output_tokens"] = 0
            call["usage"]["input_tokens_details"]["cache_write_tokens"] = 0
        original = report(calls=calls)
        tariff = usage_fixtures.examples()["two_calls"][0]["tariff"]
        estimate = accounting.reprice(original, tariff)
        with tempfile.TemporaryDirectory() as directory:
            history = Path(directory)
            before = profiles.observe(original, "A", metadata())
            after = profiles.observe(estimate, "A", metadata())
            profiles.store(history, before)
            profiles.store(history, after)
            self.assertCountEqual(profiles.lookup(history, **IDENTITY), [before, after])
        self.assertEqual(before["source"]["report_sha256"], after["source"]["repriced_from_sha256"])
        self.assertEqual(after["observation"]["repricing"]["date"], tariff["date"])
        self.assertEqual(before["observation"]["full"]["cost"]["total_nanos"], 318_000_000)
        self.assertNotEqual(after["observation"]["full"]["cost"]["total_nanos"], 318_000_000)
        self.assertEqual(profiles.compare(before, after)["core"]["delta_pp"], 0)

    def test_removing_or_replacing_the_peer_does_not_change_the_measured_arm(self):
        saved = report()
        baseline = profiles.observe(saved, "A", metadata())["observation"]
        for peer in (None, "C"):
            manifest, trials, scores = report_fixtures.population()
            selected = [i for i, row in enumerate(trials) if peer or row["arm"] == "A"]
            manifest["planned"] = [manifest["planned"][i] for i in selected]
            for row in manifest["planned"]:
                if row["arm"] == "B":
                    row["arm"] = peer
            for i, row in zip(selected, manifest["planned"], strict=True):
                trials[i].update(arm=row["arm"], manifest_sha256=evidence.digest(manifest))
                scores[i]["evidence_sha256"] = evidence.digest(trials[i])
            calls = usage_fixtures.report_a() + (usage_fixtures.report_b() if peer else [])
            current = study_report.build(manifest, [trials[i] for i in selected], [scores[i] for i in selected],
                                         calls, observations=saved["observations"])
            self.assertEqual(profiles.observe(current, "A", metadata())["observation"], baseline)

    def test_only_full_arm_is_indexed_and_comparison_provenance_is_separate(self):
        saved = report()
        entry = profiles.observe(saved, "A", metadata())
        observation = entry["observation"]
        self.assertEqual(observation["identity"], IDENTITY)
        self.assertEqual(observation["full"]["passes"], 9)
        self.assertEqual(observation["full"]["cost"]["total_nanos"], 318_000_000)
        self.assertEqual(entry["source"]["report_sha256"], evidence.digest(saved))
        self.assertEqual(entry["source"]["comparisons"], [0])
        restored = profiles.observe(report(gap=False, links=[]), "A", metadata())
        self.assertEqual(restored["observation"], observation)
        self.assertEqual(restored["source"]["comparisons"], [])
        self.assertNotIn("B-3-2", json.dumps(entry))
        self.assertTrue(observation["synthetic"])
        self.assertEqual(observation["disclosure"], "private")

    def test_dated_lookup_preserves_conflicting_results_without_credentials_or_current_catalog(self):
        original = report()
        original["observations"]["A"]["main"]["api_key"] = "discard-me"
        original["samples"]["A-0-0"]["events"] = [{"raw": "discard-me"}]
        original["full"]["A"]["timing"]["metrics"]["completion"]["auth"] = "discard-me"
        original["full"]["A"]["cache"]["api_key"] = "discard-me"
        first = profiles.observe(original, "A", metadata())
        self.assertNotIn("discard-me", json.dumps(first))
        manifest, trials, assessments = report_fixtures.population()
        assessments[0]["verdict"] = "fail"
        other = study_report.build(manifest, trials, assessments, observations=original["observations"])
        later = profiles.observe(other, "A", metadata(measured_on="2026-02-01", settings="new"))
        with tempfile.TemporaryDirectory() as directory:
            history = Path(directory) / "history"
            profiles.store(history, later)
            path = profiles.store(history, first)
            with self.assertRaises(FileExistsError):
                profiles.store(history, first)
            entries = profiles.lookup(history, **IDENTITY)
            self.assertEqual([e["observation"]["full"]["passes"] for e in entries], [9, 8])
            self.assertEqual(profiles.lookup(history, **(IDENTITY | {"snapshot": "a18"})), [])
            self.assertEqual(profiles.read(path), first)
        for changes in ({"version": 2}, {"token": "discard-me"}, {"settings": {"endpoint": "x"}},
                        {"budgets": {"secret": "discard-me"}}, {"measured_on": "today"}):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                profiles.observe(original, "A", metadata(**changes))
