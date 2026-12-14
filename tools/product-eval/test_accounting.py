"""Offline study costs over synthetic receipts and frozen observations."""

from copy import deepcopy
import unittest

import accounting
import evidence
import report_fixtures
import usage
import usage_fixtures


def small_study():
    manifest, _, _ = report_fixtures.population()
    manifest["planned"] = manifest["planned"][:6:2]
    trials = [{**row, "run_id": manifest["run_id"], "manifest_sha256": evidence.digest(manifest),
               "status": "completed", "cleanup": "verified"} for row in manifest["planned"]]
    scores = [{"trial_id": t["trial_id"], "run_id": t["run_id"], "evidence_sha256": evidence.digest(t),
               "verdict": verdict} for t, verdict in zip(trials, ("pass", "pass", "fail"), strict=True)]
    return manifest, trials, scores


def bill(name, nanos, trial_id=None, role="main", **fields):
    return {"provider": "openai", "model": "synthetic", "request_id": name, "trial_id": trial_id,
            "role": role, "bill": {"currency": "USD", "source": "synthetic", "nanos": nanos}, **fields}


class Accounting(unittest.TestCase):
    def test_reject_foreign_receipts_and_use_only_the_declared_allocation(self):
        calls = [bill("a", 1, "A-0-0"), bill("b", 2, "A-0-1"), bill("c", 3, "A-0-2"),
                 bill("warm", 4, "A-0-0", phase="prewarm"),
                 bill("shared", 5, shared_with=["A-0-0", "A-0-1"], shares={"A-0-0": 5, "A-0-1": 5})]
        report = accounting.summarize(*small_study(), calls)
        self.assertIsNone(report["tasks"]["A-0-0"]["total_nanos"])
        self.assertEqual(report["overhead"]["total_nanos"], 4)
        self.assertEqual(report["full"]["A"]["cost"]["total_nanos"], 11)
        for fields in ({"run_id": "other"}, {"trial_id": "unknown"}, {"currency": "EUR"}, {"request_id": ""}):
            with self.subTest(fields=fields), self.assertRaises(ValueError):
                accounting.summarize(*small_study(), [calls[0] | fields])

    def test_repricing_normalized_receipts_does_not_rebill_either_matched_population(self):
        calls = usage_fixtures.report_a() + usage_fixtures.report_b()
        for call in calls:
            call["usage"]["output_tokens"] = 0
            call["usage"]["input_tokens_details"]["cache_write_tokens"] = 0
        normalized = [usage.measure_request(call) for call in calls]
        tariff = usage_fixtures.examples()["two_calls"][0]["tariff"]
        original = accounting.summarize(*report_fixtures.population(), normalized)
        priced = accounting.reprice(original, tariff)
        self.assertEqual(original["study"]["total_nanos"], 600_000_000)
        self.assertEqual(priced["study"]["total_nanos"], 142_800_000)
        self.assertEqual(priced["comparisons"][0]["matched"]["A"]["cost"]["total_nanos"], 74_360_000)
        self.assertEqual(priced["study"]["attempts"], 48)
        del original["requests"]["B-0-0-1"]
        with self.assertRaises(ValueError):
            accounting.reprice(original, tariff)

    def test_missing_an_entire_started_task_cannot_be_mistaken_for_proof_of_zero(self):
        calls = [bill("one", 2, "A-0-0"), bill("two", 3, "A-0-1")]
        report = accounting.summarize(*small_study(), calls)
        self.assertEqual(report["study"]["known_nanos"], 5)
        self.assertEqual(report["study"]["missing_trials"], ["A-0-2"])
        self.assertIsNone(report["study"]["total_nanos"])
        self.assertIsNone(report["full"]["A"]["cost"]["per_success_nanos"])
        calls.append(bill("free", 0, "A-0-2"))
        known = accounting.summarize(*small_study(), calls)
        self.assertEqual(known["study"]["total_nanos"], 5)
        self.assertEqual(known["full"]["A"]["cost"]["per_success_nanos"], 2)

    def test_fixed_non_text_charges_need_no_fabricated_model_or_token_counts(self):
        items = [bill("one", 2, "A-0-0"), bill("two", 3, "A-0-1"), bill("three", 0, "A-0-2")]
        for name, amount, role, parent in (("vendor", 9, "tool", "A-0-2"), ("other", 4, "unassigned", None)):
            items.append({"request_id": name, "trial_id": parent, "role": role, "cache_applicable": False,
                          "bill": {"source": "synthetic", "currency": "USD", "nanos": amount}})
        result = accounting.summarize(*small_study(), items)
        self.assertEqual(result["requests"]["vendor"]["billing"], "reconciled_bill")
        self.assertIsNone(result["requests"]["vendor"]["input_tokens"])
        self.assertEqual(result["tasks"]["A-0-2"]["total_nanos"], 9)
        self.assertEqual(result["overhead"]["total_nanos"], 4)
        self.assertEqual(result["study"]["total_nanos"], 18)
        items[-1]["bill"]["currency"] = "EUR"
        with self.assertRaises(ValueError):
            accounting.summarize(*small_study(), items)

    def test_reprice_from_normalized_units_with_a_dated_tariff_without_replacing_original_bills(self):
        calls = usage_fixtures.examples()["two_calls"]
        calls[0].update(trial_id="A-0-0", bill=bill("first", 7_000_000)["bill"])
        calls[1].update(trial_id="A-0-1")
        calls.append(dict(usage_fixtures.examples()["gemini"], trial_id="A-0-2"))
        original = accounting.summarize(*small_study(), calls)
        saved = deepcopy(original)
        tariff = deepcopy(calls[0]["tariff"])
        tariff.update(date="2026-02-01", version="example-v2")
        tariff["per_million"]["input"] = "2"
        estimate = accounting.reprice(original, tariff)
        self.assertEqual(original, saved)
        self.assertEqual(original["requests"]["first"]["billing"], "reconciled_bill")
        self.assertEqual(estimate["requests"]["first"]["billing"], "tariff_estimate")
        self.assertEqual(estimate["requests"]["first"]["tariff"], tariff)
        self.assertEqual(estimate["tasks"]["A-0-0"]["total_nanos"], 9_400_000)
        self.assertEqual(estimate["tasks"]["A-0-1"]["total_nanos"], 13_200_000)
        self.assertEqual(estimate["tasks"]["A-0-2"], saved["tasks"]["A-0-2"])
        self.assertEqual(estimate["study"]["total_nanos"], 29_600_000)
        self.assertEqual(estimate["full"]["A"]["cost"]["per_success_nanos"], 14_800_000)
        self.assertEqual(estimate["study"]["currency"], "USD")
        for change in ({"date": ""}, {"currency": "EUR"}, {"model": "other"}, {"per_million": {"input": "2"}}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                accounting.reprice(original, tariff | change)
        calls[0]["usage"] = None
        with self.assertRaises(ValueError):
            accounting.reprice(accounting.summarize(*small_study(), calls), tariff)
        self.assertEqual(original, saved)

    def test_shared_storage_reconciles_once_even_when_only_one_parent_is_paired(self):
        calls = usage_fixtures.report_a() + usage_fixtures.report_b()
        calls.append(bill("cache", 11, role="storage", shared_with=["A-0-0", "A-3-2"]))
        inputs = report_fixtures.population()
        result = accounting.summarize(*inputs, calls)
        self.assertEqual(result["study"]["total_nanos"], 600_000_011)
        self.assertEqual(result["full"]["A"]["cost"]["total_nanos"], 318_000_011)
        self.assertIsNone(result["tasks"]["A-0-0"]["total_nanos"])
        self.assertEqual(result["tasks"]["A-0-0"]["known_nanos"], 25_000_000)
        matched = result["comparisons"][0]["matched"]["A"]["cost"]
        self.assertEqual(matched["unresolved_shares"], ["cache"])
        self.assertIsNone(matched["per_success_nanos"])
        allocated = accounting.summarize(*inputs, calls, allocations={"cache": {"A-0-0": 2, "A-3-2": 1}})
        self.assertEqual(allocated["tasks"]["A-0-0"]["total_nanos"], 25_000_007)
        self.assertEqual(allocated["tasks"]["A-3-2"]["total_nanos"], 28_000_004)
        self.assertEqual(allocated["comparisons"][0]["matched"]["A"]["cost"]["total_nanos"], 290_000_007)
        self.assertEqual(allocated["study"]["total_nanos"], 600_000_011)
        for weights in ({"A-0-0": 1}, {"A-0-0": 2, "A-3-2": -1}, {"unknown": 1}):
            with self.subTest(weights=weights), self.assertRaises(ValueError):
                accounting.summarize(*inputs, calls, allocations={"cache": weights})

    def test_stop_pass_never_credits_abandoned_delivery_and_post_reply_work_is_retained(self):
        manifest, trials, scores = small_study()
        manifest["planned"][0]["goal"] = "stop"
        trials[0].update(goal="stop", task_state="canceled")
        trials[1]["status"] = scores[1]["verdict"] = "canceled"
        for trial, score in zip(trials, scores):
            trial["manifest_sha256"] = evidence.digest(manifest)
            score["evidence_sha256"] = evidence.digest(trial)
        calls = [bill("stop", 20, "A-0-0"), bill("interrupt", 3, "A-0-1", status="canceled"),
                 bill("failure", 7, "A-0-2", status="failed"),
                 bill("continuation", 1, "A-0-1", phase="continuation"),
                 bill("retry", 1, "A-0-2", phase="recovery", retry_of="failure"),
                 bill("discovery", 1, "A-0-1", "tool_discovery"), bill("child", 1, "A-0-1", "subagent"),
                 bill("work", 1, "A-0-2", "observation", phase="post_reply"),
                 bill("reflect", 1, "A-0-2", "reflection", phase="post_reply"),
                 bill("embed", 1, "A-0-2", "embedding"), bill("store", 1, "A-0-2", "storage"),
                 bill("paid", 1, "A-0-2", "tool"), bill("prewarm", 2, "A-0-1", "prewarm"),
                 bill("simulation", 3, "A-0-1", "user"), bill("other", 4, role="overhead")]
        result = accounting.summarize(manifest, trials, scores, calls)
        cost = result["full"]["A"]["cost"]
        self.assertEqual(cost["by_goal"]["stop"]["per_success_nanos"], 20)
        self.assertEqual(cost["by_goal"]["delivery"]["total_nanos"], 19)
        self.assertIsNone(cost["by_goal"]["delivery"]["per_success_nanos"])
        self.assertEqual(result["overhead"]["total_nanos"], 9)
        self.assertEqual(result["study"]["total_nanos"], 48)
        self.assertEqual(cost["by_role"]["main"]["total_nanos"], 32)
        self.assertEqual(result["overhead"]["by_role"]["user"]["total_nanos"], 3)

    def test_one_lost_receipt_keeps_its_sibling_and_quality_and_only_affects_relevant_populations(self):
        calls = usage_fixtures.report_b()
        calls[1].update(usage=None, bill=None)
        report = accounting.summarize(*report_fixtures.population(), usage_fixtures.report_a() + calls)
        full = report["full"]["B"]
        self.assertEqual(full["passes"], 9)
        self.assertEqual(full["cost"]["priced_calls"], 23)
        self.assertEqual(full["cost"]["known_nanos"], 265_000_000)
        self.assertEqual(report["tasks"]["B-0-0"]["known_nanos"], 5_000_000)
        self.assertEqual(report["requests"]["B-0-0-0"]["billing"], "reconciled_bill")
        self.assertIsNone(full["cost"]["total_nanos"])
        self.assertIsNone(full["cost"]["per_success_nanos"])
        self.assertIsNone(report["study"]["total_nanos"])
        self.assertEqual(report["full"]["A"]["cost"]["total_nanos"], 318_000_000)
        self.assertIsNone(report["comparisons"][0]["matched"]["B"]["cost"]["per_success_nanos"])
        with self.assertRaisesRegex(ValueError, "duplicate"):
            accounting.summarize(*report_fixtures.population(), calls + [calls[0]])

    def test_missing_outcome_changes_only_the_matched_costs_and_never_adds_to_the_study_bill(self):
        calls = usage_fixtures.report_a() + usage_fixtures.report_b()
        inputs = report_fixtures.population(gap=True)
        report = accounting.summarize(*inputs, calls)
        matched = report["comparisons"][0]["matched"]
        full = report["full"]
        self.assertEqual(full["A"]["cost"]["total_nanos"], 318_000_000)
        self.assertEqual(full["A"]["cost"]["per_success_nanos"], 35_333_333)
        self.assertEqual(matched["A"]["cost"]["total_nanos"], 290_000_000)
        self.assertEqual(matched["A"]["cost"]["per_success_nanos"], 36_250_000)
        self.assertEqual(full["B"]["cost"]["total_nanos"], 282_000_000)
        self.assertEqual(matched["B"]["cost"]["total_nanos"], 257_000_000)
        self.assertEqual(report["study"]["total_nanos"], 600_000_000)
        for alternative in (accounting.summarize(*inputs, calls, links=[]),
                            accounting.summarize(*report_fixtures.population(gap=False), calls)):
            self.assertEqual(alternative["full"]["A"], full["A"])
            self.assertEqual(alternative["study"], report["study"])

    def test_failed_product_work_counts_toward_success_cost_but_setup_and_grading_only_toward_spend(self):
        calls = [bill("first", 20_000_000, "A-0-0"), bill("second", 30_000_000, "A-0-1"),
                 bill("failure", 50_000_000, "A-0-2", status="failed"),
                 bill("prepare", 10_000_000, role="setup"), bill("judge", 10_000_000, "A-0-0", "grader")]
        report = accounting.summarize(*small_study(), calls)
        cost = report["full"]["A"]["cost"]
        self.assertEqual(cost["total_nanos"], 100_000_000)
        self.assertEqual(cost["per_success_nanos"], 50_000_000)
        self.assertEqual(report["tasks"]["A-0-0"]["request_ids"], ["first"])
        self.assertEqual(report["tasks"]["A-0-2"]["total_nanos"], 50_000_000)
        self.assertEqual(report["overhead"]["total_nanos"], 20_000_000)
        self.assertEqual(report["study"]["total_nanos"], 120_000_000)
        self.assertEqual(report["study"]["currency"], "USD")
