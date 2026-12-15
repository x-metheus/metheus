"""Offline acceptance cases for Provider receipts in #495."""

import unittest

import usage
from usage_fixtures import examples, report_b


def openai(request_id, total, read):
    return {
        "request_id": request_id, "provider": "openai", "model": "synthetic",
        "usage": {"input_tokens": total, "input_tokens_details": {"cached_tokens": read}},
    }


class UsageTests(unittest.TestCase):
    def test_invalid_counts_cannot_become_hits_or_negative_charges(self):
        for invalid in (-1, True, 0.5, "2"):
            bill = report_b()[0]
            bill["bill"]["nanos"] = invalid
            storage = examples()["gemini"]
            storage["storage"]["seconds"] = invalid
            for call in (openai("bad", 10, invalid), bill, storage):
                with self.subTest(call=call), self.assertRaises(ValueError):
                    usage.measure_request(call)
        excess = examples()["two_calls"][0]
        excess["usage"]["input_tokens_details"]["cached_tokens"] = 3000
        inconsistent = examples()["anthropic"]
        inconsistent["usage"]["cache_creation_input_tokens"] = 1700
        for call in (openai("impossible", 10, 11), excess, inconsistent):
            with self.subTest(call=call), self.assertRaises(ValueError):
                usage.measure_request(call)

    def test_unsupported_billing_dimensions_do_not_yield_text_only_estimates(self):
        audio = examples()["two_calls"][0]
        audio["usage"]["input_tokens_details"]["audio_tokens"] = 1500
        tiered = examples()["anthropic"]
        tiered["tariff"]["tiers"] = [{"above": 6000}]
        multimodal = examples()["gemini"]
        multimodal["usage"]["promptTokensDetails"] = [{"modality": "AUDIO", "tokenCount": 100}]
        for call in (audio, tiered, multimodal):
            with self.subTest(call=call):
                measured = usage.measure_request(call)
                self.assertIsNone(measured["total_nanos"])
                self.assertIsNone(measured["known_nanos"])
                self.assertIsNotNone(measured["read_tokens"])

    def test_duplicate_attempts_are_rejected_before_aggregation(self):
        call = report_b()[0]
        with self.assertRaises(ValueError):
            usage.summarize([call, call])

    def test_round_exact_decimal_rates_once_per_request_to_even_nanos(self):
        call = examples()["two_calls"][0]
        call["usage"].update(input_tokens=1, output_tokens=1)
        call["usage"]["input_tokens_details"]["cache_write_tokens"] = 0
        prices = call["tariff"]["per_million"]
        prices.update(input="0.0005", output="0.001")
        self.assertEqual(usage.measure_request(call)["total_nanos"], 2)
        prices["output"] = "0.002"
        self.assertEqual(usage.measure_request(call)["total_nanos"], 2)
        for price in (-1, 0.002, "-0.002", "1/2"):
            prices["output"] = price
            with self.subTest(price=price), self.assertRaises(ValueError):
                usage.measure_request(call)

    def test_no_currency_conversion_and_bill_overrides_estimate(self):
        call = examples()["two_calls"][0]
        call["tariff"]["currency"] = "EUR"
        self.assertEqual(usage.summarize([call], currency="EUR")["total_nanos"], 7_400_000)
        with self.assertRaises(ValueError):
            usage.summarize([call, report_b()[0]])
        call["bill"] = {"source": "synthetic", "nanos": 0, "currency": "EUR"}
        self.assertEqual(usage.measure_request(call, currency="EUR")["total_nanos"], 0)
        with self.assertRaises(ValueError):
            usage.measure_request(call)

    def test_unverified_prices_cannot_complete_the_charge(self):
        for field, value in (("provider", "gemini"), ("model", "alias"), ("version", None),
                             ("date", "undated"), ("per_million", {}), ("write_pricing", None)):
            with self.subTest(field=field):
                calls = examples()["two_calls"]
                calls[1]["tariff"][field] = value
                report = usage.summarize(calls)
                self.assertEqual(report["known_nanos"], 7_400_000)
                self.assertIsNone(report["total_nanos"])
        empty = examples()["two_calls"][0]
        empty["usage"] = None
        self.assertIsNone(usage.measure_request(empty)["known_nanos"])

    def test_lost_receipt_retains_the_other_request_in_trial_b(self):
        calls = report_b()
        full = usage.summarize(calls)
        self.assertEqual(full["total_nanos"], 282_000_000)
        self.assertEqual(full["hits"], 20)
        self.assertEqual(full["paired_read_tokens"], 64_800)
        self.assertEqual(full["paired_input_tokens"], 120_000)
        calls[1].update(usage=None, bill=None)
        partial = usage.summarize(calls)
        self.assertEqual(partial["attempts"], 24)
        self.assertEqual(partial["known_reads"], 23)
        self.assertEqual(partial["hit_rate"], 19 / 23)
        self.assertEqual(partial["paired_calls"], 23)
        self.assertEqual(partial["paired_read_tokens"], 59_800)
        self.assertEqual(partial["paired_input_tokens"], 112_000)
        self.assertEqual(partial["input_reuse"], 59_800 / 112_000)
        self.assertEqual(partial["priced_calls"], 23)
        self.assertEqual(partial["known_nanos"], 265_000_000)
        self.assertIsNone(partial["total_nanos"])
        first = usage.measure_request(calls[0])
        self.assertEqual(first["billing"], "reconciled_bill")
        self.assertEqual(first["total_nanos"], 5_000_000)

    def test_gemini_thinking_and_attributed_storage_are_separate_from_reads(self):
        call = examples()["gemini"]
        measured = usage.measure_request(call)
        self.assertEqual(measured["ordinary_tokens"], 2000)
        self.assertEqual(measured["output_tokens"], 150)
        self.assertIsNone(measured["write_tokens"])
        self.assertEqual(measured["units"]["storage_token_seconds"], 7_200_000)
        self.assertEqual(measured["total_nanos"], 7_000_000)
        del call["storage"]
        self.assertEqual(usage.measure_request(call)["total_nanos"], 3_000_000)
        del call["usage"]["thoughtsTokenCount"]
        partial = usage.measure_request(call)
        self.assertIsNone(partial["total_nanos"])
        self.assertEqual(partial["known_nanos"], 2_800_000)

    def test_openai_ttl_details_replace_the_write_bucket_only_when_complete(self):
        call = examples()["two_calls"][0]
        call["tariff"]["write_pricing"] = "ttl"
        call["tariff"]["per_million"].update(write_1h="1.25", write_24h="2")
        details = call["usage"]["input_tokens_details"]
        details["cache_write_tokens_details"] = {"1h": 3000, "24h": 1000}
        self.assertEqual(usage.measure_request(call)["total_nanos"], 8_150_000)
        del details["cache_write_tokens_details"]["24h"]
        partial = usage.measure_request(call)
        self.assertEqual(partial["known_nanos"], 6_150_000)
        self.assertIsNone(partial["total_nanos"])

    def test_anthropic_adds_creation_once_and_prices_each_ttl(self):
        call = examples()["anthropic"]
        measured = usage.measure_request(call)
        self.assertEqual(measured["input_tokens"], 7600)
        self.assertEqual(measured["read_tokens"], 4000)
        self.assertEqual(measured["write_tokens"], 1600)
        self.assertEqual(measured["units"]["write_5m"], 800)
        self.assertEqual(measured["total_nanos"], 5_400_000)
        del call["tariff"]["per_million"]["write_1h"]
        partial = usage.measure_request(call)
        self.assertEqual(partial["known_nanos"], 3_800_000)
        self.assertIsNone(partial["total_nanos"])

    def test_chat_writes_and_nested_reasoning_already_included(self):
        call = examples()["two_calls"][0]
        call["tariff"]["write_pricing"] = "included"
        del call["tariff"]["per_million"]["write"]
        call["usage"] = {
            "prompt_tokens": 6000, "completion_tokens": 100,
            "prompt_tokens_details": {"cached_tokens": 1000, "cache_write_tokens": 4000},
            "completion_tokens_details": {"reasoning_tokens": 60},
        }
        measured = usage.measure_request(call)
        self.assertEqual(measured["ordinary_tokens"], 5000)
        self.assertEqual(measured["write_tokens"], 4000)
        self.assertEqual(measured["total_nanos"], 5_500_000)

    def test_replay_two_calls_with_replacement_write_price(self):
        calls = examples()["two_calls"]
        report = usage.summarize(calls)
        self.assertEqual(report["hit_rate"], 0.5)
        self.assertEqual(report["input_reuse"], 0.25)
        self.assertEqual(report["currency"], "USD")
        self.assertEqual(report["total_nanos"], 14_600_000)
        first = usage.measure_request(calls[0])
        self.assertEqual(first["ordinary_tokens"], 2000)
        self.assertEqual(first["write_tokens"], 4000)
        self.assertEqual(first["tariff"], calls[0]["tariff"])
        self.assertEqual(first["billing"], "tariff_estimate")
        self.assertEqual(first["total_nanos"], 7_400_000)
        calls[1]["usage"] = None
        partial = usage.summarize(calls)
        self.assertEqual(partial["known_reads"], 1)
        self.assertEqual(partial["paired_calls"], 1)
        self.assertEqual(partial["known_nanos"], 7_400_000)
        self.assertIsNone(partial["total_nanos"])

    def test_warm_and_fast_is_no_evidence_and_inapplicable_is_distinct(self):
        warm = dict(openai("warm", 50, None), planned_cache="warm", latency_ms=1)
        warm["usage"].pop("input_tokens_details")
        unavailable = dict(openai("unsupported", 100, None), cache_applicable=False)
        report = usage.summarize([warm, unavailable])
        self.assertEqual(report["missing_reads"], 1)
        self.assertEqual(report["inapplicable_reads"], 1)
        for calls in ([], [warm], [unavailable]):
            with self.subTest(calls=calls):
                self.assertIsNone(usage.summarize(calls)["hit_rate"])
                self.assertIsNone(usage.summarize(calls)["input_reuse"])
        zero = usage.summarize([openai("empty", 0, 0)])
        self.assertEqual(zero["hit_rate"], 0)
        self.assertIsNone(zero["input_reuse"])

    def test_hit_rate_and_reuse_have_different_coverage(self):
        report = usage.summarize([
            openai("hit", 100, 40), openai("miss", 300, 0),
            openai("read-only", None, 5), openai("input-only", 600, None),
        ])
        self.assertEqual(report["attempts"], 4)
        self.assertEqual(report["hits"], 2)
        self.assertEqual(report["known_reads"], 3)
        self.assertEqual(report["hit_rate"], 2 / 3)
        self.assertEqual(report["paired_calls"], 2)
        self.assertEqual(report["paired_read_tokens"], 40)
        self.assertEqual(report["paired_input_tokens"], 400)
        self.assertEqual(report["known_input_tokens"], 1000)
        self.assertEqual(report["input_reuse"], 0.1)
