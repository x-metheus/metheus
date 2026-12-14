# Project rules for agent workflows

Apply the relevant section when using a skill or delegating that step. Pass the section to the worker responsible for it.

## Writing a spec or splitting tickets

- For changes to persisted data, protocols or public interfaces, record what must survive, which versions must interoperate and what can be removed. Resolve consequential unknowns before implementing compatibility code. A fresh-database decision never authorizes deleting user data.
- Give each shared decision, contract and regression fixture one owner. Order dependent tickets after that change. Name the existing entry point and test to extend in each handoff so parallel workers don't build competing implementations.
- Before writing a spec for an area whose previous spec still has an open `ready-for-human` verification ticket, finish that verification or ask the user whether the new spec supersedes it. Settle architecture replacements with `/wayfinder` before splitting tickets.
- Keep one copy of the spec in `docs/specs/`. Commit it first on the integration branch and link that file from the spec issue. Don't open a separate docs PR for it.

## Implementing related changes

- Share the baseline revision, paths, design decisions and completed checks once. Before starting a dependent ticket, inspect what landed on the integration branch and narrow the remaining work. If another ticket already solved it, verify the acceptance criteria and skip the duplicate implementation.
- Run the smallest relevant test while editing. For host/device dispatch, scheduling, transfer or recovery changes, use `mise run test-execution-targets` before integration. Skip that extra run if the full workspace suite will run on the same inputs. Keep the worktree's build outputs through the last check.
- Hand off the commit, changed behavior, tests and report paths. The merger checks the integration result and any conflict resolutions. Reserve the full PR run for the integrated change.

## Product behavior and evaluation changes

- Link the Issue and approved expectation. Trace a real caller through its implementation and owning tests. Name one owner for each shared fixture, rubric and regression. Reconcile concurrent edits against [retained case history](../../tools/product-eval/maintenance.md) before accepting new pins.
- Map changed paths and cross-cutting effects to the [minimum checks by impact](../specs/product-behavior-evaluations.md#select-checks-by-impact). Record affected case IDs, exclusions and reasons. Run the owning tests and [focused offline checks](../../DEVELOPMENT.md#offline-product-checks). For uncertain impact, flag it for triage and run the full supported matrix. For internal changes, justify unchanged behavior coverage.
- Exercise an independently worded or changed-condition contrast for each behavioral fix. Keep Holdout private. Update affected live definitions without dispatch. Report unmeasured qualities explicitly.

## Reviewing a change

Give both reviewers the same immutable base and head, spec and relevant compatibility decisions. Keep their reports separate and wait for both before issuing the final review.

- Standards review follows [Coding Standards](../../CODING_STANDARDS.md), including the production call trace for shared behavior.
- Spec review follows each replacement or consolidation through every production entry point. Identify surviving old paths and check whether the spec requires them.
- Distinguish reproduced failures, reachable defects with a complete call path, and hypotheses with missing preconditions. For historical data, identify a prior writer that could persist the record. Investigate hypotheses before adding workarounds.

For product changes, **Standards** follows the caller through prompts, routing and execution. Block branches keyed to evaluation IDs, fixture markers, runner mode or test wording and leaked scoring material. Require a separately approved product basis and boundary tests for literal commands or exact formats.

**Spec** checks the approval and contrast, case and rubric diffs, lost coverage and new failure modes. Compare judgments before and after on identical saved evidence where compatible. Explain any mismatch that prevents rescoring. Require explicit product owner disposition for a known regression, weaker standard or removal of a valid case.

## Before marking a PR ready and before merging

Reconcile both reports against the final diff. Check the [verification report](../../DEVELOPMENT.md#checks) and the checks runnable in the current PR state against the clean integration HEAD. Reuse completed checks for the same inputs.

- **Draft PRs** run fast affected checks and defer heavy cross-platform and container jobs until `ready_for_review` (or an explicit `workflow_dispatch`). Before marking a PR ready, complete local verification and fast checks and report any deferred coverage explicitly.
- **Before merging**, confirm all affected platform, contract, and summary checks pass on the final HEAD. If the head moves, verify the new revision before claiming a pass.

For product evaluations, link the offline report, selection and exclusions. Block on deterministic failures, incomplete required evidence, invalid or duplicate cases, unsafe isolation, undisclosed coverage loss or unapproved obligation changes. L2/L3 studies are optional and require separate authorization. An unmeasured preference alone does not block merge.

## Choosing PR and CI scope

Run CI proportional to the risk surface actually crossed. [tools/ci-plan/plan.py](../../tools/ci-plan/plan.py) owns the exact CI job selection rules; this table defines human and agent workflow responsibility:

| Task | PR policy | Minimum verification responsibility |
| :--- | :--- | :--- |
| Read-only investigation, design review, uncommitted experiment | No PR | Verify claims against the repo |
| Small visual UI tweak (all criteria below met) | Direct commit to `main` | Frontend typecheck, Bun tests, visual check, single revertible commit |
| Docs or downloaded skills only | Normal PR (lightweight static CI) | Static invariants (doc links, ADR numbering, skills lockfile) |
| Frontend behavior, state, or Avatar changes | Normal PR | Affected frontend and Avatar consumer checks |
| Rust, daemon, or Tauri shell changes | Normal PR | Affected Rust lint/docs, tests, and cross-platform compile/behavior checks |
| Protocol, generated contracts, persistence, or Vault/Keychain | Normal PR | Bidirectional producer/consumer contract checks and native platform checks |
| CI, build tooling, container, or release infrastructure | Normal PR | Relevant tool tests and affected execution-path checks |
| Multi-ticket integration work | Integration branch PR | Focused checks while editing; integrated verification on the clean integration HEAD |

## Committing a UI-only tweak

A small visual change may go straight to `main` without a PR when all of these hold:

- It changes only `apps/metheus/src/**` and its tests, excluding generated contracts (`apps/metheus/src/lib/generated/**` and `apps/metheus/tests/helpers/conversation-snapshot-wire.ts`). Changes to `src-tauri`, protocols, generated contracts, the daemon or persisted data take the normal PR path.
- `bun run typecheck` and `bun test` pass in `apps/metheus`.
- You looked at the result in the app or a screenshot before committing. The commit message names the before and after values.
- It is one commit, so `git revert` undoes it.

No CI runs on pushes to `main`, so these local checks are the only gate. If the user asks for a PR anyway, merge it once the local checks pass without waiting for CI.

## Maintaining downloaded skills

[skills-lock.json](../../skills-lock.json) identifies upstream sources. Keep project exceptions here, judgment calls in Coding Standards and mechanical checks in repository tools.

When explicitly updating downloaded skills, use the upstream installer and review its lockfile and file changes together. Compare changed steps with the matching section here, retire redundant rules and run `mise run check-invariants`. It checks installed file contents against the skills CLI v2 lockfile offline. If the installer changes its hash format, update that check from the new CLI source.
