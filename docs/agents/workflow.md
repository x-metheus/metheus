# Project rules for agent workflows

Apply the relevant section when using a skill or delegating that step. Pass the section to the worker responsible for it.

## Writing a spec or splitting tickets

- For changes to persisted data, protocols or public interfaces, record what must survive, which versions must interoperate and what can be removed. Resolve consequential unknowns before implementing compatibility code. A fresh-database decision never authorizes deleting user data.
- Give each shared decision, contract and regression fixture one owner. Order dependent tickets after that change. Name the existing entry point and test to extend in each handoff so parallel workers don't build competing implementations.
- Before writing a spec for an area whose previous spec still has an open `ready-for-human` verification ticket, finish that verification or ask the user whether the new spec supersedes it. Settle architecture replacements with `/wayfinder` before splitting tickets.
- Keep one copy of the spec in `docs/specs/`. Commit it first on the integration branch and link that file from the spec issue. Don't open a separate docs PR for it.

## Implementing related changes

For multi-ticket `implement-spec` work that crosses handoffs, initialize a [private task record](../../tools/agent-workflow/README.md) with the merge base and complete ticket map. Update decisions, pending work and resource ownership at handoff. Record verification and CI with the revision each actually ran against. On resume, read `status` and reconcile outstanding resources with the workspace before repeating an operation.

For mixed changes preview [focused checks](../../tools/verify-daemon/README.md) with `mise run check-changed -- --base origin/main --dry-run`. Add tests for indirect dependencies the selector cannot see. Use `test-stress` to diagnose intermittent failures, retaining the first failure and the complete series. Distinguish infrastructure errors from concurrency defects and record the diagnosis and disposition before proceeding, even when a retry passes.

- Share the baseline revision, paths, design decisions and completed checks once. Before starting a dependent ticket, inspect what landed on the integration branch and narrow the remaining work. If another ticket already solved it, verify the acceptance criteria and skip the duplicate implementation.
- Run the smallest relevant test while editing. For host/device dispatch, scheduling, transfer or recovery changes, use `mise run test-execution-targets` before integration. Skip that extra run if the full workspace suite will run on the same inputs. Keep the worktree's build outputs through the last check.
- Hand off the commit, changed behavior, tests and report paths. The merger checks the integration result and any conflict resolutions. Reserve the full PR run for the integrated change.

## Product behavior and evaluation changes

