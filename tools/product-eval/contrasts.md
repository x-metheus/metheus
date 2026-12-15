# Controlled request contrasts

[Issue #517](https://github.com/x-metheus/metheus/issues/517) exercises the [approved context experiments](../../docs/specs/product-behavior-evaluations.md#context-and-memory-experiments) on the [explicit study path](study.md). These L2 probes use the real Linux Daemon, fresh private Homes and the synthetic Responses peer. They answer whether a scripted exchange survives a controlled change. They cannot tell us which request a live model handles best.

## Preview a study for #526

From the repository root, run this model-free example. Choose one factor per profile.

```sh
work=$(mktemp -d)
python3 -B -S - "$work/profile.json" request_language <<'PY'
from pathlib import Path
import sys
sys.path.insert(0, 'tools/product-eval')
import contrasts, evidence, study
profile = contrasts.example_profile(study.example_profile(), sys.argv[2])
evidence.save(Path(sys.argv[1]), profile)
PY
mise run eval-plan -- --profile "$work/profile.json" --out "$work/plan.json"
```

Use the [separate approval and activation steps](study.md#preview-and-activate) with those files. The profile authorizes only synthetic messages and test Home writes for the single main recipient. It has no MCP, external effect, grader or simulated user route. Activation requires the current request digest, matching approved profile, expiry, pinned Daemon and new private output directory. For a scripted acceptance test, start from the same `profile`, use `plan.prepare(profile)` and call `study.run` with those explicit arguments as in [test_contrasts.py](test_contrasts.py). Neither the examples nor the preview authorize any live work.

| Arm field and declared difference | Fixed inputs and expected coverage |
| --- | --- |
| `request_language` | `language.switch` v1 from [#505](https://github.com/x-metheus/metheus/issues/505). The initial request asks for one Chinese slogan for the weekend market. `zh` uses the original request. `en` and `mixed` are equivalent authored variants. Each is 48 UTF-8 bytes. The next two requests, replies, rubric, Bot and empty UserMemory fixture stay fixed. |
| `prompt_placement` | The same case with `请用中文。` immediately before or after `给周末市集写一句宣传语。` in the first user message. Both `user-first` and `user-last` preserve the role and content. `system-last` is an unavailable control. The Daemon exposes no equivalent system assembly switch. |
| `tool_visibility` | `tools.discover` v1 from [#500](https://github.com/x-metheus/metheus/issues/500). Both arms pin the same `stock_count` and `bin_location` definitions as `requested_inventory`. The confined MCP worker has no metered study route. The product also lacks eager exposure for these schemas. All six cells remain unavailable. The offline case still exercises actual discovery and independent peer counters under confinement. |

The language example rotates three arms over three repeats, with nine trials and 27 main calls. The arm supplies the language of the first request. `languages` lists these values in arm order. Each repeat shares one comparison key across those languages only when `request_language` is the declared treatment. Full populations keep each actual language. Each paired record identifies both languages. The two comparisons should each have three both-pass pairs on a supported build. The placement example rotates two arms over three repeats for six trials. A missing language variant or unsupported placement stays in the denominator and carries its reason into the report. Keep optimized mixtures separate. These executors refuse extra roles, fault scripts and undeclared differences.

## Read the private evidence

Use `study_report.read(run)` or `mise run eval-report -- --run "$work/run"`. In `samples[trial_id]`, `planned` pins the first user text digest and `assessment` preserves the original rubric findings. Follow `events` in source order.

- `exposure` records the actual Responses request and instruction digests, prefix before the active user item, user role, text digest, byte length and instruction offset when present. Each exposed definition has a name, digest and serialized JSON byte size. Function and discovery counts describe calls visible after the active user item. The [Tool Discovery assertions](cases_tools.py) also observe the fixture's Chat translation, which maps instructions and developer content to system messages. No raw wire or credential is saved.
- `derived_input` uses advertised metadata, actual output reserve and the pinned safety margin. `capacity` pairs each Daemon history budget with the inferred overhead in local tokens. `wire_tokens_estimate` uses the existing JSON size estimator. `attempt` holds separate simulated usage, cache details and charges. `trial.counts.extra_calls` counts requests above the three planned turns. The ledger conservatively reserves a possible tool call whenever definitions are offered. That reservation provides no evidence of actual invocation.
- The [multilingual assertions](cases_memory.py) check current and prior text, all scripted commits, unchanged storage and the absence of writes. This measures no language preference, fluency or semantic judgment. Equal user bytes control one source of simulated pressure. Live tokenization, runtime prefix variation, Provider translation effects and real cache reuse remain unmeasured. A new Bot, clock or cache key can change the prefix. A digest match alone cannot establish a cache hit.

Run `python3 -B -S -m unittest discover -s tools/product-eval -p test_contrasts.py` with `METHEUS_EVAL_DAEMON` pointing to the matching Linux build. Temporary study bundles are reclaimed after replay. No Core catalog pins or product defaults change.
