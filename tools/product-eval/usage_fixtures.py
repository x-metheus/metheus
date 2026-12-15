"""Replayable synthetic inputs for request, task and study accounting."""

import json
from pathlib import Path


def examples():
    return json.loads((Path(__file__).parent / "fixtures/usage.json").read_text(encoding="utf-8"))


def report_a():
    return _report_arm("A", read_tokens=3600, second_mills=20)


def report_b():
    return _report_arm("B", read_tokens=5400, second_mills=17)


def _report_arm(arm, *, read_tokens, second_mills):
    """Requests from study-report.prototype.html at ff67f057, IDs indexed from zero."""
    calls = []
    for case in range(4):
        for repeat in range(3):
            trial = f"{arm}-{case}-{repeat}"
            first_read = 400 if arm == "B" and repeat != 1 else 0
            amounts = [(2000, first_read, 5), (8000, read_tokens - first_read, second_mills + case)]
            for index, (total, read, mills) in enumerate(amounts):
                calls.append({
                    "request_id": f"{trial}-{index}", "trial_id": trial,
                    "provider": "openai", "model": "synthetic",
                    "usage": {"input_tokens": total, "input_tokens_details": {"cached_tokens": read}},
                    "bill": {"source": "synthetic-ff67f057", "currency": "USD", "nanos": mills * 1_000_000},
                })
    return calls
