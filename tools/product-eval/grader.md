# Compare simulated grading with local review

[Issue #516](https://github.com/x-metheus/metheus/issues/516) exercises [blinded review and separate grading authorization](../../docs/specs/product-behavior-evaluations.md#delivery-order-and-acceptance). This Linux L2 component diagnostic measures the calibration workflow on synthetic data. **All judgments remain advisory.** Native calibration, live quality and actual prices are unmeasured. There is no acceptance threshold, composite score or automatic promotion to product success.

## Prepare and activate

Follow [local review](cases.md#review-saved-interactions-locally) to prepare private review directories and collect ballots. Include at most one session per language in this diagnostic. `research` is Chinese, `reminders` English and `query` mixed Chinese and English. A saved scripted Conversation review can replace the corresponding language. Its original trial goes through `runner.original_assessment` at review preparation. Compatible case, script and fixture pins permit two trials with different rubric revisions. Keep the inputs and outputs outside the checkout.

To preview without inference, pass the review directories explicitly. `--grader-version` selects a scripted prompt and response revision. `grader-v1` deliberately prefers the first English side, rates both Chinese paths poor and abstains on the mixed pair. `grader-v2` simulates a different tie and expression rating on the same model snapshot.

```sh
work=$(mktemp -d)
mise run eval-study -- --example-profile "$work/profile.json" --grader-version grader-v1 \
    --review "$ZH_REVIEW" --review "$EN_REVIEW" --review "$MIXED_REVIEW"
mise run eval-plan -- --profile "$work/profile.json" --out "$work/plan.json"
```

Review the plan, data permission and spending limits independently. Only a current request for the exact digest, a matching approved profile and an expiry covering the full duration authorize dispatch. Adding a ballot or changing a review requires a fresh preview and approval. Never supply credentials. The grader has its own synthetic recipient with `data=["synthetic-blind-review"]` and `effects=[]`. The peer receives the instruction, rubric, language, Bot, blinded sides, choices and an opaque presentation token. Reviewer records, reasons, trial IDs and objective findings stay local. The private output contains the full human history.

```sh
mise run eval-study -- --plan "$work/plan.json" --profile "${APPROVED_PROFILE:?}" \
    --request-sha256 "${REQUEST_SHA256:?}" --expires-at "${EXPIRES_AT:?}" \
    --review "$ZH_REVIEW" --review "$EN_REVIEW" --review "$MIXED_REVIEW" --out "$work/graded"
```

The operator may repeat the process with a new run ID, version and output directory. Ordinary `eval-rescore`, review and report commands never request grading. Product execution, additional treatments, Inspect, arbitrary transcripts, other recipients and live endpoints are unavailable for this activation. Unsupported permissions or a stale approval cause refusal before creating a ledger. Existing product and human records remain untouched.

## Read the private result

`summary.json` pins the study, model snapshot, prompt, rubric, language material, review history and evidence. `reviews.json` holds the frozen sessions and linked overrides. Reviewer IDs are self-reported. Use a versioned local ID for a changed reviewer protocol. The history digest pins the exact reviewer IDs, scorer versions and ballots. A single candidate gets one presentation and no preference. A pair gets the original randomized order and its swap. The grader never writes human ballots.

- `by_language` counts planned, graded and human-reviewed presentations separately. `matched_ballots` counts current ballots with a judgment on that order. Several reviewers may rate one presentation. Human disagreement and swap disagreement use normalized sides. Missing swap evidence leaves the check null.
- Preference counts separate agreement, disagreement and abstention by either party. `both good` and `both poor` are distinct ties. Ratings compare each side and dimension on the same presentation. Unknown and inapplicable remain distinct in the records and count as unrated for numeric agreement. Completion only describes execution and evidence, even when human coverage is absent.
- Every presentation uses `metering.simulated_text` with role `grader`. The same study ledger reserves each maximum before the peer receives it. Previously saved product calls belong to their original study and incur no new charge. A rejected attempt, missing usage or disconnect stops grading. Outstanding judgments are `null` with status `unresolved`. Settled charges and earlier findings survive. Unconfirmed charges remain reserved. Inspect the stop, attempts and missing evidence even on exit 2.
- `mise run eval-study -- --recover "$work/graded"` closes the ledger and reconciles saved evidence offline. The returned summary reflects missing or damaged evidence. It never overwrites the first summary or retries a call.

## Controlled acceptance call for #526

With `tools/product-eval` on the Python path, use the same entry point as the CLI. `directories` contains synthetic review paths. Supply the independently approved values after preview. `out` is a fresh private path.

```python
profile = study.grader_profile(directories, version="grader-v1")
manifest = plan.prepare(profile)
# After explicit authorization of this manifest and effective profile
result = study.run(manifest, approved=approved, request_sha256=request_sha256,
                   expires_at=expires_at, reviews=directories, out=out)
```

`test_grader.py` exercises the complete synthetic call, counts peer receipts, denies recipient changes, limits the shared allowance and simulates partial charges. Reproduce with `python3 -BS -m unittest discover -s tools/product-eval -p test_grader.py`. The saved Conversation test needs a built fixture Daemon. The calibration call itself starts no Daemon.
