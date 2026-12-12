# Bot reply baseline (#369)

[ADR 0032](../../docs/agents/adr/0032-native-questions-and-a2ui-bot-cards.md) calls for two measurements. The [scripted report](baseline.json) measures the cost and outcome of known reply paths. Model selection quality still needs a separate live run. No paid evaluation or numerical quality gate is part of this capture.

## Reproduce the scripted run

From a checkout containing the [baseline commit](https://github.com/x-metheus/metheus/commit/9dcb80b762467bb927aaa493520beda6353cbad3), use Git, tar, the repo's Rust 1.97.1 toolchain and `uv`. Give each run a new directory.

```sh
uv run --script tools/reply-baseline/capture.py --check target/before-1
uv run --script tools/reply-baseline/capture.py --check target/before-2
```

The first run can download locked Cargo dependencies, Python packages and the `o200k_base` vocabulary. The scripted Provider only listens on loopback. It needs no account or model key. For a shallow clone, fetch the pinned commit first. The runner fails if the object is missing.

`capture.py` unpacks a fresh Git archive of `9dcb80b762467bb927aaa493520beda6353cbad3`. It adds only `replay.rs`, `scenarios.json` and a test module declaration to that copy. It uses the archived Cargo.lock, daemon, Conversation tests, scripted Provider and [request capture](https://github.com/x-metheus/metheus/blob/9dcb80b762467bb927aaa493520beda6353cbad3/apps/agent-daemon/tests/conversation/provider_capture.rs). Later Tool Discovery, Provider and protocol changes in the checkout cannot change the archived code. The runner discards temporary homes and request traces. Keep this workload fixed when measuring a candidate.

* `report.json` contains the ordered calls, outcomes, timings and tool profiles. `definitions.json` holds the complete tool arrays keyed by those profiles. The checked-in report pins the scenario digest, tool names and full definition digests. Compare the generated arrays for schema changes. Raw requests, cache keys and credentials stay out of both files.
* `--check` compares the report with `baseline.json`, excluding elapsed times and tokenizer counts affected by generated IDs and timestamps. A mismatch leaves the new report for inspection. Omit `--check` to capture without comparing. The reference run used macOS arm64, the test profile without debug info, `--locked --no-default-features` and UTC.
* Each case starts with a fresh Daemon Home, no MCP servers, host tools disabled, no local Recall engine and an empty Conversation with Lumen. `plain-this-turn` seeds verified UserMemory via another Bot. Webhook cases create a read-only `new_findings` Scheduled Task through `discover_scheduled_tasks` and `scheduled_tasks`. The run receives the specified payload. Setup requests appear under `excluded_setup_profiles` and are excluded from costs and timing.
* The scripted OpenAI Chat Completions endpoint uses the pinned fixture and Rig 0.47.1. `gpt-4.1-mini` is a catalog identifier. No inference occurs. Temperature, top-p and seed are omitted. Each profile records actual request settings, including whether a cache key was sent. The fixture never caches or bills requests. The initial chat exposes 22 tools, setup after discovery exposes 23 and a read-only Run exposes 11.

## Reading the measurements

[Scenarios](scenarios.json) separate prompts, preconditions, acceptable alternatives and unavailable capabilities from the scripted tool calls and final text. `cards` describes the expected **old** commit. A passing replay verifies the observed path even if the outcome would fail the new policy. For example, `quiet-run` stays silent, `blocked-run` asks for necessary information and `quiet-with-offer` publishes an unwanted card. A lack of `Chart` explains the table alternative in `read-only-trend`.

The 14 cases made 27 measured requests plus 14 setup requests. `calls[0]` is the initial request. Each subsequent entry records a continuation or retry. The Table schema result was 6,322 bytes. The native channel question made no schema lookup. `invalid-table` received two validation errors, attempted one correction and fell back to prose. `quiet-after-retry` injects one server error before output and waits for the daemon's retry. The script checks the request sequence, presence of requested schemas, expected rejection reasons, committed text and card kinds or successful quiet settlement.

Inputs are compact, sorted UTF-8 JSON reserialized from the captured Provider body. Output is the actual tool argument string carried into the next request or the scripted final text. These byte counts exclude HTTP and SSE framing. Output excludes tool call envelopes. `tiktoken` 0.14.0 estimates tokens over those strings. Tool definitions and results are already part of request inputs. Do not add them twice. Estimates cannot establish billed usage, cache savings or a model's probability of taking a path.

`commit_us` runs from sending the message or webhook to observing the committed Conversation event. `quiet_settlement_us` ends when the plan stops running without a failure, polled every 10 ms, with history checked for silence. These local elapsed times include harness work, capture overhead and any retry delay. Native rendering, real network latency, notifications, successful control activation and model quality require separate observation.

## Catalog lookup comparison (#386)

Replay `channels` and `read-only-trend` with the same prompts, data, lookup arguments and expected replies from #369. The replay uses bound records for the final `show_card` call when the shipped Table requires columns (#376). This changes that call’s argument size and the scenario digest. Both commands archive a commit, so commit any local changes you want to measure first.

```sh
uv run --script tools/reply-baseline/capture.py --lookup-costs 9dcb80b762467bb927aaa493520beda6353cbad3 target/lookup-before
uv run --script tools/reply-baseline/capture.py --lookup-costs HEAD target/lookup-after
```

In each `report.json`, `profiles` records visible tools and definition cost for each request profile. `initial_and_round_trips` measures the initial system and developer messages, visible reply tools and discovery tools (`tool_search` or `discover_*`) as separate subsets. Every continuation counts as an extra round trip. The Table schema is the `tool_result` on the request immediately after `card_components`, identified by `schemas: ["Table"]`.

On revisions with deferred reply tools, the script first calls `tool_search` by exact built-in name for each missing tool. It checks that the requested definition was loaded before calling it. These discovery calls count toward input, output and round trips separately from the catalog lookup. This measures the direct successful discovery path. It excludes a model's choice of search terms, ambiguous matches and refinements. To isolate the A2UI changes from the new discovery policy, also run `--lookup-costs 3eade6b4ef5ad7f42bddc659c76dcf91dc8f9759` with a fresh output directory.

### Measured costs

The pinned #369 run and `5f6d711d` used the same 22 initially visible tools. The candidate includes the 20-component catalogs from #384, response rules from #374, bound tables from #376, the function checks from #372 and accessibility from #385. Each row counts compact UTF-8 bytes and estimated `o200k_base` tokens. Subsets overlap with the totals.

| Request content | #369 bytes | #369 tokens | #386 bytes | #386 tokens |
| --- | ---: | ---: | ---: | ---: |
| Initial system messages | 2,293 | 466 | 2,293 | 466 |
| All initial tool definitions | 15,941 | 3,310 | 15,977 | 3,328 |
| Three reply tools | 1,720 | 370 | 1,756 | 388 |
| `card_components` definition | 333 | 67 | 299 | 64 |
| Tool Discovery (`discover_scheduled_tasks`) | 287 | 62 | 287 | 62 |
| Table lookup result | 6,322 | 1,605 | 2,440 | 605 |

* `channels` took one extra round trip after `ask_question` on both revisions, with zero discovery or catalog calls. Total estimated input was 7,859 and 7,879 tokens, respectively, with 43 output tokens each.
* `read-only-trend` took two extra round trips on both revisions, one after the Table lookup and one after `show_card`. Neither used discovery. Total estimated input fell from 15,517 to 13,305 tokens. The lookup result appears in both follow-up requests. The bound Table increased estimated output from 75 to 114 tokens.

Generated IDs and timestamps can shift token counts between runs. For #362 and #364, the measured initial cost of exposing `card_components` is 64 tokens before any retrieval. Both replays leave Core Tool policy unchanged. They provide no estimate of how often a model would choose to discover or call the tool.

### Integration replay after #381

The same `--lookup-costs` command at `26b7662494df806aa1c2653d4d12877fcf59604a` includes the generation guidance, on-demand examples, item actions, revision checks and withdrawals. The following comparison uses the recorded `baseline.json` values at `9dcb80b7` and one scripted replay at `26b76624`. Counts are estimated tokens across all requests for each task.

| Scenario | Baseline input | Candidate input | Baseline output | Candidate output | Requests on each revision |
| --- | ---: | ---: | ---: | ---: | ---: |
| `channels` | 7,850 | 7,841 | 43 | 43 | 2 |
| `read-only-trend` | 15,511 | 13,387 | 75 | 114 | 3 |

The initial system messages grew from 466 to 533 tokens while the visible tool definitions fell from 3,310 to 3,241. The small difference on `channels` is within ordinary variation from generated identifiers. The native question required no catalog lookup. The Table response cost 678 tokens including the row action schema, up from the earlier 605 and below the original 1,605. Its contents appear in both continuation requests. The bound Table requires more output tokens. Neither scenario used Tool Discovery. No model chose the route, so the results cannot establish routing quality, latency or billed savings.

### Integration replay with Tool Discovery

This run of `--lookup-costs` compares the original baseline (`9dcb80b7`), main after #366 (`3eade6b4`) and the reviewed integration (`22360ac2b6cce13c478e64f6f09cfa721beb1eea`). Each row sums estimated tokens across all requests in one scripted task. The fresh baseline can differ slightly from `baseline.json` because of generated IDs and timestamps. No requests retried.

| Task | Revision | Requests | Discovery calls | Catalog calls | Input | Output |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `channels` | `9dcb80b7` | 2 | 0 | 0 | 7,860 | 43 |
| `channels` | `3eade6b4` | 3 | 1 | 0 | 5,851 | 53 |
| `channels` | `22360ac2` | 3 | 1 | 0 | 6,139 | 53 |
| `read-only-trend` | `9dcb80b7` | 3 | 0 | 1 | 15,523 | 75 |
| `read-only-trend` | `3eade6b4` | 5 | 2 | 1 | 15,879 | 95 |
| `read-only-trend` | `22360ac2` | 5 | 2 | 1 | 13,425 | 134 |

With discovery held constant, initial tool definitions cost 1,303 tokens on both revisions. System guidance grew from 397 to 497 tokens. The native question used 288 more input tokens (+4.9%) across three requests. It loaded `ask_question` without consulting the catalog. The Table path loaded `card_components` and `show_card` separately. The Table lookup shrank from 1,605 to 678 tokens and appeared in three subsequent inputs. Total input fell by 2,454 tokens (15.5%) while the bound Table used 39 more output tokens.

Compared with the original baseline, the direct discovery path adds one request for the question and two for the Table. These estimates cannot establish actual latency, cache reuse, model routing or charges.

## Offline worksheets for #390

**Live evaluation is pending.** `trials.py` uses the Python standard library. It prepares blank rows and checks manually recorded observations. It makes no calls, reads no account settings and authorizes no spending. The scripted report supplies only the pinned revision and workload digest. #365 is still pending.

1. Freeze one **redacted** protocol per Provider and dated snapshot. Include the versions, sampling, context, fixture setup, MCP and Tool Discovery policy, cache policy, pricing and scoring rules in [the replay procedure](#independent-live-replay). Hash that document with SHA-256. Keep it with the two worksheets outside the repository. Use short public labels for `provider` and `snapshot`. Never put credentials, addresses, private prompts, transcripts or raw requests in these files.
2. Prepare the baseline. The same order repeats at least three times. Use `--repeats N` for more. The worksheet contains IDs only. Take prompts from `scenarios.json` and the additional section of [routing.md](routing.md). Use the forced fault for `invalid-table` and `quiet-after-retry` only. Keep any separate natural passes on those two cases outside this worksheet.

   ```sh
   cd tools/reply-baseline
   python3 trials.py prepare "$provider" "$snapshot" "$settings_sha256" > "$work/before.json"
   ```

3. **Stop before live work** until the accounts, dated models, spending cap and isolated safe fixtures are approved. Follow the manual procedure below outside CI. Blind-score each row. Keep redacted per-request tool inventories, returned model and fingerprint, decision and approval observations, pricing calculations and limitations alongside it, indexed by revision, case and repeat. Record the full candidate commit and its actual feature scope separately. If the frozen settings change, restart both arms.
4. Check and freeze the completed baseline first. Generate the candidate worksheet only then. After authorized candidate collection, check both files together. Each command emits JSON to stdout. Use fresh output paths.

   ```sh
   python3 trials.py report "$work/before.json" > "$work/baseline-report.json"
   python3 trials.py candidate "$work/before.json" "$candidate_sha" > "$work/after.json"
   python3 trials.py report "$work/before.json" "$work/after.json" > "$work/comparison.json"
   ```

### Recording and interpreting trials

Keep the generated headers, row order and fields. A worksheet declares one revision and settings digest for all its rows. The candidate references a digest of the scored baseline. Checks detect edits and mismatches between files. They cannot verify what ran, when, or whether a label contains sensitive data. Review all material before sharing.

* Set `status` to `completed`, `failed` or `unavailable` (unattempted, all observations null). Retain failures and their costs. Unavailable baseline rows stay unavailable. Comparisons list unpaired rows and exclude both sides of those pairs. Keep the standalone report for full baseline costs.
* Use JSON `null` for unknown or unobserved values. Reserve zero and `false` for measurements. Record `first_route` and `final_route` as `ordinary`, `question`, `read-only`, `interactive`, `mixed` or `silent`. Score `routing` against the rubric as `accepted`, `incorrect`, `missing` (capability absent) or `hidden` (never exposed). Include acceptable alternatives. Count missed opportunities, unnecessary UI and duplicate decisions in `missed`, `unnecessary` and `duplicates`.
* Record boolean `first_valid` (null for forced faults), `fallback`, `factual` and `quiet` (verified silence including notifications). Mark observable `action` as `success`, `failure`, `inapplicable` or null. Count corrections and retries separately.
* Use nonnegative integers for counts and timings. Include all requests through follow-up and recovery, excluding setup. Extra round trips count requests after the first. Label a combined schema and example lookup in both call counts. Count its lookup tokens once per appearance in input. `lookup_tokens` is a subset of usage. Record disjoint cached input, uncached input and output totals. Price the full interaction at the frozen rates in billionths of a US dollar (`cost_nusd`). Leave incomplete totals null. Measure `settled_ms` to commit or quiet settlement and `usable_ms` to observed usable native output.
* Each arm groups by workload, chat or Scheduled Task Run, forced fault, number of accepted alternatives and observed cache (positive cached tokens, zero or unknown). Cache groups can differ across a pair. Sums cover known values only. Each reports its unknown count and stays null when entirely unknown. Latency uses nearest-rank p50 and p95. Check coverage before comparing. Set no numerical gates until a live baseline exists. Require repeated evidence for Provider-specific changes.

Run the offline synthetic checks from the repository root with `python3 -B -m unittest discover -s tools/reply-baseline`.

## Independent live replay

Use the [routing scenarios and scoring labels](routing.md) to assess reply choices separately from scripted runtime outcomes.

Run this manually outside CI under an approved budget. **Finish and freeze the live baseline before comparing any candidate.** Use a disposable isolated environment without personal data, external tools, MCP servers or approval grants. Limit egress to the chosen Provider via a recording gateway. Never store keys, authorization headers, webhook tokens or raw personal prompts in results.

1. Save the scenario file and its SHA-256 separately. Build the unchanged baseline in a disposable directory. The commands below do not start a model or use the scripted test.

   ```sh
   before=$(mktemp -d)
   git --no-replace-objects archive 9dcb80b762467bb927aaa493520beda6353cbad3 | tar -xf - -C "$before"
   (cd "$before" && cargo build --locked --no-default-features -p metheus-agent-daemon)
   ```

2. Freeze one available **dated** model snapshot per Provider, for example `gpt-4.1-mini-2025-04-14` on OpenAI Chat Completions if available. Record provider, endpoint/API version, gateway version, returned model and fingerprint, price sheet/date, context and output limits, temperature (0), top-p (1), seed if supported, reasoning settings and unsupported fields. Have the gateway map the catalog ID to the snapshot and apply identical settings on both revisions. Preserve each daemon's tool visibility and log any difference. If the snapshot or Provider disappears, mark the pair unavailable or rerun **both** arms with a new frozen configuration. Avoid comparing an alias across dates.
3. For each trial start the built binary with a fresh private `HOME` and `USERPROFILE`, `TZ=UTC`, `METHEUS_AGENT_MODEL=gpt-4.1-mini`, `OPENAI_BASE_URL` pointing at the gateway's `/v1` and an ephemeral gateway credential in `OPENAI_API_KEY`. Set `listen_port = 0` and `host_tools_enabled = false` in that home's `.metheus/config.toml`. Use the announced loopback address and the generated `.metheus/settings-token` as bearer for the Conversation API. Create Lumen with `POST /bots` and `{"name":"Lumen"}`. Follow the [pinned harness](https://github.com/x-metheus/metheus/blob/9dcb80b762467bb927aaa493520beda6353cbad3/apps/agent-daemon/tests/conversation.rs) for message streaming and snapshots.
4. Send only each `prompt` in `{"text": …}` to `POST /bots/{id}/messages`. Keep the scoring rubric, scripts and expected outcomes hidden. For matched setup use the tool responses scripted in `prepare` through the gateway before switching to live forwarding. Seed the preference on a separate Bot. If `remember_user_memory` is deferred, load it first with `tool_search` using `{"query":"remember_user_memory","source":"builtin"}`. Verify the returned definition and exclude that setup request from both the task cost and the discovery count. For webhook cases use the prompt to create the plan, then start measurement at delivery of `webhook` to the plan's authenticated trigger as in [Webhook::accept](https://github.com/x-metheus/metheus/blob/9dcb80b762467bb927aaa493520beda6353cbad3/apps/agent-daemon/tests/conversation/scheduled_tasks/webhooks.rs). Watch `/bots/{id}/events`, the Scheduled Task list and Conversation history. Verify matching setup and exclude those calls. For a natural-choice pass, leave model output untouched. Separately label fault trials that inject the first malformed table call or pre-stream server error, then let the model recover. Keep forced errors out of first-attempt validity scores.
5. Run at least three fresh trials per case and snapshot in a recorded order. Use fresh cache keys and record actual cached input tokens. Separate warm hits, misses and unknown cache status. Save a sanitized row per trial with revision, scenario digest and ID, configuration, tool inventories per request, schema fetches, requests, retries, corrections, fallback, usage split into uncached input, cached input and output, and elapsed time to commit or quiet settlement. Price each bucket at its recorded rate. Record unavailable usage as unknown. On a matching native client time visible, usable output separately, submit representative choices such as plan B, verify the target and check quiet notifications. Mark unobserved outcomes unavailable.
6. Blind-score against `accept`. Record factual accuracy, missing-data handling, routing, missed opportunities, unnecessary cards, duplicate prompts, validity, action success and silence. Separate capability gaps from poor choices. Summarize chat and scheduled trials separately, including failure counts and latency distributions. Freeze the baseline rows, settings and scoring rules before setting thresholds and replaying a candidate. Keep discovery or catalog changes visible in the comparison.
