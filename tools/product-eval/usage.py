"""Offline Provider accounting over synthetic text receipts, one per upstream attempt.

See usage_fixtures.examples() for the supported dated, flat tariffs. `usage` is
Responses/Chat or Messages usage, or Gemini 2.5 usageMetadata. Omit unknown
counts. Set cache_applicable=False only for contractual inapplicability. Attach
allocated storage once. A complete reconciled bill supersedes an estimate.
Money is integer billionths of the selected currency, rounded half-even once
per request. No currency conversion, local token estimates or cache inference.
"""


import re
from datetime import date
from fractions import Fraction


# Preserve unrecognized usage as evidence, but don't price new dimensions as text.
_TEXT_FIELDS = {
    "openai": {"input_tokens", "input_tokens_details", "output_tokens", "output_tokens_details",
               "prompt_tokens", "prompt_tokens_details", "completion_tokens", "completion_tokens_details",
               "total_tokens"},
    "anthropic": {"input_tokens", "output_tokens", "cache_creation", "cache_creation_input_tokens",
                  "cache_read_input_tokens"},
    "gemini": {"promptTokenCount", "cachedContentTokenCount", "candidatesTokenCount", "thoughtsTokenCount",
               "totalTokenCount"},
}


def _matching_tariff(receipt):
    tariff = receipt.get("tariff") or {}
    if tariff.keys() - {"provider", "model", "version", "date", "currency", "per_million", "write_pricing"}:
        return None
    raw = receipt.get("usage") or {}
    if raw.keys() - _TEXT_FIELDS[receipt["provider"]]:
        return None
    if receipt["provider"] == "openai":
        for key in ("input_tokens_details", "prompt_tokens_details"):
            details = raw.get(key) or {}
            if details.keys() - {"cached_tokens", "cache_write_tokens", "cache_write_tokens_details"}:
                return None
        for key in ("output_tokens_details", "completion_tokens_details"):
            if (raw.get(key) or {}).keys() - {"reasoning_tokens"}:
                return None
    if not (tariff.get("version") and tariff.get("per_million") and receipt.get("model")):
        return None
    if any(tariff.get(key) != receipt[key] for key in ("model", "provider")):
        return None
    try:
        date.fromisoformat(tariff.get("date", ""))
    except (TypeError, ValueError):
        return None
    modes = {"openai": ("included", "replacement", "ttl"), "anthropic": ("replacement", "ttl")}
    if receipt["provider"] in modes and tariff.get("write_pricing") not in modes[receipt["provider"]]:
        return None
    return tariff


def _estimate(units, tariff):
    # Rates are decimal currency amounts per million units. Round the request
    # subtotal once to billionths of currency, ties to even.
    prices = tariff["per_million"]
    known = None
    complete = True
    for name, amount in units.items():
        if amount == 0:
            known = known or Fraction()
            continue
        rate = {"thinking": "output", "storage_token_seconds": "storage_token_hours"}.get(name, name)
        if amount is None or prices.get(rate) is None:
            complete = False
        else:
            price = prices[rate]
            if not isinstance(price, str) or not re.fullmatch(r"[0-9]+(?:\.[0-9]+)?", price):
                raise ValueError(f"expected a nonnegative decimal string for {rate}")
            scale = 3600 if name == "storage_token_seconds" else 1
            known = (known or Fraction()) + amount * Fraction(price) * 1000 / scale
    return round(known) if known is not None else None, complete


def _count(fields, key):
    value = fields.get(key)
    if value is not None and (type(value) is not int or value < 0):
        raise ValueError(f"expected a nonnegative integer for {key}")
    return value


def _openai(raw, tariff):
    chat = "prompt_tokens" in raw or "prompt_tokens_details" in raw or "completion_tokens" in raw
    key = "prompt_tokens" if chat else "input_tokens"
    details = raw.get(key + "_details") or {}
    read = _count(details, "cached_tokens")
    write = _count(details, "cache_write_tokens")
    total = _count(raw, key)
    if total is not None and (read or 0) + (write or 0) > total:
        raise ValueError("reported cache tokens exceed input")
    output = _count(raw, "completion_tokens" if chat else "output_tokens")
    ordinary = total - read if None not in (total, read) else None
    units = {"read": read, "output": output}
    if tariff and tariff["write_pricing"] != "included":
        ordinary = ordinary - write if None not in (ordinary, write) else None
        if tariff["write_pricing"] == "replacement":
            units["write"] = write
        else:
            breakdown = details.get("cache_write_tokens_details") or {}
            reported = 0
            for ttl in breakdown:
                amount = _count(breakdown, ttl)
                units[f"write_{ttl}"] = amount
                reported += amount or 0
            if write is not None and reported > write:
                raise ValueError("TTL breakdown exceeds cache writes")
            if reported != write:
                units["unallocated_write"] = None
    units["input"] = ordinary
    return total, write, units


