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
