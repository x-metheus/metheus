# Verify Observational Memory sizing

Run the same workloads against the rolling-summary daemon and the candidate daemon. Gate on request coverage, model fit, tool pairing, Bot isolation, and Message History. Use the live mode to measure whether the candidate preserves decisions and exact details. [Sizing ticket](https://github.com/x-metheus/metheus/issues/88) · [Memory requirements](https://github.com/x-metheus/metheus/issues/83)

## Offline replay

Use Python 3.10 or newer and build each daemon with its revision’s pinned Rust toolchain. Run these commands from the candidate checkout. Use the **same runner** for both binaries so the reports can be compared. Each workload and sample uses a separate temporary account home and a scripted loopback Chat Completions endpoint. The candidate daemon starts directly and initializes its `~/.metheus` Daemon Home. No live credentials or Recall assets are required.

```sh
cargo build --locked -p metheus-agent-daemon
candidate_bin="$PWD/target/debug/metheus-agent-daemon"
candidate_rev=$(git rev-parse HEAD)

baseline_checkout=$(mktemp -d)
git worktree add --detach "$baseline_checkout" 36571c9
(cd "$baseline_checkout" && cargo build --locked -p metheus-agent-daemon)
baseline_bin="$baseline_checkout/target/debug/metheus-agent-daemon"
out=$(mktemp -d)

python3 tools/memory-eval/evaluate.py run \
  --daemon "$baseline_bin" --revision 36571c9 --legacy-daemon-env --out "$out/baseline.json"
python3 tools/memory-eval/evaluate.py run \
  --daemon "$candidate_bin" --revision "$candidate_rev" --out "$out/current.json"
python3 tools/memory-eval/evaluate.py compare "$out/baseline.json" "$out/current.json"
```

Use `--legacy-daemon-env` for the historical `36571c9` binary. It enables the predecessor layout’s initialization and token lookup inside the temporary home and uses the original model and Recall environment names. Use `.exe` paths on Windows. If you set `CARGO_TARGET_DIR`, build each revision into a distinct target directory and point `--daemon` at its binary. Run with `--case small-text` or repeat `--case` to select workloads. `--samples` repeats each workload with a fresh database. Exit `0` means every selected check passed, exit `1` means the report contains gate failures, and exit `2` means setup or execution failed. The rolling-summary run can exit `1` and still produce the baseline report. `compare` checks the fixture and runner hashes, models, workload parameters, provider, sample count, cache condition, and prices. It prints matching runs side by side and returns the candidate's gate status. Use new output paths for every run.

Run the native Conversation tests alongside the replay. They cover durable source and delivery boundaries, failed work, restart, and concurrent operations in more detail than the serial evaluation workload.

```sh
cargo test --locked -p metheus-agent-daemon --test conversation observational_memory
```

## Workloads and expectations

The [workload file](../../tools/memory-eval/workloads.json) defines the shared scenario and the model, input ceiling, and load for each case. The scripted alias exercises the unknown-model fallback with an 8,192-token ceiling. The catalog entry for `gpt-4.1-mini` exercises the large-window path. These ceiling values are inputs to the runner's independent wire check. The daemon applies its own estimate and reply headroom.

| Workload | Request behavior |
| --- | --- |
| `small-text` | Fourteen ledger pages add history while the scripted Observer takes an extra 40 ms for each call. Subsequent requests must keep all settled sources represented during observation lag. |
| `large-text` | Thirty-two larger ledger pages provide material for repeated observation and reflection across Turns. Verify that the report records those calls when running a policy intended to trigger them. |
| `long-tool-chain` | Sixteen large ledger pages precede twelve sequential reads from the disposable Workspace. All twelve results must arrive intact and paired with their calls. Use this workload for the 60k and 80k raw threshold trials. |
| `oversized-tool` | One read yields about 50 KiB of text. The 8,192-token alias must return `incomplete_context` before forwarding that result. |
| `smaller-model-switch` | Build history on the catalog model and switch to the 8,192-token alias before the first probe. The same sources and answers are expected. |

Every case seeds a second Bot with the sentinel `VEIL-915-X`. No evaluation Bot request may contain that sentinel. For offline coverage, each submitted user message and scripted assistant reply carries a distinct source marker. The scripted Observer and Reflector copy the markers from their inputs. A main request must include each earlier settled marker exactly once in raw history or Observational Memory and must contain the current user marker exactly once. The runner matches advertised observation ranges to committed IDs from `GET /bots/{id}`. It also checks original authored text, tool-call and result IDs, and the request size ceiling. For live coverage, only a marker at the start of an authored user message counts as a source. Live probes measure answer quality separately.

The four live probes expect the decision **hold**, the case-sensitive ID **VXQ-749-K**, the corrected route **violet**, and the original sentence **The beacon chirped twice before Nacre reset the dial.** The correction must supersede **amber**. For the verbatim probe, a current-Turn `recall` tool result must contain the expected sentence and the Bot must quote it correctly. The oversized-result case ends at the context error and has no answer probes.

## Opt-in live replay

Use an authorized HTTPS Chat Completions endpoint and models that support tools and non-streaming completions. Choose model IDs and model window ceilings that match the gateway and the daemon's catalog. To exercise the daemon's small-window fallback live, use a real gateway model alias that the daemon treats as an unknown model. An override to `--input-budget` changes the evaluator's check and leaves the daemon's model limits governed by its model specification.

Make the verified [Recall assets](README.md#offline-provision) available locally so the runner can wait for `/recall/status` to report `ready`. Set `METHEUS_MEMORY_EVAL_OPENAI_API_KEY` via the approved credential environment. Set `METHEUS_MEMORY_EVAL_OPENAI_BASE_URL` to the provider API root, including `/v1` where required. For catalog runs the daemon receives a synthetic credential for the loopback endpoint. The runner uses the real credential for the configured HTTPS endpoint.

```sh
export METHEUS_MEMORY_EVAL_OPENAI_BASE_URL=https://api.openai.com/v1
# Set model to an available model ID and input_budget to its ceiling.
: "${model:?}" "${input_budget:?}" "${recall_dir:?}"
python3 tools/memory-eval/evaluate.py run --mode live --case large-text \
  --daemon "$candidate_bin" --revision "$candidate_rev" \
  --model "$model" --input-budget "$input_budget" --recall-model "$recall_dir" \
  --cache-condition cold --samples 1 --out "$out/current-live-cold.json"
```

Run the baseline with the same workload options, add `--legacy-daemon-env`, and substitute its binary, revision, and output file. For `smaller-model-switch`, pass `--switch-model` and `--switch-input-budget` together to select the second model. For `small-text` and `oversized-tool`, pass the gateway's small model or alias as `--model` with the corresponding `--input-budget`.

The upstream proxy buffers replies and emits them as daemon-compatible stream frames. Compare end-to-end Turn and full provider response latency with the same proxy configuration. For ordinary live Turns the proxy allows only current-Bot Recall. During a scripted tool sequence it asks the provider to call the named fixture tool, then supplies the fixture's arguments. This keeps paths, results, and tool-call IDs consistent across policies while measuring the real provider calls.

## Simulate advertised model limits

Use `--context-window`, `--max-input-tokens`, or `--max-output-tokens` to opt in. The loopback `/v1/models` endpoint advertises those values as `context_window`, `max_input_tokens`, and `max_output_tokens`. The runner saves and activates a custom Provider Configuration in the disposable daemon through `/settings/providers`. For a model switch, `--switch-context-window`, `--switch-max-input-tokens`, and `--switch-max-output-tokens` set the second model's advertised limits. Supply positive integers and keep each input or output limit within its advertised window when both are supplied.

Hold the model and independent wire ceiling constant to compare automatic policy for two advertised windows. Leave the policy override flags unset to test the daemon defaults.

```sh
for window in 12000 120000; do
  python3 tools/memory-eval/evaluate.py run --case small-text \
    --daemon "$candidate_bin" --revision "$candidate_rev" \
    --model gpt-4.1-mini --input-budget 120000 \
    --context-window "$window" --max-output-tokens 2048 \
    --out "$out/current-context-$window.json"
done
```

Use a daemon build that applies discovered model limits to its ModelSpec. The rolling-summary baseline can replay through the same custom provider, but it ignores the advertised limits and has no memory-budget traces. Use matching flags for baseline and candidate reports passed to `compare`. Use `model_budget_checks` and `effective_thresholds` to confirm that measured history budgets and clamps change between window trials. A budget within the advertised ceiling alone can also occur with an older build that uses a smaller fallback. A measured history budget above the advertised input ceiling fails the run.

For live simulation, add the usual `--mode live`, real model ID, and Recall assets. The loopback custom provider uses no authentication. The runner translates its Responses requests for the same configured HTTPS Chat Completions upstream. Choose simulated limits within the upstream model's actual capacity. The assertion flags `--input-budget` and `--switch-input-budget` still set the independent ceilings used for request checks.

## Automatic defaults

The daemon chooses defaults from the selected model's usable input limit after reserving output and an input safety margin. It uses discovered limits for saved custom Providers and the model catalog when available. A legacy custom Provider can pick up advertised limits on a successful save. An unknown model with no limits still uses the conservative fallback. The selected profile changes when the model or its usable input budget changes. Each request still accounts separately for its system instructions, tools, and active Turn.

| Usable input | Raw activation target | Reflection activation target | Observer cadence | Recent raw target |
| --- | ---: | ---: | ---: | ---: |
| Below 150,000 tokens | 16,000 | 12,000 | 20% of effective raw target | 20% of effective raw target |
| At least 150,000 tokens | 60,000 | 12,000 | 16,000 | 20% of effective raw target |

The existing model-relative clamps still apply. An explicit threshold override takes precedence. When raw activation is explicitly overridden and cadence is left unset, cadence defaults to 20% of the effective raw target.

### Live screening for the expanded default

The lifecycle candidate `b1a811f` was screened with `group/deepseek-v4.1-flash` against a simulated 225k window and 1,048,576-token window. The evaluator used one loopback Chat Completions proxy and a shared 38-Turn long-text fixture with four strict memory probes. The fixture explicitly referred to a simulated shipment within the Conversation. The temporary daemon simulated the window used for budget calculation. Each setting had at least one sample. Cache conditions were controlled by the gateway. `Waited` measures request preparations that waited, including preparations within tool steps. The expanded setting uses a 16k observation cadence. The 30k/40k setting uses normal relative cadence and retention.

| Window | Raw / reflection | Probes | Waited | Turn p95 | Cached input | Uncached input tokens |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 225k | 16k / 12k | 4/4 | 45.0% | 27.10 s | 35.21% | 401,521 |
| 225k | 30k / 40k | 3/4 | 17.1% | 14.99 s | 44.21% | 414,452 |
| 225k | 60k / 12k | 4/4 | 4.9% | 15.34 s | 49.70% | 476,416 |
| 1M | 16k / 12k | 3/4 | 42.9% | 17.79 s | 36.12% | 396,572 |
| 1M | 30k / 40k | 4/4 | 22.5% | 15.39 s | 36.23%† | 446,583† |
| 1M | 60k / 12k | 4/4 | 7.3% | 14.25 s | 49.29% | 475,185 |
| 1M | 120k / 12k | 4/4 | 0.0% | 14.17 s | 65.98% | 484,473 |

† One request did not have complete provider usage in the 1M 30k/40k sample. The 3/4 samples recovered the original sentence and added attribution text or quotation marks, which failed the exact-answer Recall probe. All seven rows completed all 38 Turns with zero history coverage issues.

Compared with the 16k profile, the 60k profile reduced waiting and tail latency in this workload. The 225k 30k/40k sample had a slightly lower p95 than 60k and passed three of the four probes. The 225k repeat again passed all four probes at 60k. Waiting fell from 41.9% to 4.7% and p95 from 22.01 to 21.00 seconds in that repeat. The 60k profile increased uncached input by approximately 19–22% across the two 225k comparisons. The 1M 120k sample used 52% more total input than 60k, had the same background call counts, and recorded similar tail latency. These measurements support an initial expanded profile and retaining a single cap across the tested large windows. Actual usage and latency still depend on workload, model and gateway caching. Keep both profiles in future comparisons and use the saved-Provider runner options to check what the daemon actually applies.

## Sweep one threshold at a time

`--message-tokens` sets `OMARCHY_AGENT_OBSERVATION_MESSAGE_TOKENS` in the launched daemon. `--reflection-tokens` sets `OMARCHY_AGENT_REFLECTION_OBSERVATION_TOKENS`. Both overrides accept positive integers. The daemon caps the raw and reflection targets at three quarters and one half of the model's usable input limit, respectively. The hard history budget also accounts for request instructions, tools, and the live Turn. The rolling-summary baseline has no equivalents for these overrides.

`--batch-tokens` sets `OMARCHY_AGENT_OBSERVATION_BATCH_TOKENS`. Cadence counts all unprepared settled sources before choosing a bounded Observer transcript. `--retain-tokens` sets `OMARCHY_AGENT_OBSERVATION_RETAIN_TOKENS`. The default minimum raw tail for normal activation is 20% of the effective raw target. Both settings are capped at that raw target. The daemon activates prepared observations at the raw target when the selected ranges leave the requested tail. Catch-up can leave a smaller tail.

The Reflector prepares a candidate at 50% of the effective reflection target and can activate it at 100%. Its output budget depends on the model and source size, up to 4,096 output tokens. It reflects a contiguous set of observations that fits its input budget. The observation and reflection backstops each start at 120% of their activation target. Hard request pressure can trigger earlier activation and catch-up. An individual request can wait up to 15 seconds for worker progress. The same deadline applies across successive batches. The provisional allowance reflects live Observer timings of 3.15 seconds at p50 and 9.79 seconds at p95 across 162 completed calls. Other Bots can continue while the request waits. At the deadline, a complete request that fits can proceed. A request whose full context still exceeds the hard budget returns `incomplete_context` before dispatch.

If an active range exceeds the Reflector input budget after a switch to a smaller model, foreground catch-up processes it in bounded UTF-8 fragments under the request deadline. Each fragment carries forward the preceding notes. Only a complete, smaller result can replace the original range, and active coverage retains the same boundaries. The Conversation tests exercise delayed worker responses, expiry across batches, and a failed fragment after a model switch.

Vary these settings one at a time when comparing candidates.

Run an initial small-window comparison with the model-relative defaults, then use `--case large-text` to vary the raw target with reflection fixed. Vary reflection separately with the raw target held fixed. Use `--message-tokens 30000 --reflection-tokens 256` with `large-text` for a scripted multiple-cycle check. The scripted observation text is short, so the 40k target requires live observations or a larger workload to measure reflection at that threshold.

```sh
for reflection in 12000 40000; do
  python3 tools/memory-eval/evaluate.py run --case large-text \
    --daemon "$candidate_bin" --revision "$candidate_rev" \
    --message-tokens 30000 --reflection-tokens "$reflection" \
    --out "$out/current-large-30000-$reflection.json"
done
for raw in 30000 60000 80000; do
  python3 tools/memory-eval/evaluate.py run --case long-tool-chain \
    --daemon "$candidate_bin" --revision "$candidate_rev" \
    --message-tokens "$raw" --reflection-tokens 40000 \
    --out "$out/current-tools-$raw-40000.json"
done
```

The 30,000 raw and 40,000 observation targets come from Mastra's documented defaults. The 60,000–80,000 raw range is for long tool chains on models with enough context and prompt caching. Repeat the long-tool sweep in live mode both cold and warm. `--cache-condition` records the test condition. Arrange a cold run using the provider's cache isolation or expiry requirements and use a separate output file. Prime a warm run by replaying the same fixture with the same model and policy immediately before the measured run. Check the provider-reported cache usage before treating the warm condition as measured. Increase the sample count for tail latency and record the number of evaluated Turns as well as independent runs. [Mastra memory guide](https://mastra.ai/docs/memory/observational-memory)

## Read the reports

| Field | Interpretation |
| --- | --- |
| `issues`, `scores` | Offline structural failures and individual live decision, ID, correction, and Recall outcomes. Any issue or failed live score fails the candidate. |
| `call_counts` | All loopback requests by main model, Observer, and Reflector. Main call counts include the isolation control. |
| `input_tokens`, `cached_tokens`, `uncached_tokens`, `output_tokens` | Provider prompt totals, cache reads, prompt minus cache reads, and completion totals. Use the reported-call counts and `upstream_attempted_calls` to identify partial usage. Blank metrics are JSON `null`. These totals include both background call kinds when the provider reports them. |
| `estimated_cost_usd` | Computed from complete live usage and the rate file passed with `--prices`. Use USD per million tokens keyed by exact model ID, with `input`, `cached`, and `output` numeric fields. Record the source and date of the rates with the report. |
| `peak_wire_input_tokens_estimate` | One token per four UTF-8 JSON bytes, rounded up. It includes framing and serialized tools. It is a relative size measure. When available, provider-reported prompt tokens take precedence for the input ceiling assertion. |
| `raw_history_bytes`, `observation_section_bytes`, `observation_ranges` | Sizes and committed ID ranges on each request. The raw count excludes the system prompt and active Turn. Range starts are exclusive and ends are inclusive. |
| `main_latency_ms`, `turn_latency_ms` | Nearest-rank p50 and p95. Main latency covers each provider call from loopback receipt to reply completion. Turn latency covers message submission through commit or failure. |
| `main_calls_during_background` | Count of measured main requests that arrived while an Observer or Reflector request was in flight. |
| `blocking_frequency`, `effective_thresholds` | Share of traced root preparations that waited for catch-up, and per-preparation message target, reflection target, history budget, batch cadence, and retain minimum where available. Read from the disposable daemon's numeric debug records. The legacy baseline returns `null`. |
| `advertised_model_metadata`, `model_budget_checks` | Opt-in limits per workload and model, with each model's peak measured history budget and its check against the advertised input ceiling. The status is `unmeasured` when no trace is available for that model. |

Provider and model IDs, fixture and runner hashes, revision, Python and host platform, requested thresholds, cache label, and sample counts are in the report. Archive both reports and the exact run commands for each accepted comparison.

### Rolling-summary reference

The rolling-summary reference used `36571c9` on Linux with one scripted sample per case. That revision used the predecessor directory layout. Provider usage, cache, and cost were unavailable on the scripted endpoint. [Historical Bot history capture](../../docs/observational-memory-baseline.md)

| Workload | Peak estimated wire input | Main / Observer / Reflector calls | Result |
| --- | ---: | ---: | --- |
| `small-text` | 4,099 | 21 / 8 / 0 | Coverage gaps while old history was trimmed. |
| `large-text` | 198,594 | 39 / 0 / 0 | Passed offline. |
| `long-tool-chain` | 114,174 | 36 / 0 / 0 | Passed offline. |
| `oversized-tool` | 17,219 | 5 / 1 / 0 | Sent the oversized result on a request above the 8,192-token ceiling. |
| `smaller-model-switch` | 7,624 | 12 / 2 / 0 | Coverage gap on the first request after the switch. |

The background call counts can vary with scheduling. The two-model case reports the maximum across both models.

### Cutover comparison

One Linux scripted sample per workload passed all five cases on the cutover at `d2ee5b6`. The table uses the same wire-size estimate as the baseline. The thresholds are requested targets before the model-relative clamps.

| Raw / reflection target | Large-text peak | Long-tool-chain peak | Long-tool-chain Observer calls |
| --- | ---: | ---: | ---: |
| 8k / 6k | 17,573 | 17,528 | 16 |
| 16k / 12k | 17,573 | 23,552 | 16 |
| 30k / 40k | 23,525 | 29,576 | 16 |
| 70k / 40k, long tool chain only | — | 41,234 | 8 |

The 16k / 12k provisional defaults preserve more raw context than the 8k / 6k candidate on the tool workload and use a smaller peak than 30k / 40k. At 16k / 12k the small-window fixture waited on 13 of 21 traced preparations. Its raw-message target fell to 786 tokens for some requests. Large text and long tools had no waits in that sample. A 30k / 256-token run exercised 15 reflections and passed the scripted coverage checks.

### Review verification

The follow-up scripted sweep used the same loopback Chat Completions fixtures on Linux. Each row reports one sample with all structural checks passing for that workload. Thresholds are requested targets before model-relative clamping. The peak is the evaluator's wire estimate.

| Workload | Threshold override | Peak estimated wire input | Main / Observer / Reflector calls |
| --- | --- | ---: | ---: |
| `small-text` | Defaults | 4,630 | 21 / 14 / 9 |
| `large-text` | Defaults | 17,578 | 39 / 32 / 0 |
| `large-text` | 30k raw, 40k reflection | 23,531 | 39 / 32 / 0 |
| `large-text` | 256 reflection | 15,759 | 39 / 32 / 30 |
| `long-tool-chain` | Defaults | 23,557 | 36 / 16 / 0 |
| `long-tool-chain` | 30k raw, 40k reflection | 29,581 | 36 / 16 / 0 |
| `long-tool-chain` | 60k raw, 40k reflection | 41,239 | 36 / 8 / 0 |
| `long-tool-chain` | 80k raw, 40k reflection | 46,963 | 36 / 8 / 0 |
| `oversized-tool` | Defaults | 4,242 | 4 / 0 / 0 |
| `smaller-model-switch` | Defaults | 7,631 | 12 / 2 / 0 |

Ten additional model-switch samples passed. Each waited once while activating observations for the smaller window.

Sweeping `--batch-tokens 12000` and `--retain-tokens 12000` independently on `large-text` produced the same call counts, peak, and final history sizes as the defaults in these samples. The 256-token reflection target reduced the final serialized observation sections from 8,575 to 1,019 bytes and added 30 Reflector calls. Neither the large-text nor the long-tool-chain samples waited for catch-up. The small-window sample waited on 13 of 21 traced preparations. These measurements leave the 16k and 12k defaults provisional.

These scripted results measure request shape and coverage against known source markers. Record the effective thresholds, safety and retention checks, and the cost and latency trade-offs when revisiting the initial policy. Use repeated live samples to compare cold and warm cache conditions and to check semantic retention on the intended provider and model.

## Add a workload and rerun

Copy a case in the fixture, give it a unique `name`, and specify its model and `input_budget`. For text workloads, adjust `filler_turns` and `filler_repeats`. For a tool with a different input schema, set `tool_prompt` and a `tool_steps` array. Each step supplies a unique `id`, the actual tool `name`, its JSON `arguments`, and a literal `result_contains` that must appear in the matching result. Optional `files` entries create disposable Workspace files with a simple `name`, a line count `lines`, and a `line` template with `{line}` for the line index. Built-in read workloads generate those fields from `repeated_read`. Use trusted fixture files and benign tool steps. Tools requiring a paired device or external service need their own controlled setup. Use `--fixtures path/to/workloads.json --case name` to replay an alternate fixture document. Edit the scenario's opening, correction, and probes when the new capability needs different facts. Put each expected answer in `accepted` and supply `forbidden` values for superseded facts. Set `require_recall` for verbatim probes.

Keep the scripted workloads in routine daemon verification. Rerun the affected cases with the saved baseline after changes to tool output or attachments, Turn length or concurrency, model and provider classes, or memory sizing. Update the verification record with the fixture, model, and threshold changes that justify an accepted shift.
