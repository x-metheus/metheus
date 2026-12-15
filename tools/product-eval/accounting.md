# Offline study costs

Run the synthetic comparison from `tools/product-eval/` with `python3 -B`. For a linked local summary, see [private study review](study_report.md).

```python
import accounting, report_fixtures, usage_fixtures

calls = usage_fixtures.report_a() + usage_fixtures.report_b()
report = accounting.summarize(*report_fixtures.population(gap=True), calls)
print(report["full"]["A"]["cost"]["total_nanos"])                        # 318000000
print(report["comparisons"][0]["matched"]["A"]["cost"]["total_nanos"])  # 290000000
print(report["study"]["total_nanos"])                                  # 600000000
```

`accounting.summarize` accepts the inputs and comparison options of `comparison.compare` plus a request inventory. Pass `links=[]` for standalone arms only. Each population keeps its quality results and gains `cost` with `per_success_nanos`, `by_goal` and `by_role`. Use `tasks[trial_id].request_ids` to find the normalized `requests` by ID. `study` counts the whole inventory once, including `overhead`. Never add views together.

- Supply one `usage.py` receipt per attempt, with a distinct `request_id` and its parent `trial_id`. Keep failed, canceled, retry, recovery, continuation and post-reply requests. A missing receipt still needs its inventory row with the Provider, ID and parent. Omit unavailable `bill` and `usage` values. A partial list cannot reveal a missing sibling request on its own.
- Alternatively pass `ledger=ledger.snapshot()` from `budget.Ledger`. Optional original receipts must match the settled digests. The ledger retains confirmed amounts even without the originals. Unresolved amounts are part of `reserved_nanos`, separate from charges. Released holds never enter the attempt inventory.
- The default role is `main`. `setup`, `prewarm`, `user` (simulator), `grader`, `overhead` and `unassigned` are study overhead, as is `phase="prewarm"`. All other roles are product work. For fixed non-text charges supply `cache_applicable=False` and a sourced `bill` with `currency` and integer `nanos`. Keep tags on the existing request when a charge is already included.
- Use `shared_with` for the list of all parent trial IDs of one shared request. Supply predeclared relative weights such as `allocations={"cache": {"A-0-0": 2, "A-3-2": 1}}`. Largest remainders receive leftover nanos, breaking ties by trial ID. Without weights, a population containing all parents can count the entire request. A partial set of parents reports an unresolved share and an unknown total.

Amounts use billionths of one currency. Requests and per-success averages round to nearest, ties to even. `known_nanos` preserves supported amounts when `total_nanos` is unknown. A started trial without any product receipts is missing cost evidence. Record a sourced zero if free. Zero passes leave the ratio unknown.

`accounting.reprice(report, tariff)` returns a separate estimate for one exact Provider and model, keeping other charges. It requires complete original amounts, sufficient saved usage for the matching requests and a compatible dated `usage.py` tariff in the original currency. `repricing` links the source report digest and changed IDs. Save original and estimate separately. The prototype bills lack output counts, so use `usage_fixtures.examples()["two_calls"]` for complete synthetic pricing inputs.
