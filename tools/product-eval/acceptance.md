# Integrated offline acceptance

[Issue #525](https://github.com/x-metheus/metheus/issues/525) covers the [Core inventory](../../docs/specs/product-behavior-evaluations.md#case-inventory-and-ownership) and [integration workflow](../../docs/specs/product-behavior-evaluations.md#development-and-release-workflow). Use a clean integrated commit, its matching Daemon and the [Linux prerequisites](../../DEVELOPMENT.md#offline-product-checks). Set `METHEUS_EVAL_BASE` to the immutable PR base and `METHEUS_EVAL_ISSUE` to the issue under verification. Keep both settings for retries.

```sh
mise run eval-check
mise run eval-offline -- --require-clean
```

For a PR, `mise run verify-pr` already includes both stages. Its `summary.json` links the private offline report, stage logs and digests. Keep these together until review ends. A different revision or missing proof requires fresh verification. Run `python3 -B -m unittest discover -s tools/verify-daemon` with `METHEUS_EVAL_DAEMON` set to the matching executable to exercise clean replay and retry rejection. The workflow selector tests cover a rubric-only change and a Daemon event change. Both select lightweight tooling and Daemon replay. Follow existing platform checks and release procedures. None of these steps needs a study, credentials or Inspect AI.

## Read the report

- `groups` lists the 12 groups and 36 distinct IDs. `planned`, `observed` and `covered` count Core only. Coverage means complete evidence. Inspect `failed` separately for decisive failures. A focused run lists exclusions and omits Delegation.
- The current matrix has 170 Required or Forbidden criteria across cases and 243 expected checks. Each needs a decisive result with event references. The compression executors specify repetitions for controls, histories and probes. Research specifies one check per scripted price claim. Inspect per-case `missing_checks`, `extra_checks`, `failures`, `violations`, `unavailable`, `unmeasured` and the retained `report.json`. `quarantined` includes the repair owner and follow-up for any public quarantine. An unavailable capability supplies no coverage. A clean full run requires every current Core executor.
- `delegation` contains the [four independent controls](delegation.md). Require `matched` on all four, including exactly the specified failed findings on partial delivery and misleading success. The 29 checks stay outside Core totals.
- Review historical limitations separately. The [earlier UserMemory wording](cases.md#usermemory-and-language) can still fail with a rejected write. Use `case.py run --case memory.reply-language.temporary-override --revision 1 --out "$FRESH_DIRECTORY"` and repeat with revision 2 in another fresh directory. Inspect both with `case.py report --run`. Record the actual failures and any required owner disposition alongside the current revision 3 result. The earlier [client display requirement](cases.md#rescore-without-dispatch) remains unmeasured by Daemon replay. Never infer a client observation from a commit.
- The scripted Provider controls decisions and wording. L2 and L3 remain unmeasured, including actual model quality. Holdout and live effects are outside this run.

## Record review evidence

Keep the report immutable. In the PR or a private companion record, enter the issue, exact base and integrated head, report path and SHA-256, selected IDs and exclusions, gaps, known failures and owner decisions. Record **Standards** and **Spec** separately against that same base and head. For each, include the reviewer, report link, result and outstanding findings. Leave each pending until its reviewer has supplied evidence.

Standards follows the production caller through prompts, routing and execution and checks isolation and case-specific behavior. Spec compares obligations, coverage and historical judgments on compatible evidence. Reconcile both with the final diff using the [review and readiness rules](../../docs/agents/workflow.md#reviewing-a-change). A passing offline run cannot resolve an undisposed regression or substitute for either review.

## Explicit synthetic study acceptance

[Issue #526](https://github.com/x-metheus/metheus/issues/526) exercises the [approved study and report walkthrough](../../docs/specs/product-behavior-evaluations.md#study-report-and-model-profiles). Run only on request with the matching trusted Linux Daemon and a clean checkout. This separate test activates fixed synthetic plans through [study.run](study.md) with loopback peers, private Homes and simulated charges. It grants no authority for live inference, real accounts, spending, external actions or sharing. Routine discovery runs the saved prototype test and skips the six explicit loopback tests. The mock Inspect reconciliation uses standard Python only.

```sh
export METHEUS_EVAL_DAEMON="${METHEUS_EVAL_DAEMON:-$PWD/target/debug/metheus-agent-daemon}"
private=$(mktemp -d)
python3 -BS tools/product-eval/test_study_acceptance.py --out "$private/studies"
python3 -BS tools/product-eval/study_report.py --run "$private/studies/language"
```

Require seven passing tests and the expected revision in `acceptance.json`. Keep the directory private for review. Each activation pins the plan and inputs. Compare `NAME-peer.json` arrival IDs and byte counts with `NAME/summary.json`, the ledger and `NAME-report/report.json`. Each started four bytes costs 1,000 simulated nanodollars for input and 4,000 for output. The grader has a separate activation and summary. Reproduction uses new IDs, timestamps and private directories. Remove the evidence after review.

- `core` plans 36 cases × English and Chinese × two arms × three repeats. Its nine decisive pairs cover English casual chat and expert advice and Chinese feeling. The other 414 rows remain unavailable with reasons. Read the actual dispatch summary alongside plan-time capabilities. This partial L3 study cannot establish quality or replace the offline Core and Delegation checks above.
- `language` exercises three arms, nine trials and 27 requests. `memory` exercises a batch-size change over six independent histories of 50 commits with metered Observation and Reflection. Switches are scripted. Live recall, exact timing and other worker policies remain unmeasured. `tools` records six unavailable visibility trials with no sends. Check `coverage.excluded_cases` in each targeted plan. Extended and Holdout remain excluded.
- `actor` separates intent from the main request. A denied recipient cannot start. `exhausted`, `stall` and `missing_usage` stop dispatch and replay without new work. `grader` records one synthetic calibration vote and one unresolved presentation. `missing-sample.json` shows how a successful mock framework log can omit a measured sample.
- In the separate approved `prototype-report/report.json`, follow `comparisons[0].pairs` to gain `B-1-2` and regression `B-0-1`. Look up both trial IDs in `samples` and verify each assessment against `prototype/study.json`. Missing `B-3-2` leaves 11 pairs with three gains, two losses and six ties. A retains 9/12 and $0.318 in full versus 8/11 and $0.290 matched. B retains 9/12 and $0.282 in full. Total simulated cost stays $0.600. Partial token usage prevents repricing this prototype.
- `estimate.json` separately reprices the complete language receipts. `history/` retains both observations bound to the fixed peer and their own report digests. `drift.json` rejects reuse under a changed snapshot. `preview.json` contains only local anonymous Core aggregates. Single-case language and memory arms remain suppressed regardless of repeats. No export is authorized.