- Link the Issue and approved expectation. Trace a real caller through its implementation and owning tests. Name one owner for each shared fixture, rubric and regression. Reconcile concurrent edits against [retained case history](../../tools/product-eval/maintenance.md) before accepting new pins.
- Map changed paths and cross-cutting effects to the [minimum checks by impact](../specs/product-behavior-evaluations.md#select-checks-by-impact). Record affected case IDs, exclusions and reasons. Run the owning tests and [focused offline checks](../../DEVELOPMENT.md#offline-product-checks). For uncertain impact, flag it for triage and run the full supported matrix. For internal changes, justify unchanged behavior coverage.
- Exercise an independently worded or changed-condition contrast for each behavioral fix. Keep Holdout private. Update affected live definitions without dispatch. Report unmeasured qualities explicitly.

## Reviewing a change

For independent dual review on any PR, [record both axes](../../tools/agent-workflow/README.md#review-and-reconcile) against the same merge base and head. Give both reviewers the spec, requirement IDs and compatibility decisions. Keep their reports separate and wait for both.

After fixes, merges or rebases, refresh the target ref and run `impact standards` and `impact spec`. Each reviewer retraces affected requirements, implementations and callers, checks proposed reuse against the final diff and submits a fresh report. An unclassified path requires full review on that axis. Repeat until `status` shows `both_reviews_clear` for the final merge base and head, then run the selected final checks.

- When successive fixes invalidate accepted examples or reveal an undefined authorization decision, revisit the design and resolve that boundary before the next fix.
- Standards review follows [Coding Standards](../../CODING_STANDARDS.md), including the production call trace for shared behavior.
- Spec review follows each replacement or consolidation through every production entry point. Identify surviving old paths and check whether the spec requires them.
- Distinguish reproduced failures, reachable defects with a complete call path, and hypotheses with missing preconditions. For historical data, identify a prior writer that could persist the record. Investigate hypotheses before adding workarounds.

For product changes, **Standards** follows the caller through prompts, routing and execution. Block branches keyed to evaluation IDs, fixture markers, runner mode or test wording and leaked scoring material. Require a separately approved product basis and boundary tests for literal commands or exact formats.

**Spec** checks the approval and contrast, case and rubric diffs, lost coverage and new failure modes. Compare judgments before and after on identical saved evidence where compatible. Explain any mismatch that prevents rescoring. Require explicit product owner disposition for a known regression, weaker standard or removal of a valid case.

## Before marking a PR ready and before merging

Treat **whether to open a PR**, **whether to run independent dual review**, and **whether to run full local `mise run verify-pr`** as separate decisions:

- **Independent dual review (`code-review`)** is for non-trivial risk: async state, deletion/destructive flows, permissions, persistence, protocols, generated contracts, or cross-module refactors. Local stateless tweaks can be self-reviewed. When dual review runs, reconcile both reports against the final diff.
- **Local verification** matches the changed files (see [DEVELOPMENT.md](../../DEVELOPMENT.md#checks)). Do **not** run full `mise run verify-pr` for docs-only, skills-only, Avatar-only, or frontend-only PRs (excluding `src-tauri` and generated contracts), do not start it on intermediate commits still awaiting review edits, and do not repeat the full frontend suite twice on the same final commit.
- **Draft PRs** skip heavy Windows, macOS, and Docker jobs until `ready_for_review` (or `workflow_dispatch`). Open the PR promptly on the final commit so remote CI runs in parallel; before merging, confirm all triggered checks pass on the final HEAD.

For product evaluations, link the offline report, selection and exclusions. Block on deterministic failures, incomplete required evidence, invalid or duplicate cases, unsafe isolation, undisclosed coverage loss or unapproved obligation changes. L2/L3 studies are optional and require separate authorization. An unmeasured preference alone does not block merge.

## Choosing PR and CI scope

Independent path-filtered workflows under [.github/workflows/](../../.github/workflows/) run only the checks relevant to changed files. [regression.yml](../../.github/workflows/regression.yml) runs all of them on `main` daily, adds the remaining Rust feature combinations and docs, and saves the Rust caches that PRs restore. Dispatch a `ci-*.yml` on your branch when a change needs a check its paths don't select, such as `ci-native-vault.yml` after a `keyring` update. Register each new `ci-*.yml` there. Split a slow workflow by `paths` before adding a planner script:

| Change scope | PR policy | Local verification |
| :--- | :--- | :--- |
| Small visual UI tweak (all criteria below met) | Direct commit to `main` | Frontend typecheck, Bun tests, visual check, single revertible commit |
| Docs or downloaded skills only | Normal PR | `python3 tools/repo-invariants/check.py --group static` |
| Frontend only (excluding `src-tauri` & generated contracts) | Normal PR | `bun run typecheck`, `bun test`, `check.py --group static` — **no `verify-pr`** |
| Avatar packages or Playground | Normal PR | Affected package & desktop consumer checks — **no `verify-pr`** |
| Rust, protocols, generated contracts, persistence, or integration | Normal PR | Focused checks while editing; `mise run verify-pr` once on the final commit |
| Tools, CI workflows, or container packaging | Normal PR | Relevant tool tests & static invariants |

## Committing a UI-only tweak

A small visual change may go straight to `main` without a PR when all of these hold:

- It changes only `apps/metheus/src/**` and its tests, excluding generated contracts (`apps/metheus/src/lib/generated/**` and `apps/metheus/tests/helpers/conversation-snapshot-wire.ts`). Changes to `src-tauri`, protocols, generated contracts, the daemon or persisted data take the normal PR path.
- `bun run typecheck` and `bun test` pass in `apps/metheus`.
- You looked at the result in the app or a screenshot before committing. The commit message names the before and after values.
- It is one commit, so `git revert` undoes it.

No CI runs on pushes to `main`, and the daily regression reports only afterwards, so these local checks are the only gate. If the user asks for a PR anyway, merge it once the local checks pass without waiting for CI.

## Maintaining downloaded skills

[skills-lock.json](../../skills-lock.json) identifies upstream sources. Keep project exceptions here, judgment calls in Coding Standards and mechanical checks in repository tools.

When explicitly updating downloaded skills, use the upstream installer and review its lockfile and file changes together. Compare changed steps with the matching section here, retire redundant rules and run `mise run check-invariants`. It checks installed file contents against the skills CLI v2 lockfile offline. If the installer changes its hash format, update that check from the new CLI source.
