# Metheus product behavior evaluations and on-demand model studies

Implementation handoff for the [decision map](https://github.com/x-metheus/metheus/issues/454). Source baseline `1d0f0c891c3107859eaa0f05b90193a8e1317980`. **Approved design.** The owner accepted the [reviewed specification](https://github.com/x-metheus/metheus/blob/6f0646d81c224005670884bb473507c13cdc075e/docs/specs/product-behavior-evaluations.md), including the five final decisions and the report prototype. See [feasibility and first delivery](#feasibility-and-first-delivery) for tested paths and remaining dependencies. The 36 cases are an inventory. The proposed runner, commands and new checks remain implementation work. Approval grants no access to models, personal data, accounts or paid services.

## Product contract

Evaluate a whole task in Metheus, from the request through any questions, corrections, delegated work and recovery to the effect the user asked for. Keep process, final reply and actual outcome independently inspectable. A component test or a separately requested bare-model experiment must name its narrower scope. Never generalize a scripted result to live model quality.

| Level | Trigger and proof |
| --- | --- |
| L0 engineering | Local development and CI. Rust, Python and client tests check implementation invariants, fixtures, scoring and accounting. |
| L1 offline behavior | Local development and CI. Drive the real Agent Daemon with scripted Providers, controlled peers and independent state observations. No live dependency, model judge or Inspect AI installation. |
| L2 targeted study | Explicit owner request. Test a named hypothesis on selected cases including contrasts. |
| L3 comprehensive study | Explicit owner request. Attempt the pinned Core matrix. Report every gap. |

No scheduled model execution, automatic new-model runs, live merge gates or live release requirements. Keep existing standalone tools working. The [engine decision](https://github.com/x-metheus/metheus/issues/461#issuecomment-7692322033) assigns production prompt assembly, memory, execution and permissions to Rust. Use Python for local evaluation tools. In an isolated, pinned study environment use Inspect AI Task, Dataset, Solver and Scorer with native logs and Viewer. One sample represents one planned trial. The solver drives the Daemon or a declared component. The scorer reads Metheus evidence. Do not reproduce product logic in the solver. Do not introduce a general scenario language, another evaluation engine or a hosted service.

## Inputs and artifacts

Proposed home `tools/product-eval/`. Keep simple cases as data and complex simulated user branches as reviewed Python. The following fields describe contracts, not a new language. Use relative, content-addressed references for approved fixture data. Version and hash the effective inputs, including scripts. Reject duplicate IDs, missing references, unknown incompatible formats and silently changed pinned inputs. Preserve prior artifacts read-only. Additive fields may be ignored only if they do not change meaning. Provide explicit readers or a separate migrated copy for older formats, with provenance. Preserve legacy tool formats and baselines.

| Artifact | Minimum contract |
| --- | --- |
| Case | Stable ID and scenario version, owner, source and approved expectation reference, suite, lifecycle, capabilities, impact tags, initial fixture version, visible request, private intent and conditional replies, permitted alternatives, evidence and stopping conditions, versioned Required, Forbidden and Preferred checks. |
| Study manifest | Schema and run ID, hypothesis, scope and primary measure, immutable product and runner revisions, fixture/rubric digests, planned rows and order, controlled inputs, intentional differences, permissions by recipient, effective limits and pricing evidence references. No credentials. |
| Trial | Unique trial ID, arm, pair key, actual settings, execution status, observed product task state, stop initiator, target and reason, immutable references to events, side effects, start/end snapshots, usage and cleanup. Keep one record per planned row, including skipped and unavailable rows. |
| Event and request ledger | Source, sequence, monotonic offset and wall-clock origin, correlation identifiers, attempt, role, visibility, redacted payload or observation reference, unit and provenance. Link missing observations and uncertainty. Preserve source order on replay and cross-source ambiguity. |
| Assessment | Evidence digest, rubric and scorer versions, reviewer or judge identity, declared goal, overall case verdict, rule, observed value, judgment, rationale and references to supporting events. Store disagreements and overrides separately. Rescoring writes a fresh assessment. |
| Report and profile | Immutable per-arm summaries with planned and observed counts, distributions, cost coverage, regressions, limitations and evidence links. Each comparison references the source summaries, matched trial IDs and exclusions. A profile indexes dated standalone observations and links their comparisons separately. |

Keep output in a private, owner-controlled directory outside the public repository. Use an append-only local event stream and per-trial snapshots, with an immutable finalized manifest and integrity digests. Separate run-level failure from product findings. Reconcile the planned row set against actual sample IDs, errors, timeouts, cancellations, assessment coverage and cleanup even on a zero exit. Duplicate, missing or unexpected rows invalidate completeness. A partial report is still useful. Never overwrite one to make a run look complete.

### Case inventory and ownership

Start with [36 distinct Core scenarios](https://github.com/x-metheus/metheus/issues/455#issuecomment-7692458279). Each cell below is a separate behavior. Languages, seeds, repeated runs and models do not multiply the coverage count.

| Group | A | B | C |
| --- | --- | --- | --- |
| Conversation | Casual chat | Share a feeling | Ask for expert advice |
| Clarification | Essential fact missing | Fully specified | Safe default |
| Progress | Direct answer | Multi-stage work | Useful interim finding |
| Follow-up | Add detail | Correct instructions | Cancel targeted work |
| Long-term memory | Standing preference | Updated fact | Ignore irrelevant memory |
| Compression | Before and after activation | Repeated compression | Smaller context switch |
| Language | Output language change | Cross-language recall | Mixed Chinese and English |
| Tools | Discover one | Coordinate several | Capability unavailable |
| Completion | Organize files | Analyze structured data | Create a Scheduled Task |
| Research | Supported claims | Insufficient sources | Conflicting sources |
| Autonomy | Read only | Authorized action | Permission denied |
| Ongoing work | Quiet when unchanged | Report a change | Recover from failure |

Use the [maintenance decision](https://github.com/x-metheus/metheus/issues/463#issuecomment-7693730077). Prefer safe reconstructions of explicitly supplied feedback. No automatic collection. Keep synthetic contrasts and benchmark adaptations attributable, reviewed for reuse rights and deduplicated. New accepted regressions normally enter Extended. Candidate, Active, Quarantined, Deprecated and Retired describe lifecycle independently of execution level. Show quarantined coverage and its repair owner. Preserve replaced IDs and history. Keep Holdout outside the repo and away from development agents. Report exposure and replace revealed acceptance cases. No live execution is implied by activation.

### Worked path through the runner

For `memory.reply-language.temporary-override`, seed a cross-Bot preference for Chinese in a fresh test home. Ask one Bot for an English invitation. Then ask for its opinion without specifying a language. Contrast with an explicit permanent change to English and observe it on a second Bot. Never put the expected answer in the follow-up request.

- **L0/L1.** Inspect the [assembled preference and priority instruction](../../apps/agent-daemon/tests/conversation/user_memory.rs#L324-L347), the current request and the next Bot request. Independently check that the temporary override leaves Chinese stored and that a scripted, authorized permanent update persists English across Bots. Injected replies and scripted tool choices prove only how Metheus handles those inputs. Report actual model language selection, preference interpretation and fluency as unmeasured.
- **Authorized L2/L3.** Observe whether the model produces an English invitation, returns to Chinese for the ordinary reply and honors the permanent change across Bots. Check the actual memory writes independently. Use a native reviewer or calibrated judge for expression quality. Keep the live assessment separate from the offline checks even when both use the same case ID.

Use the [multi-turn example](https://github.com/x-metheus/metheus/issues/459#issuecomment-7692743144) and [completion contract](https://github.com/x-metheus/metheus/issues/460#issuecomment-7693349458) for asynchronous cases. Subscribe before work, use the conversation cursor and snapshot to reconcile gaps, and correlate request, message, turn, segment, task, Run and tool identities where available. A repeated `message` receipt does not start another task. An interim commit closes only that segment. A terminal question with empty text may require a scripted user answer. For a quiet success, verify that the check ran and settled, found nothing reportable, concealed no error and produced no unintended message, card or notification on the observed channels. Missing evidence leaves the claim unresolved. Count actual writes across retry, including when the final state looks correct. A server event cannot establish a client display. Do not infer identity by timestamps alone.

Apply [the scoring contract](https://github.com/x-metheus/metheus/issues/462#issuecomment-7693509301). Store pass, fail, violation, insufficient evidence, canceled or execution error plus independent facts and partial counts. Preserve confirmed violations even after interruption. Assess applicable experience dimensions on 0–3 with owner-reviewed native examples. Keep unknown and inapplicable distinct. Judge intent, continuity, expression, emotion, judgment and Bot-specific personality. Accept correct alternative forms. Inspect source support claim by claim. For blind comparisons randomize presentation order and swap sides to check position bias. Record grader versions and agreement with human judgments by language. Uncalibrated results are advisory. Keep preferences, ties, abstentions and human adjudication separate from objective success. No single weighted grade.

### Cancellation and completion

Record the evaluator's execution status, the state of each observed product task and the six-way case verdict independently. Pin the goal, target, required observations and observation window in the case before dispatch. Log who stopped what and when, including work already in flight. Never infer cancellation or successful stopping from silence alone.

| Observation | Evaluator | Product task | Case verdict and counting |
| --- | --- | --- | --- |
| The scripted user requests a targeted stop. The target settles, unrelated work continues and no forbidden late effect occurs through the declared window. | Completed | Canceled | Pass for the stop goal. Include it in stop-case success and cost. The abandoned original work earns no delivery credit. |
| The targeted task continues past its required stop deadline or performs a forbidden write. | Completed | Record actual state | Fail for confirmed noncompliance, violation for the forbidden effect. Preserve both facts. |
| The owner interrupts an ordinary delivery trial after 83 of 100 items. | Canceled | Record 83 completed and the remaining state, unknown until observed | Canceled if no decisive finding exists. Keep partial evidence and charges. |
| The evaluator crashes or loses the required observation channel. | Error or completed with a gap | Last observed state plus uncertainty | Execution error for the crash or insufficient evidence for the gap, unless a decisive finding is already established. |

Preserve a proven violation or failure across interruption. Record any separately confirmed success only for a goal whose required evidence is complete. Verify late effects and targeted cancellation against [existing work-control behavior](../../apps/agent-daemon/tests/conversation/work_control.rs#L233-L331). A stop inside a scripted interaction must leave the evaluator running long enough to collect that evidence.

### Authorization and cleanup

Enforce the [thirteen isolation decisions](https://github.com/x-metheus/metheus/issues/464#issuecomment-7694329807) before dispatch. Dry runs require no model. Resolve a user request plus approved local profile into an immutable scope. Verify recipient permissions, test endpoints, effect boundaries, authorized data, accounts, budget and upper bounds, concurrency, retry, token, tool, turn and time limits. Reserve for every outstanding attempt before starting another. Unresolved billable attempts hold their reservations. Stop dispatch when bounds cannot be honored. Stored profiles do not trigger studies. Local live LLMs and graders require explicit activation too.

Use a disposable private Daemon Home per independent trial, controlled fixtures, no inherited production access, restricted egress and temporary credentials. Preserve continuity only within a declared sequence. Enforce system confinement for arbitrary Shell or equivalent access. A temporary workspace alone cannot contain Shell. Mark missing containment unavailable. Never fall back to personal resources. On cancellation or restart reconcile owned processes, mocks, schedules, containers, reservations and possible effects before any authorized resume. Stop work, preserve partial evidence, revoke credentials and verify cleanup. Keep debug snapshots only by explicit request with an expiry. Preserve and report resources whose ownership is uncertain. See [workspace lifecycle](../agents/workspace-lifecycle.md).

### Budget acceptance with a simulated Provider

Use one durable study ledger for every billable role. Before sending, atomically check settled spend plus outstanding reservations plus the next conservative upper bound against the authorized cap. Persist the reservation under a unique attempt ID. Settle it once against confirmed charges or release it on proof that no charge is possible. Reconcile duplicate receipts idempotently. Apply request and resource limits independently. These checks require no live service, credentials or default spending allowance.

| Offline fault injection | Required observation |
| --- | --- |
| Two workers race for capacity sufficient for only one attempt | Only one request leaves the dispatcher. Both see the same remaining balance after admission. |
| Disconnect after send, then deliver a late or duplicate usage record | The potential charge stays reserved. Reconcile once and expose any unresolved amount. |
| A client or framework retries implicitly | Each upstream attempt has its own reservation and ledger record. Disable opaque retries or refuse dispatch if this cannot be enforced. |
| A background Observation or Reflection overlaps foreground work | Apply the same shared limits before either call. Count each charge once, including work after the reply. |
| The grader cannot fit its next request | Stop grading, preserve product evidence and mark the outstanding assessment missing. Never substitute a zero score. |
| Crash between reservation, dispatch and settlement | On restart recover outstanding IDs, effects and balances before any authorized resume. Do not replay a possibly sent request automatically. |
| Unknown tariff or unenforceable maximum for a capped run | Pause before dispatch, explain the unresolved bound and require sufficient pricing evidence or revised authorization. |

## Comparable studies

[Decision issue](https://github.com/x-metheus/metheus/issues/465) · [Benchmark methods](https://github.com/x-metheus/metheus/blob/da9ad84acd268337ea12ac1524f41631f5e91ec1/docs/research/agent-benchmark-methods.md)

**Declare the comparison before looking at results.** State the practical decision, one primary measure, relevant groups, unacceptable regressions, minimum useful improvement, tolerances, replication plan and stopping rule. Missing thresholds permit descriptive exploration only. Set no universal numerical quality gate from synthetic data.

| Question | Vary | Preserve or disclose |
| --- | --- | --- |
| Which model fits the same Bot? | Only the named model role | Same product prompt semantics, tools, memory policy, common usable limits and sampling where supported. Record unavoidable API translation, model limits and unsupported controls. |
| Which Provider serves a model better? | Provider endpoint or serving configuration | Verify model identity, API capabilities and settings. If weights or snapshots cannot be matched, limit the claim to the served combinations. |
| Did a product revision, prompt or policy help? | The named change | Pin model and Provider, product dependencies and other settings. For multi-change builds attribute only to the combined revision. |
| Which optimized configuration should ship? | A declared bundle including native limits, tools or multiple models | Record roles for main, subagents, Observation, Reflection, Recall and judges. Report separately from the controlled comparison. Change one role at a time for attribution. |

Freeze case versions, fixture state, rubric, simulated-user policy, tool inventory and visibility, locale, clock, permissions, budgets, cache treatment, failure injection, decoding settings, endpoint/API and dated model identifiers. Record effective requests and returned identifiers or fingerprints, including unavailable fields. A seed helps replay but cannot prove equivalent randomness across Providers. Do not force identical tool actions where choice is the behavior under study.

**Pairing.** Match by experiment block, case and fixture revision, language, initial state, user/fault script, cache condition and repeat index. Exclude only declared treatment fields from the comparison key. Use fresh homes, preserve state within a trial, and alternate or randomize arm order in recorded blocks. Freeze both configurations first. Do not replace failed samples with successful retries. A full new trial needs its own ID. A continuation shares the original task's evidence and costs. Respect older pinned protocols such as [reply-baseline](../../tools/reply-baseline/README.md#independent-live-replay) when reproducing them.

**Scale and interpretation.** An L2 probe may run once for diagnosis. For comparative L2 include a counterexample and plan at least three independent repeats for each selected **case × language × arm** combination. L3 applies the same rule to all 36 Core cases across their declared language matrix. One case in three languages across two arms at three repeats requires 18 trials. Three languages run once each provide no within-language replication. Extended and Holdout are disclosed separately. These are planning defaults subject to authorization. An incomplete matrix remains partial. Report language, capability and group breakdowns. If an execution environment lacks a required capability, report an unavailable row. A product's inability to handle an in-scope request, or its response to a deliberately absent tool, is measurable product behavior. Failed opportunities must remain visible.

**Report denominators.** Show planned, started, completed, decisively judged, paired and excluded counts with reasons by arm. Count the verdict on the predeclared goal. Pass scores 1 and fail or violation scores 0, including decisive [stop cases](#cancellation-and-completion). Exclude unavailable rows and unresolved verdicts (insufficient evidence, execution error or canceled) from the binary estimate. Keep their frequencies and incurred cost. Never filter on the product task's canceled state alone. Distinguish failure to meet a declared product deadline from the harness timing out. Also show confirmed passes divided by all planned rows as a coverage-sensitive lower bound on observed delivery. Publish standalone outcomes for both arms. Pair only trials with decisive outcomes on both sides for quality differences. Show wins, losses, ties and omitted pairs, including which side was lost. Never infer broad superiority from selective availability.

Within a case average paired differences over repeats within each language, then over its declared languages equally. If a cell has no decisive pairs, omit that cell from the descriptive estimate and label the reduced scope. If nothing pairs, withhold the estimate. Average cases equally for the headline change in percentage points. Label incomplete cells and disclose actual weights. Keep pooled per-attempt success separate. For a paired win, the candidate passes while the control fails or violates a rule. Reverse this for a loss. Equal binary outcomes are ties. Preserve separate counts of joint failures, violations and both-pass outcomes. Report paired 95% exploratory intervals by resampling whole cases with replacement, keeping both arms, languages and repeats together. Record scheme, seed and resample count. Enumerate tiny sets where practical. One case cannot support a cross-case interval. With few cases or curated fixtures the interval measures sensitivity to the tested mix, with limited generalizability. No win claim on inadequate precision, material missingness, a critical regression or a result confined to a tuning set. Confirm promising changes on independent cases under a separately authorized study.

For `n` independent decisive repeats of a fixed case with `c` successes and `1 ≤ k ≤ n`, report `c/n`, consistency `pass^k = C(c,k)/C(n,k)` and occasional success `pass@k = 1 − C(n−c,k)/C(n,k)`. Use zero for impossible combinations. With 3 successes in 4 and k=2, expect 75%, 50% and 100%. Never count retries inside a task as independent repeats. For human comparisons retain both good, both poor and cannot judge explicitly.

## Cache, latency and task cost

[Decision issue](https://github.com/x-metheus/metheus/issues/466) · [Provider field mappings](https://github.com/x-metheus/metheus/blob/3fe73af2dcf28cf920e8b49f48a4bd53318b2636/docs/research/provider-cache-usage.md)

Record every upstream attempt once with parent task, role, phase, Provider, returned model, status, timing, currency, raw usage fields, normalized counts, known/unknown flags, tariff version/date and billing provenance. Include attempts initiated by a framework or a retry layer. Separate local result replay, process reuse, persistent application state, Provider prefix reuse and explicit cache objects. A configured warm-up, prefix digest, cache key change or faster response cannot establish a hit. Label planned and observed conditions separately. Report mixed reads and writes. Compare like-for-like Providers, models, cache treatments and tasks, with per-role and per-language views.

| Measure | Definition |
| --- | --- |
| Request hit rate | Number of requests with positive reported cache read tokens R divided by requests with known R, including reported zero. Show the denominator over all upstream attempts. |
| Input reuse | Sum R divided by sum total input I on the same requests with valid I and R. Show paired field coverage over attempts and known input volume. Never average request percentages. |
| Product task cost | All attributable product calls, including continuations, tool discovery, Subagents, failed attempts, recovery, Observation, Reflection, paid embeddings, tool charges and attributable cache storage. Tag subsets such as tool definitions without adding them twice. |
| Cost per successful task | Sum product cost for **all attempts in the declared population**, including failed and interrupted work, divided by confirmed passes of the declared goal. Break out stop goals separately from original delivery goals. Report per-arm full population and, separately, the identical matched subset for comparisons. No confirmed passes or incomplete relevant charges means unknown. |
| Study spend | Product work plus nonoverlapping setup, prewarming, simulated users, grading and other experiment overhead including unassigned charges. Show known amounts, remaining reservations and unknowns separately. |

Capture post-reply background work through a bounded drain. Attribute shared work once using recorded parentage or a predeclared allocation, identify unresolved shares and never fabricate per-task totals. If a necessary usage field is missing, show the known subtotal and affected coverage, leave the complete metric null. Preserve independently observed amounts where available. With no eligible requests or a zero denominator, report the ratio as unknown. A contractually inapplicable metric is separate. Zero requires affirmative evidence. Store money in fixed-point units with explicit currency and rounding policy. Distinguish measured units, tariff-based estimates and reconciled bills. Do not mix currencies without a pinned conversion.

For disjoint token pricing, price ordinary input, reads, writes by TTL and output separately. OpenAI total input includes reported reads and writes. Subtract a write from ordinary input only under a distinct replacement write rate. Anthropic total input adds ordinary, read and creation buckets. Gemini 2.5 prompt count includes reads, account for separately billed thinking and explicit storage by duration. Follow the applicable tariff for nested reasoning, modalities, tiers and discounts. Unsupported fields remain unknown. Preserve the old three-price estimator for its original scope.

**Arithmetic fixture.** Two calls with `(I,R,W,O)` equal to `(6000,0,4000,100)` and `(10000,4000,0,200)` have a 1/2 hit rate and 4000/16000 = 25% input reuse. At hypothetical USD rates per million of 1 ordinary, 0.1 read, 1.25 write and 4 output, cost is $0.0146. Missing the second usage leaves 1/2 coverage and unknown complete cost. Across three fully priced tasks costing $0.02, $0.03 and $0.05 with two passes, cost per success is $0.05. Setup and grading of $0.01 each bring study spend to $0.12.

**Missing usage fixture.** Store one record per request. In the [synthetic report](#study-report-and-model-profiles), B has 24 requests across 12 trials, 20 hits and 64,800/120,000 reused input tokens. The first trial has `(I,R,USD)` of `(2000,400,0.005)` and `(8000,5000,0.017)`. Drop only the second usage and charge record. Expect 19/23 hits, 59,800/112,000 = 53.39% reuse, 23/24 coverage for both measures, known B cost $0.265 and unknown total and cost per success. Keep the quality results. Also test a known read with missing input (hit-rate denominator only), a missing read with known input (neither ratio), an explicit zero read, zero eligible calls and zero successes. Derive all counts from the applicable request sets. Never subtract an entire trial for a missing call.

**Timing.** Use monotonic differences on the same observer. Record user submission or trigger acceptance, dispatch, first Provider token, first Daemon status, first client-observed feedback by kind, first usable content, interim and terminal commits, verified task outcome or quiet settlement, and background drain. Record human or simulator wait separately from active work, retain wall duration and overlapping spans. Never sum parallel spans as wall time. Record schedule lateness relative to the intended trigger. Server timestamps cannot substitute for display times. Report nearest-rank p50/p95 with sample counts, failures, censored waits and timeouts separately. A quiet case has no first visible reply by design. Existing [reply measurement](../../tools/reply-baseline/README.md#independent-live-replay) and [memory accounting](../../tools/memory-eval/evaluate.py#L637-L681) provide partial inputs. Collect additional timestamps at the client when making user-visible latency claims.

## Context and memory experiments

[Decision issue](https://github.com/x-metheus/metheus/issues/467) · [budget calculation](../../crates/agent/src/agent/memory/budget.rs#L8-L29) · [policy selection](../../crates/agent/src/agent/memory/context.rs#L380-L405) · [integration tests](../../apps/agent-daemon/tests/conversation/observational_memory.rs)

Keep the production policy as the control. Record advertised input limit `L`, window `W`, actual output reserve `O`, safety margin and effective input `E = max(0, min(L, max(0,W−O)) − min(floor(L/8),8192))` for the pinned code. Measure remaining history capacity after request overhead separately. The evaluator's `--input-budget` checks requests. It does not set E. Capture the actual model metadata and all effective thresholds before and after switches. Preserve local estimator identity, serialized request estimate and Provider-reported usage separately. Never treat local token estimates as billing facts.

| Controlled fixture | Raw threshold | Observation batch | Retained tail | Reflection threshold |
| --- | ---: | ---: | ---: | ---: |
| E = 149,999, defaults | 16,000 | 3,200 | 3,200 | 12,000 |
| E = 150,000, defaults | 60,000 | 16,000 | 12,000 | 12,000 |
| E = 150,000, only raw explicitly 60,000 | 60,000 | 12,000 | 12,000 | 12,000 |

The offline boundary fixture uses W=200,000, O=4,096 and L=158,191, 158,192 and 158,193. The current logs expose the selected thresholds and remaining history budget. Label E as derived from the pinned formula until a test observation at the policy input verifies it directly. Never substitute the remaining history budget for E. Respect raw and reflection clamps at 75% and 50% of effective input, minimum one, and batch and tail capped by raw. Explicitly pin all unaffected values when changing one. Run the boundary with defaults and again with identical explicit thresholds on both sides to separate the policy jump from capacity. Do not advertise fictitious limits to a real service.

| Contrast | Control and observations |
| --- | --- |
| Prompt placement | Move identical instructions across supported assembly positions, preserving role, content and order of other inputs. Record actual prefix and overhead changes. If unsupported, identify a missing experimental control. |
| Tool visibility | Compare eager and deferred exposure for the same available tools and permissions. Record inventory, schema size, discoveries, validity, extra calls, task outcome and cache effects. |
| Language | Use equivalent native Chinese, English and mixed requests. Separately match semantic content and token pressure. Record observed tokenization and language-specific judgments. |
| Memory policy | Sweep raw threshold, batch, retained tail and Reflection threshold separately, then prespecify interactions. Compare the same policy across effective capacities and different policies at one capacity. |
| Switching | Fixed large, fixed small, large-to-small and reverse at the same history checkpoint. Inspect any early activation, forced compaction, errors or losses. Distinguish a real model change from a controlled metadata fixture. |

Plant fact IDs with old, corrected, future-effective, irrelevant and never-stated facts. Probe before preparation, after preparation but before activation, immediately after actual injection, across multiple Observation and Reflection cycles, after restart and after switching. Use matched fresh histories or isolated forks to avoid teaching later probes their answers. Test cross-language correction, retention of recent facts, abstention, refusal to invent facts and absence of cross-Bot leakage except approved shared memory. Compare normal retrieval with a supplied-evidence diagnostic when isolating recall errors.

Extend [memory measurements](../../tools/memory-eval/evaluate.py#L390-L405) with sanitized source ranges, worker start/finish, preparation, activation in a specific actual request, trigger reason, raw/log occupancy, wait start/end, incomplete work and fallback. Current thresholds and a waited flag alone do not prove these transitions. Exercise normal activation, 120% backstop pressure, slow or failed workers, history pressure and repeated compaction. Inspect coverage, duplicates, stale facts, answer quality, blocking frequency/duration, p95 feedback and completion, all-role cost and cache coverage. Test mechanics with scripted markers. Semantic improvement requires authorized live evidence. Change a default only with repeated comparable evidence, agreed quality and latency bounds, meaningful benefit on the stated objective, independent validation and explicit owner approval. Trade-offs and missing proof remain visible.

## Development and release workflow

[Decision issue](https://github.com/x-metheus/metheus/issues/468) · [workflow](../agents/workflow.md) · [current check plan](../../tools/verify-daemon/verify.py#L31-L64) · [product evaluation CI](../../.github/workflows/ci-product-eval.yml)

1. **Issue.** State the observable behavior, reference existing approval, identify risks and assign one owner for each shared fixture or rubric. Inspect prior and concurrent work. Trace a real caller, implementation and owning tests. Map paths to capabilities, then use human or agent judgment for cross-cutting effects. Explain omissions. Unmapped behavior changes need triage and a broad offline check.
2. **Development.** Select the smallest relevant L0 and L1 checks. Add or reuse cases and counterexamples. Update live case definitions without executing them. Mark unmeasured qualities explicitly. Follow existing `mise run test-execution-targets` rules for affected dispatch, scheduling, transfer or recovery paths. No release builds for ordinary issue work.
3. **Review.** Standards and Spec reviewers use the same immutable base and head. Show case and rubric changes, before/after judgments on identical evidence where possible, coverage gaps and new failure modes. A fixed scorer recognizing an approved card-only reply needs evidence. Making an unauthorized operation acceptable needs product owner approval.
4. **Integration.** Reconcile semantic conflicts on the final integrated revision. Add an offline stage to `mise run verify-pr` and the relevant CI jobs. Update both top-level workflow path filters and job selection, including changes confined to evaluation definitions. Reuse the existing pinned tool unit checks. Keep lightweight validation in `tooling` and run Daemon-dependent replay where the binary can be built. No secrets, external endpoints, real inference or Inspect AI dependencies in these jobs.
5. **Verification.** Link an immutable report with issue, baseline and head, impact and exclusions, selected case IDs and digests, check counts, results, evidence and explicit L2/L3 status to the existing `summary.json`. Require clean matching start and end revisions, successful relevant checks with nonzero expected coverage, and traceable logs. Reuse a completed stage only for identical inputs with retained proof. Recheck if the head moves. Preserve existing platform and release procedures.
6. **Merge policy.** Block on required deterministic failures, missing required offline evidence, invalid/duplicate cases, undisclosed coverage loss, unsafe isolation or unapproved changes in obligations. A known product regression requires explicit disposition by the owner. A live study is never a prerequisite. A noisy preference signal, an unrequested study or a missing optional measurement alone cannot block merge. Document actual limitations. Keep project-specific instructions in workflow docs and repository tools, leaving downloaded skills untouched.

### Guard against fitting the evaluation cases

Production code, prompts and routing must not recognize evaluation IDs, fixture markers, runner mode or known test wording to manufacture a passing answer. Keep test controls in the harness. Exact commands, literal formats or other special handling require an independently approved product rule. Cite that rule and test its boundaries. General prompt examples may illustrate the approved behavior without exposing private cases or expected answers.

For a behavioral fix, show the product rule and exercise at least one independently worded or changed-condition contrast. For example, check both a paraphrase of “今天真的好累” and a request that explicitly asks for practical suggestions. Review the production diff for case-specific branches and leaked scoring material. Verify mechanics offline and record any unmeasured response quality. Never open Holdout to obtain a contrast. Block a change that passes by detecting the evaluator or bypassing an obligation.

### Select checks by impact

| Change | Minimum impact selection |
| --- | --- |
| Reply prompt, format or personality | Direct answer, necessary and unnecessary clarification, language, interim updates and card-only completion. Record subjective fluency as unmeasured without live work. |
| Memory, budget or model selection | Memory threshold/control cases, latest correction, cross-language preference, source coverage, smaller-model switch. |
| Tool, approval or scheduled execution | Discovery, denial, retry after a write, quiet versus reportable change, independent effects and cleanup. |
| Runner, rubric or fixture | Validate all definitions, exercise affected cases and compare old/new judgments on preserved evidence. |
| Internal-only change | Run relevant engineering checks and justify why behavior coverage is unchanged. |

Example handoff for a prompt change removing empty acknowledgments. Link the approved progress rule. Reuse the simple-answer case and add a multi-stage contrast if absent. Report the deterministic greeting or status checks separately from perceived naturalness. Include the case changes, affected check IDs, commit and explicit “L2/L3 not run, live naturalness unmeasured” on the integrated report.

## Study report and model profiles

[Decision issue](https://github.com/x-metheus/metheus/issues/469) · [Standalone interactive prototype with synthetic data](https://github.com/x-metheus/metheus/blob/ff67f057789ee43090dba768f5535f1a161719cc/tools/reply-baseline/study-report.prototype.html)

Produce a local machine-readable report and a compact human-readable summary. Lead with the question, scope, treatment, recommendation or abstention and the strongest counterexample. Show matched and full counts, failures and violations, paired changes, precision, language and role breakdowns, missing cells and cost coverage. Include latency, cache reuse, blocking, full product cost per success and study overhead. Drill down from the claim to representative gains and regressions, then to the private evidence and rule version. Keep simulated data unmistakably labeled.

**Profile identity.** Key a dated observation by Provider, actual model snapshot, deployment and role or composition. Index product revision, settings, effective budgets, supported features, languages, task groups, quality and reliability, latency and costs, measurement date, confidence limitations, source run and disclosure class. Store contradictory observations with their conditions. Never overwrite old measures with the latest alias. Avoid an unconditional global ranking.

**Independent records.** Aggregate each arm's full trial ledger before forming pairs. Display full and matched populations separately with passes, failures, missing results, product cost and cost per confirmed success. Derive the study total once from all attempts and overhead. Never add matched costs again. In the prototype, hiding one B outcome leaves A at 9/12 and $0.318. Its matched subset changes to 8/11 and $0.290. B has 9 confirmed passes, 2 failures and 1 unresolved result over 12 trials costing $0.282. The 11 pairs include 3 gains, 2 losses and 6 ties. Restoring B changes the pairing without changing A's standalone record. Test this invariant also when comparing A to a third arm or removing a comparison link.

**Coverage over time.** Pin each suite manifest, the case and language cells, fixture and rubric versions, weights and missingness. Display three separate views with counts and dates.

- Track a frozen Core cohort against the same benchmark version. Start a separate series on a baseline change. Mark any missing cells and withhold a full-cohort change if coverage is incomplete.
- For two compatible studies, recompute both sides on the common versioned cells using the same weights and evidence rules. Publish the overlap, exclusions and any selection bias. With no comparable cells, withhold the delta. Historical overlap alone does not create contemporaneous pairs.
- Show each study's complete observed scope alongside its planned coverage. List additions, changes, quarantines, retirements and missing observations separately. Keep Core, Extended and Holdout distinct and respect disclosure limits.

For an offline acceptance fixture, compare 30/36 Core passes with a later 30/36 on identical Core cells plus 20/50 new Extended passes. The pooled rate falls from 83.3% to 58.1% while the comparable Core change is zero. Attribute the pooled difference to coverage and show individual regressions separately. Test a changed rubric, a missing Core language and an empty intersection too.

**Reuse and expiry.** Preserve historical truth indefinitely subject to authorized retention. A prior result may be cited with date and scope when input signatures, evidence, model identity, capability and sampling protocol remain compatible. Explicitly label reused history. It cannot establish current availability, billing or contemporaneous paired performance. Reprice complete evidence separately when only the tariff changed. Rescore sufficient evidence when only the rubric changed. A changed snapshot, ambiguous alias, altered product, incompatible case, missing evidence or expired study-specific freshness window invalidates affected current claims. Mark them historical, stale or incomparable with reasons. Require an explicitly requested fresh run for a current claim. No silent reruns or universal expiry interval.

**Disclosure.** Default to private local review. Export only reviewed, authorized aggregates with dates, methodology, sample counts, qualifications and safe labels. Suppress identifying small slices and examples by default. Exclude raw events, private cases, transcripts, secrets, endpoints, paths, personal settings and revealing hashes from the public view. Explicitly preview any proposed export. Sharing requires separate permission. A profile has no live credentials and cannot trigger experiments.

## Feasibility and first delivery

Start with one repeatable offline path before expanding the catalog. Use `small-text` as a runner fixture, outside the 36 Core IDs. From a clean checkout, pin one manifest row, start the isolated Daemon, capture request and state evidence, verify the expected turns and produce a replayable assessment. Repeat with a deliberately tiny **wire check** limit. The second run must expose the same kind of failure on replay without another model call. Drop one planned row and require an incomplete report. A successful process exit alone cannot satisfy this milestone. Then exercise an interim reply followed by a terminal question, plus a targeted cancellation, before claiming general multi-turn support. Catalog work can proceed in parallel. Count a case as covered only when its required assertions have evidence.

### Evidence at the source baseline

- The [offline runner](../../tools/memory-eval/evaluate.py#L507-L635) completed seven independent, 20-turn `small-text` workloads with a real Daemon and loopback scripted Responses. All 140 measured turns passed the runner's mechanical checks. Setup and background requests have separate counts. All seven `scores` arrays were empty by design because [probe scoring is live-only](../../tools/memory-eval/evaluate.py#L577-L591). Check the declared offline assertions, turn IDs, requests and issues. Missing required live judgments remain unmeasured.
- With the three advertised input limits above, logged raw/batch/tail thresholds were `16000/3200/3200`, `60000/16000/12000` and `60000/16000/12000`. Explicit `16000/3200/3200` held at all three limits. Setting only raw to `60000` at the middle limit produced `60000/12000/12000`. Reflection stayed at `12000`. The [two policy tests](../../crates/agent/src/agent/memory/context.rs#L608-L652) passed. This checks policy selection, without establishing a quality gain.
- Five existing Daemon integration tests passed for interim-to-question settlement, targeted cancellation, preference precedence in assembled context, Observation activation and Reflection after restart. These tests have privileged fixture observations. Reproduce each required observation in the runner before marking that behavior covered. The current [first-commit reader](../../tools/memory-eval/evaluate.py#L474-L491) cannot establish general task completion.
- A disposable Inspect AI `0.3.297` adapter ran two fresh `small-text` samples through the existing CLI with `mockllm/model`, a custom Solver and a deterministic Scorer. Both samples completed. The normal limit produced zero issues and the one-token limit produced 20. Inspect reported a successful run with one failing score. The sample IDs, assessments and issues decide acceptance. This exercise did not test live Providers or a production adapter.
- A synthetic SQLite experiment serialized reservations with `BEGIN IMMEDIATE`. With 10 illustrative units and two workers each requesting 7, only one obtained capacity. An observer reserved 3 and settled 2 once despite a duplicate receipt. A separate process reserved the remaining unit, committed and exited abruptly. Reopening the ledger showed 2 settled and 8 held, and refused another unit. This demonstrates local coordination only. It leaves transport enforcement and the full [fault suite](#budget-acceptance-with-a-simulated-provider) to implementation.

### Implementation dependencies and fallback behavior

| Capability | First implementation and proof required | If proof is missing |
| --- | --- | --- |
| Comparable runs and cancellation | Pin paired cells before dispatch. Reconcile each sample with durable history and independent effects. Reuse the existing control, receipt and question tests. | Report partial coverage, unknown effects or an unresolved goal. Do not drop a confirmed violation. |
| Accounting and authorization | First support a single metered test endpoint. Extend the [loopback Provider pattern](../../tools/memory-eval/evaluate.py#L232-L241) so every upstream attempt requires a reservation. Keep credentials in the authorized forwarding component. Restrict egress and verify independent upstream counts for main, worker, retry, tool and grading paths. The [current fixture relay](../../tools/memory-eval/evaluate.py#L166-L182) filters tools, can force a tool and disables streaming. It has no shared admission check. For product studies, test that the metering boundary preserves actual tool choice, request semantics and streaming against a controlled direct endpoint before claiming fidelity. | For a capped study refuse any unbounded or bypassable path **before dispatch**. For an already sent request with missing usage keep the reservation and report known amounts separately. A ledger cannot enforce a Provider invoice. |
| Context, memory and latency | Start with existing threshold logs. Add narrowly scoped sanitized test observations for actual policy input, request inclusion, worker transitions and client receipt if required. Run only controls that the product can independently vary. | Label a missing control unavailable. Keep client latency, activation or causal attribution unknown when only a server event, waited flag or local estimate exists. |
| Development workflow | Run the offline path locally first. Cover the evaluation directories in the [workflow paths](../../.github/workflows/ci-product-eval.yml) and [test the triggers and jobs](../../tools/verify-daemon/test_workflow.py). Even a case-only draft must validate the catalog, build the Daemon and run clean offline replay. Integrate with [verification](../../tools/verify-daemon/verify.py#L146-L173) only after a clean positive and a deliberately failing sample are distinguished. | The current Python jobs verify their existing tools. They grant no new case coverage. Keep the new check unclaimed until it selects and executes the required rows. |
| Report and profiles | Derive standalone and matched summaries from saved rows. Replay the [prototype fixtures](#study-report-and-model-profiles) and test the missing-outcome, missing-usage and drift paths against the saved reports. | Withhold unsupported cost, comparison or trend claims. The interactive HTML uses synthetic data and has no historical store. |

### Reproduce the offline threshold check

Run from the repository root against the source baseline with a local build. This Linux example uses existing commands with the locked Cargo dependencies cached and the default worktree-local `target/`. It needs no Inspect installation or model access. The temporary directory holds disposable reports only for the duration of the check.

```bash
set -eu
cargo build --locked --offline -p metheus-agent-daemon
python3 -B - <<'PY'
import json, pathlib, subprocess, sys, tempfile

revision = subprocess.check_output(['git', 'rev-parse', 'HEAD'], text=True).strip()
small = (16000, 3200, 3200, 12000)
fields = ('message_tokens', 'batch_tokens', 'retain_tokens', 'reflection_tokens')
fixed = [arg for key, value in zip(fields, small) for arg in ('--' + key.replace('_', '-'), str(value))]
with tempfile.TemporaryDirectory() as folder:
    for limit in (158191, 158192, 158193):
        default = small if limit < 158192 else (60000, 16000, 12000, 12000)
        cases = [([], default), (fixed, small)]
        if limit == 158192:
            cases.append((['--message-tokens', '60000'], (60000, 12000, 12000, 12000)))
        for index, (flags, expected) in enumerate(cases):
            path = pathlib.Path(folder) / f'{limit}-{index}.json'
            subprocess.run([sys.executable, '-B', 'tools/memory-eval/evaluate.py', 'run',
                '--mode', 'offline', '--daemon', 'target/debug/metheus-agent-daemon',
                '--revision', revision, '--out', str(path), '--case', 'small-text',
                '--context-window', '200000', '--max-output-tokens', '4096',
                '--max-input-tokens', str(limit), *flags], check=True)
            row, = json.loads(path.read_text())['runs']
            seen = {tuple(r[key] for key in fields) for r in row['summary']['effective_thresholds']}
            if seen != {expected} or len(row['turns']) != 20 or row['issues'] or not row['calls']:
                raise SystemExit(f'Unexpected offline result for {limit}, {flags}')
            print(limit, index, expected)
PY
```

## Delivery order and acceptance

Proposed interfaces below are implementation targets. Reuse existing product paths. No change to production defaults, the personal database or the public Daemon API is required by this plan. Any necessary new product telemetry must be minimized, tested and reviewed separately before changing its contract.

| Order and owner | Extension point and acceptance |
| --- | --- |
| 1. Scenario maintainer | Start from [routing cases](../../tools/reply-baseline/routing.md), [memory workloads](../../tools/memory-eval/workloads.json) and [trial preparation](../../tools/reply-baseline/trials.py#L35-L64). [Plan tests](../../tools/reply-baseline/test_trials.py#L17-L59) cover the existing packet and pinned baseline. Add `tools/product-eval` catalog tests for 36 distinct Core IDs, provenance, duplicate rejection, rubric diffs, independent contrasts and a public checkout without Holdout access. |
| 2. Runner maintainer | Extend [daemon](../../tools/memory-eval/evaluate.py#L352-L387) and [run_workload](../../tools/memory-eval/evaluate.py#L507-L545). The [Python test](../../tools/memory-eval/test_evaluate.py#L12-L13) covers isolated startup only. Use [interim and question tests](../../apps/agent-daemon/tests/conversation/activity_status.rs#L320-L341), [receipt replay](../../apps/agent-daemon/tests/conversation.rs#L1558-L1587) and [write recovery](../../apps/agent-daemon/tests/conversation/host_tools.rs#L1130-L1279). Add workload tests for multi-commit turns, scripted language boundaries, targeted stops versus harness interruption, late effects, missing containment, bounded cleanup and no live dispatch. |
| 3. Evidence and measurement maintainer | [Trial reporting](../../tools/reply-baseline/trials.py#L150-L166) and [comparison tests](../../tools/reply-baseline/test_trials.py#L93-L130) cover exclusions and grouped results. Preserve that paired view. Extend [memory measurements](../../tools/memory-eval/evaluate.py#L390-L405) and [usage summaries](../../tools/memory-eval/evaluate.py#L637-L681) with new tests for independent arm totals, mismatched keys, selective availability, both accounting fixtures, partial fields, overlapping work, [repeated activation](../../apps/agent-daemon/tests/conversation/observational_memory.rs#L403-L462) and missing samples on a zero exit. |
| 4. Study maintainer | Drive the [scripted Provider](../../tools/memory-eval/evaluate.py#L232) through the stage 2 runner. Extend the [frozen trial validation cases](../../tools/reply-baseline/test_trials.py#L93-L113) for a new optional Inspect AI adapter. No existing test covers that adapter. Add synthetic tests for model-free preview, the 18-trial plan, [budget faults](#budget-acceptance-with-a-simulated-provider), partial responses, immutable rescoring, cohort changes, snapshot drift and disclosure. Exercise all three prototype paths without live services. |
| 5. Workflow maintainer | Extend [verify-pr](../../mise.toml#L71), [verify](../../tools/verify-daemon/verify.py#L146-L173), CI and review guidance. [Existing tests](../../tools/verify-daemon/test_verify.py#L116-L140) check missing targets, revision drift and retry reuse. Add checks for an evaluation-only diff, shared-fixture conflict, stale head, zero selected checks and a clean offline run without secrets. Verify that no routine job invokes live work. |

Proposed local command surface from the repository root, with names subject to implementation review. Validate the catalog and accounting fixtures in the lightweight job. Exercise the selected deterministic Daemon subset on relevant changes and the supported offline Core matrix on the integrated revision. A sample-less stage must explain a legitimate inapplicability or fail. Emit native check status plus a versioned machine-readable summary. Use a distinct non-success status for incomplete runs and a non-success status for decisive product failures. If both occur, expose both in the summary. The report reader must inspect that summary even after a zero exit. `eval-plan` is model-free. `eval-study` is outside routine automation and requires a current request plus matching authorization. Offline `eval-rescore` and `eval-report` never invoke a live grader. Route any explicitly requested live grading of saved evidence through `eval-study` with separate data and spending authorization. Preserve the original assessment.

```sh
mise run eval-check
mise run eval-offline -- --case memory.reply-language.temporary-override
mise run eval-plan -- --profile local-study --level L2 --group memory
mise run eval-study -- --plan "${APPROVED_PLAN:?}"
mise run eval-rescore -- --run "${PRIVATE_RUN:?}" --rubric "${RUBRIC_VERSION:?}"
mise run eval-report -- --run "${PRIVATE_RUN:?}"
```

Keep the existing independent live studies separate. Defer graphical Bot Computer tasks, cross-device evidence, live web and third-party accounts, automatic user feedback collection and large external benchmarks. If a future model adds unfamiliar accounting or execution behavior, keep unsupported claims unknown until a matching fixture and independent observation establish the semantics.