def _anthropic(raw, tariff):
    ordinary = _count(raw, "input_tokens")
    read = _count(raw, "cache_read_input_tokens")
    write = _count(raw, "cache_creation_input_tokens")
    total = ordinary + read + write if None not in (ordinary, read, write) else None
    units = {"input": ordinary, "read": read, "output": _count(raw, "output_tokens")}
    creation = raw.get("cache_creation") or {}
    short = _count(creation, "ephemeral_5m_input_tokens")
    long = _count(creation, "ephemeral_1h_input_tokens")
    if write is not None:
        reported = (short or 0) + (long or 0)
        if reported > write or (None not in (short, long) and reported != write):
            raise ValueError("cache creation disagrees with TTL breakdown")
    if tariff and tariff["write_pricing"] == "ttl" and write != 0:
        units.update(write_5m=short, write_1h=long)
    else:
        units["write"] = write
    return total, write, units


def _gemini(raw, tariff):
    total = _count(raw, "promptTokenCount")
    read = _count(raw, "cachedContentTokenCount")
    ordinary = total - read if None not in (total, read) else None
    if ordinary is not None and ordinary < 0:
        raise ValueError("reported cache tokens exceed input")
    return total, None, {
        "input": ordinary, "read": read, "output": _count(raw, "candidatesTokenCount"),
        "thinking": _count(raw, "thoughtsTokenCount"),
    }


def measure_request(receipt, *, currency="USD"):
    """Preserve the receipt alongside its normalized units and fixed-point charge."""
    raw = receipt.get("usage") or {}
    applicable = receipt.get("cache_applicable", True)
    if not raw and "storage" not in receipt:
        # A cancelled attempt can lack even a Provider format. A tariff alone cannot
        # establish consumption. Independent fixed bills are still reconciled below.
        tariff = total = write = None
        units = {"input": None, "read": None, "output": None}
    else:
        tariff = _matching_tariff(receipt)
        normalize = {"openai": _openai, "anthropic": _anthropic, "gemini": _gemini}[receipt["provider"]]
        total, write, units = normalize(raw, tariff)
    output = units["output"]
    if "thinking" in units:
        thinking = units["thinking"]
        output = output + thinking if None not in (output, thinking) else None
    if "storage" in receipt:
        # Attach one allocated storage interval once, never per cache reference.
        storage = receipt["storage"]
        size, seconds = _count(storage, "tokens"), _count(storage, "seconds")
        units["storage_token_seconds"] = size * seconds if None not in (size, seconds) else None
    bill = receipt.get("bill")
    evidence = bill if bill is not None else tariff
    if evidence is not None and evidence.get("currency") != currency:
        raise ValueError(f"expected {currency} billing evidence")
    if bill is not None:
        known = _count(bill, "nanos")
        if not bill.get("source") or known is None:
            raise ValueError("reconciled bills require a source and amount")
        billing, complete = "reconciled_bill", True
    elif tariff:
        billing = "tariff_estimate"
        known, complete = _estimate(units, tariff)
    else:
        billing, known, complete = "unknown", None, False
    return {
        **receipt, "units": units, "input_tokens": total, "cache_applicable": applicable,
        "read_tokens": units["read"] if applicable else None, "write_tokens": write,
        "ordinary_tokens": units["input"], "output_tokens": output,
        "currency": currency, "billing": billing,
        "known_nanos": known, "total_nanos": known if complete else None,
    }


def measure_requests(receipts, *, currency="USD"):
    """Index normalized requests once, before grouping by trial or comparing arms."""
    requests = {}
    for receipt in receipts:
        key = receipt["request_id"]
        if key in requests:
            raise ValueError("duplicate request_id")
        requests[key] = measure_request(receipt, currency=currency)
    return requests

def summarize(receipts, *, currency="USD"):
    """Compute each ratio over the requests that actually reported its inputs."""
    requests = measure_requests(receipts, currency=currency).values()
    known = [r["known_nanos"] for r in requests if r["known_nanos"] is not None]
    priced = sum(r["total_nanos"] is not None for r in requests)
    return {"currency": currency, "priced_calls": priced,
            "known_nanos": sum(known) if known else None,
            "total_nanos": sum(known) if requests and priced == len(requests) else None,
            **cache_summary(requests)}


def cache_summary(requests):
    """Report cache coverage over a collection of already normalized attempts."""
    reads = [r for r in requests if r["read_tokens"] is not None]
    inapplicable = sum(not r["cache_applicable"] for r in requests)
    hits = sum(r["read_tokens"] > 0 for r in reads)
    paired = [r for r in reads if r["input_tokens"] is not None]
    reused = sum(r["read_tokens"] for r in paired)
    volume = sum(r["input_tokens"] for r in paired)
    inputs = [r["input_tokens"] for r in requests if r["input_tokens"] is not None]
    return {
        "attempts": len(requests), "hits": hits, "known_reads": len(reads),
        "missing_reads": len(requests) - len(reads) - inapplicable,
        "inapplicable_reads": inapplicable,
        "hit_rate": hits / len(reads) if reads else None,
        "paired_calls": len(paired), "paired_read_tokens": reused, "paired_input_tokens": volume,
        "known_input_tokens": sum(inputs) if inputs else None,
        "input_reuse": reused / volume if volume else None,
    }
