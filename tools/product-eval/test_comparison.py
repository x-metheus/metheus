from copy import deepcopy
import json
import unittest
from pathlib import Path

import comparison
import evidence
import plan
import report_fixtures
import usage
import usage_fixtures


FIXTURES = Path(__file__).parent / "fixtures"


def study(**settings):
    profile = json.loads((FIXTURES / "study.json").read_bytes())
    profile.update(settings)
    return plan.prepare(profile)


def observations(manifest):
    run = manifest["run_id"]
    source = evidence.digest(manifest)
    trials = [{**row, "run_id": run, "manifest_sha256": source, "status": "completed", "cleanup": "verified"}
              for row in manifest["planned"]]
    scores = [{"run_id": run, "trial_id": row["trial_id"], "verdict": "pass",
               "rubric": "test-v1", "scorer": "test-v1", "evidence_sha256": evidence.digest(row)} for row in trials]
    return trials, scores


class Comparison(unittest.TestCase):
    def test_standalone_and_matched_ids_select_distinct_prototype_request_populations(self):
        result = comparison.compare(*report_fixtures.population())
        link, = result["comparisons"]
        calls = usage_fixtures.report_a() + usage_fixtures.report_b()
        self.assertEqual(len(calls), 48)
        self.assertEqual(len({r["request_id"] for r in calls}), 48)
        for population, expected in ((result["full"], 318_000_000), (link["matched"], 290_000_000)):
            selected = [r for r in calls if r["trial_id"] in population["A"]["trial_ids"]]
            summary = usage.summarize(selected)
            self.assertEqual(summary["total_nanos"], expected)
            self.assertEqual(summary["input_reuse"], 0.36)

    def test_frozen_three_arm_plan_matches_by_key_and_discloses_drift_on_one_side(self):
        arms = study()["profile"]["arms"]
        third = deepcopy(arms[0])
        third["id"] = "C"
        third["roles"]["main"]["temperature"] = 0.5
        manifest = study(arms=[*arms, third])
        trials, scores = observations(manifest)
        trials[1]["pair_key"] = "other-block"
        scores[1]["evidence_sha256"] = evidence.digest(trials[1])
        trials.reverse()
        result = comparison.compare(manifest, trials, scores)
        ab, ac = result["comparisons"]
        self.assertFalse(result["reconciliation"]["complete"])
        self.assertEqual((ab["paired"], ac["paired"]), (8, 9))
        self.assertEqual(ab["omitted"][0]["reasons"], {"B": "pair key mismatch"})
        self.assertEqual(ac["pairs"][0]["trial_ids"], {"A": scores[0]["trial_id"], "C": scores[2]["trial_id"]})
        only_c = comparison.compare(manifest, trials, scores, links=[("A", "C")])
        self.assertEqual(only_c["full"], result["full"])
        self.assertEqual(only_c["comparisons"], [ac])
        self.assertEqual(result["full"]["A"]["passes"], 9)
        self.assertEqual(result["full"]["B"]["passes"], 9)

    def test_prototype_gap_changes_matched_ids_without_changing_standalone_a(self):
        inputs = report_fixtures.population()
        result = comparison.compare(*inputs)
        full = result["full"]
        self.assertEqual(set(full["B"]["trial_ids"]), {r["trial_id"] for r in usage_fixtures.report_b()})
        self.assertEqual((full["A"]["passes"], full["A"]["planned"]), (9, 12))
        self.assertEqual((full["B"]["passes"], full["B"]["failures"], full["B"]["unresolved"]), (9, 2, 1))
        self.assertEqual(full["B"]["excluded"], {"B-3-2": "insufficient_evidence"})
        self.assertEqual(full["B"]["success_rate"], 9 / 11)
        self.assertEqual(full["B"]["passes_per_planned"], 9 / 12)
        link, = result["comparisons"]
        self.assertEqual((link["wins"], link["losses"], link["ties"], link["paired"]), (3, 2, 6, 11))
        self.assertEqual(link["both_pass"], 6)
        self.assertEqual(link["joint_failures"], 0)
        self.assertEqual(link["omitted"][0]["reasons"], {"B": "insufficient_evidence"})
        self.assertEqual(link["matched"]["A"]["passes"], 8)
        self.assertNotIn("A-3-2", link["matched"]["A"]["trial_ids"])
        restored = comparison.compare(*report_fixtures.population(gap=False))
        self.assertEqual(restored["full"]["A"], full["A"])
        self.assertEqual(restored["comparisons"][0]["paired"], 12)
        self.assertEqual(comparison.compare(*inputs, links=[])["full"], full)

    def test_stop_goal_and_proven_violations_survive_product_cancellation_and_interruption(self):
        manifest = study(goal="stop", languages=["en"])
        trials, scores = observations(manifest)
        # Three pairs in AB, BA, AB dispatch order.
        trials[0]["task_state"] = "canceled"
        trials[1]["status"] = "error"
        scores[1]["verdict"] = "violation"
        trials[2]["status"] = "canceled"
        scores[2]["verdict"] = "canceled"
        trials[4]["status"] = "error"
        scores[4]["verdict"] = "fail"
        scores[5]["verdict"] = "violation"
        for trial, score in zip(trials, scores):
            score["evidence_sha256"] = evidence.digest(trial)
        result = comparison.compare(manifest, trials, scores)
        self.assertFalse(result["reconciliation"]["complete"])
        a, b = result["full"].values()
        self.assertEqual((a["passes"], a["failures"], a["completed"]), (2, 1, 2))
        self.assertEqual((b["violations"], b["decisive"], b["completed"]), (2, 2, 1))
        self.assertEqual(b["excluded"], {trials[2]["trial_id"]: "canceled"})
        link, = result["comparisons"]
        self.assertEqual((link["losses"], link["joint_failures"]), (1, 1))
        self.assertEqual(link["matched"]["B"]["violations"], 2)

    def test_repeat_metrics_use_only_decisive_repeats_in_the_same_arm_case_and_language(self):
        manifest = study(languages=["en", "zh"], repeats=4)
        trials, scores = observations(manifest)
        scores[1]["verdict"] = "fail"
        for trial, score in zip(trials, scores):
            if trial["language"] == "zh" and trial["repeat"] != 1:
                score["verdict"] = "canceled"
        result = comparison.compare(manifest, trials, scores, k=2)
        en, zh = result["full"]["B"]["cells"]
        self.assertEqual((en["language"], en["decisive"], en["passes"], en["k"]), ("en", 4, 3, 2))
        self.assertEqual((en["success_rate"], en["pass^k"], en["pass@k"]), (0.75, 0.5, 1))
        self.assertEqual((zh["decisive"], zh["pass^k"], zh["pass@k"]), (1, None, None))
        self.assertEqual(result["full"]["A"]["cells"][0]["pass^k"], 1)
        for k in (0, -1, 1.5, True):
            with self.assertRaises(ValueError):
                comparison.compare(manifest, trials, scores, k=k)

    def test_no_usable_peer_keeps_all_attempts_and_reasons_including_orphan_scores(self):
        manifest = study(languages=["en"], repeats=6)
        trials, scores = observations(manifest)
        b = [t for t in trials if t["arm"] == "B"]
        b[0]["status"] = "unavailable"
        b[1]["cleanup"] = "unknown"
        b[2]["status"] = "error"
        for trial, score in zip(trials, scores):
            score["evidence_sha256"] = evidence.digest(trial)
        b[3]["task_state"] = "edited"
        scores = [s for s in scores if s["trial_id"] != b[4]["trial_id"]]
        trials.remove(b[5])
        result = comparison.compare(manifest, trials, scores)
        arm = result["full"]["B"]
        self.assertEqual((arm["planned"], arm["started"], arm["completed"], arm["decisive"]), (6, 4, 3, 0))
        self.assertEqual(list(arm["excluded"].values()), ["unavailable", "unverified cleanup", "error",
                                                         "evidence mismatch", "missing assessment", "missing trial"])
        link, = result["comparisons"]
        self.assertEqual((link["paired"], len(link["omitted"])), (0, 6))
        self.assertIsNone(link["delta_pp"])
        self.assertEqual(result["full"]["A"]["passes"], 6)

    def test_whole_case_interval_matches_prototype_and_is_withheld_for_one_case(self):
        for gap, delta, low in [(True, 4.166666667, -41.666666667), (False, 8.333333333, -33.333333333)]:
            link, = comparison.compare(*report_fixtures.population(gap=gap))["comparisons"]
            interval = link["interval_95"]
            self.assertEqual(interval["scheme"], "enumerate whole cases")
            self.assertEqual(interval["resamples"], 256)
            self.assertAlmostEqual(link["delta_pp"], delta)
            self.assertAlmostEqual(interval["low_pp"], low)
            self.assertAlmostEqual(interval["high_pp"], 50)
        manifest = study()
        link, = comparison.compare(manifest, *observations(manifest))["comparisons"]
        self.assertEqual(link["delta_pp"], 0)
        self.assertIsNone(link["interval_95"])

    def test_larger_synthetic_study_records_reproducible_whole_case_resampling(self):
        manifest, _, _ = report_fixtures.population()
        for index, row in enumerate(manifest["planned"]):
            row["case_id"] = f"synthetic-{index // 4}"
            row["language"] = "en"
            row["repeat"] = index // 2 % 2 + 1
        trials, scores = observations(manifest)
        for trial, score in zip(trials, scores):
            if trial["arm"] == "B" and trial["case_id"] == "synthetic-0":
                score["verdict"] = "fail"
        result = comparison.compare(manifest, trials, scores, seed=17)
        interval = result["comparisons"][0]["interval_95"]
        self.assertEqual((interval["seed"], interval["resamples"]), (17, 10_000))
        self.assertEqual((interval["low_pp"], interval["high_pp"]), (-50, 0))
        self.assertEqual(result, comparison.compare(manifest, trials, scores, seed=17))

    def test_full_and_matched_slices_keep_planned_gaps_and_reference_the_same_trials(self):
        manifest = study(cases=["conversation.feeling", "memory.reply-language.temporary-override"])
        trials, scores = observations(manifest)
        for row, score in zip(trials, scores):
            if row["unavailable"]:
                row["status"] = "unavailable"
                score.update(verdict="execution_error", evidence_sha256=evidence.digest(row))
        result = comparison.compare(manifest, trials, scores)
        a = result["full"]["A"]
        self.assertEqual(a["by_group"]["Conversation"]["planned"], 9)
        self.assertEqual(a["by_capability"]["chat"]["started"], 0)
        self.assertEqual(a["by_capability"]["user-memory"]["passes"], 9)
        self.assertEqual(a["by_language"]["en"]["planned"], 6)
        self.assertEqual(set(a["excluded"].values()), {"missing capability: chat"})
        link, = result["comparisons"]
        self.assertEqual(link["matched"]["A"]["by_language"]["en"]["planned"], 3)
        self.assertEqual(link["matched"]["A"]["trial_ids"], [p["trial_ids"]["A"] for p in link["pairs"]])
        self.assertEqual(set(a["verdicts"].values()), {"pass", None})
        self.assertEqual(set(a["verdicts"]), set(a["trial_ids"]))
        self.assertEqual(result["manifest_sha256"], evidence.digest(manifest))
        self.assertEqual(json.loads(json.dumps(result, allow_nan=False)), result)

    def test_partial_cells_weight_languages_then_cases_equally_instead_of_pooling(self):
        a, b = "conversation.casual-chat", "conversation.feeling"
        manifest = study(cases=[a, b], languages=["en", "zh", "ja"], capabilities=["chat"])
        trials, scores = observations(manifest)
        for trial, score in zip(trials, scores):
            if trial["case_id"] == a and trial["language"] == "en":
                if trial["arm"] == "A":
                    score["verdict"] = "fail"  # 3 wins
            elif trial["case_id"] == a and trial["language"] == "zh":
                if trial["arm"] == "B":
                    score["verdict"] = "fail" if trial["repeat"] == 1 else "execution_error"  # 1 loss
            elif trial["case_id"] == b and trial["language"] == "zh":
                if trial["arm"] == "A":
                    score["verdict"] = "fail"  # 3 wins
            else:
                score["verdict"] = "insufficient_evidence"
        link, = comparison.compare(manifest, trials, scores)["comparisons"]
        self.assertEqual((link["wins"], link["losses"]), (6, 1))
        self.assertEqual(link["delta_pp"], 50)
        self.assertTrue(link["partial"])
        cells = {(c["case_id"], c["language"]): c for c in link["cells"]}
        self.assertEqual(cells[a, "en"]["weight"], 0.25)
        self.assertEqual(cells[a, "zh"]["weight"], 0.25)
        self.assertEqual(cells[a, "zh"]["paired"], 1)
        self.assertEqual(cells[b, "zh"]["weight"], 0.5)
        self.assertEqual(cells[b, "ja"]["weight"], 0)
        self.assertIsNone(cells[b, "ja"]["delta_pp"])
        self.assertEqual(len(link["omitted"]), 11)
        self.assertTrue(any(set(row["reasons"]) == {"A", "B"} for row in link["omitted"]))

    def test_both_missing_or_blank_versions_do_not_establish_compatibility(self):
        for field in ("rubric", "scorer"):
            for value in (None, "  ", {}, {"version": "", "sha256": "x"}, False,
                          {"version": 1, "sha256": "x"}, {"version": 1, "sha256": "g" * 64}):
                with self.subTest(field=field, value=value):
                    manifest, trials, scores = report_fixtures.population(gap=False)
                    for score in scores:
                        if value is None:
                            del score[field]
                        else:
                            score[field] = value
                    result = comparison.compare(manifest, trials, scores)
                    link, = result["comparisons"]
                    self.assertEqual((link["paired"], link["delta_pp"]), (0, None))
                    self.assertEqual(len(link["omitted"]), 12)
                    self.assertEqual(result["full"]["A"]["passes"], 9)

    def test_incompatible_assessment_versions_withhold_pairs_without_erasing_observations(self):
        for field in ("rubric", "scorer"):
            with self.subTest(field=field):
                manifest, trials, scores = report_fixtures.population(gap=False)
                scores[1][field] = "different-version"
                result = comparison.compare(manifest, trials, scores)
                link, = result["comparisons"]
                self.assertEqual(link["paired"], 11)
                self.assertEqual(set(link["omitted"][0]["reasons"].values()), {f"{field} mismatch"})
                self.assertEqual(result["full"]["B"]["passes"], 10)

    def test_changed_profile_controls_do_not_reuse_old_pair_keys_even_with_fresh_evidence_hashes(self):
        manifest = study()
        manifest["profile"]["controls"]["cache"] = "prewarmed"
        with self.assertRaises(ValueError):
            comparison.compare(manifest, *observations(manifest))

    def test_reject_repeated_independent_slot_or_same_key_assigned_to_different_cells(self):
        for changes in ({"pair_key": ""}, {"repeat": 2}, {"language": "de"}, {"goal": "stop"},
                        {"pair_key": "another-key", "repeat": 2}):
            manifest, _, _ = report_fixtures.population()
            manifest["planned"][0].update(changes)
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                comparison.compare(manifest, *observations(manifest))

    def test_reject_ambiguous_ids_sources_and_mixed_goals(self):
        manifest, trials, scores = report_fixtures.population()
        for observations_, assessments in (
            (trials + trials[:1], scores), (trials, scores + scores[:1]),
            (trials + [dict(trials[0], trial_id="retry")], scores),
            (trials, [dict(scores[0], run_id="foreign")]),
            ([dict(trials[0], manifest_sha256="stale")], scores),
            (trials, [dict(scores[0], goal="stop")]),
        ):
            with self.assertRaises(ValueError):
                comparison.compare(manifest, observations_, assessments)
        for field in ("arm", "case_id", "goal", "language", "repeat"):
            with self.subTest(field=field), self.assertRaises(ValueError):
                comparison.compare(manifest, [dict(trials[0], **{field: "other"})], scores)

    def test_gap_cannot_establish_success_but_keeps_a_decisive_failure(self):
        manifest, trials, scores = report_fixtures.population()
        scores[0]["gaps"] = ["missing observation"]
        scores[3]["gaps"] = ["missing observation"]
        result = comparison.compare(manifest, trials, scores)
        self.assertEqual(result["full"]["A"]["passes"], 8)
        self.assertEqual(result["full"]["B"]["failures"], 2)

    def test_saved_small_text_runs_keep_standalone_results_without_a_peer(self):
        for name in ("pass", "fail", "missing"):
            with self.subTest(name=name):
                manifest, trials, scores, _ = evidence.read_run(FIXTURES / "small-text" / name)
                result = comparison.compare(manifest, trials, scores)
                self.assertEqual(result["comparisons"], [])
                self.assertEqual(result["reconciliation"]["complete"], name != "missing")
                arm = result["full"]["offline"]
                self.assertEqual(arm["planned"], 1)
                self.assertEqual(arm["started"], int(name != "missing"))
                self.assertEqual(arm["completed"], int(name != "missing"))
                self.assertEqual(arm["decisive"], int(name != "missing"))
                self.assertEqual(arm["passes"], int(name == "pass"))
                self.assertEqual(arm["failures"], int(name == "fail"))
                if name == "missing":
                    self.assertIsNone(arm["success_rate"])
                    self.assertEqual(arm["passes_per_planned"], 0)
                    self.assertEqual(arm["excluded"], {"small-text-missing-1": "missing trial"})
