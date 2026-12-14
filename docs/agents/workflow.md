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

## Reviewing a change

Give both reviewers the same immutable base and head, spec and relevant compatibility decisions. Keep their reports separate and wait for both before issuing the final review.

- Standards review follows [Coding Standards](../../CODING_STANDARDS.md), including the production call trace for shared behavior.
- Spec review follows each replacement or consolidation through every production entry point. Identify surviving old paths and check whether the spec requires them.
- Distinguish reproduced failures, reachable defects with a complete call path, and hypotheses with missing preconditions. For historical data, identify a prior writer that could persist the record. Investigate hypotheses before adding workarounds.

## Before marking a PR ready and before merging

Treat **whether to open a PR**, **whether to run independent dual review**, and **whether to run full local `mise run verify-pr`** as three separate decisions:

- **Independent dual review (`code-review`)** is for changes with non-trivial risk: async state, deletion/destructive flows, permissions, persistence, protocols, generated contracts, or cross-module refactors. Local stateless copy/layout tweaks can be self-reviewed by the primary agent. When dual review is run, reconcile both reports against the final diff.
- **Local verification** must match the change scope in the table below (see [DEVELOPMENT.md](../../DEVELOPMENT.md#checks)). Do **not** run full workspace `mise run verify-pr` for docs-only, skills-only, Avatar-only, or frontend-only PRs (excluding `src-tauri` and generated contracts). Do not start full Rust `verify-pr` on an intermediate commit that is still awaiting review edits, and do not re-run the same full frontend suite twice on the same final commit.
- **Draft PRs and parallelism**: open the PR promptly once the final commit is ready so remote CI runs in parallel with any remaining local checks. Draft PRs run fast affected checks and defer heavy cross-platform and container jobs until `ready_for_review` (or an explicit `workflow_dispatch`); report any deferred coverage explicitly before marking Ready.
- **Before merging**, confirm all affected local checks and remote platform, contract, and summary checks pass on the final HEAD. Reuse completed checks for the same inputs; if the head moves, verify the new revision before claiming a pass.

## Choosing PR and CI scope

Run both local checks and CI proportional to the risk surface actually crossed. [tools/ci-plan/plan.py](../../tools/ci-plan/plan.py) owns the exact GitHub Actions job selection rules; this table defines human and agent verification responsibility:

| Task | PR policy | Local verification | Remote CI |
| :--- | :--- | :--- | :--- |
| Read-only investigation, design review, uncommitted experiment | No PR | Verify claims against the repo | None |
| Small visual UI tweak (all criteria below met) | Direct commit to `main` | Frontend typecheck, Bun tests, visual check, single revertible commit | None |
| Docs or downloaded skills only | Normal PR | `python3 tools/repo-invariants/check.py --group static` | Static invariants |
| Frontend behavior, state, or UI (excluding `src-tauri` & generated contracts) | Normal PR | `bun run typecheck`, `bun test` (and `build:frontend` if needed), `check.py --group static` — **no `verify-pr`** | Frontend, static invariants, summary |
| Avatar packages or Playground | Normal PR | Affected package & desktop consumer checks — **no `verify-pr`** | Avatar, frontend, static invariants |
| Rust, daemon, or Tauri shell changes | Normal PR | Focused Rust/daemon checks while editing; full `verify-pr` once on the integrated change | Affected Rust, daemon/desktop, and native platform checks |
| Protocol, generated contracts, persistence, or Vault/Keychain | Normal PR | Full `verify-pr` on the clean final commit | Bidirectional producer/consumer contract and native platform checks |
| CI, build tooling, container, or release infrastructure | Normal PR | Relevant tool tests & static/cargo invariants | Relevant tool and execution-path checks |
| Multi-ticket integration work | Integration branch PR | Focused checks while editing; integrated verification once on the clean integration HEAD | All affected checks on Ready PR |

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
