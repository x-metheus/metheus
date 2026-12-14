"""Replayable synthetic inputs for request, task and study accounting."""

import json
from pathlib import Path


def examples():
    return json.loads((Path(__file__).parent / "fixtures/usage.json").read_text(encoding="utf-8"))


def report_b():
    """Arm B of study-report.prototype.html at ff67f057, IDs indexed from zero."""
    calls = []
    for case in range(4):
        for repeat in range(3):
            trial = f"B-{case}-{repeat}"
            first_read = 400 if repeat != 1 else 0
            amounts = [(2000, first_read, 5), (8000, 5400 - first_read, 17 + case)]
            for index, (total, read, mills) in enumerate(amounts):
                calls.append({
                    "request_id": f"{trial}-{index}", "trial_id": trial,
                    "provider": "openai", "model": "synthetic",
                    "usage": {"input_tokens": total, "input_tokens_details": {"cached_tokens": read}},
                    "bill": {"source": "synthetic-ff67f057", "currency": "USD", "nanos": mills * 1_000_000},
                })
    return calls
