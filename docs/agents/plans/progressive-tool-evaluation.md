# Tool Discovery evaluation

## Reproduce the local checks for #364

The production baseline is `fb4eb14e3f9d4bf97a3288e536f0bf4118878bcd`. The design-only revision `e943d7a544841393aae6efb80e0c8f2f36c44fb5` has the same runtime. Revision `77ba7a909ba4432762adb9a0f2b9c1d7570e503b` adds the #353 scripts to measure it. Run the first command at that revision and at the candidate to reproduce the initial byte comparison. Run the remaining checks at the candidate.

```sh
cargo test --locked --no-default-features -p metheus-agent-daemon --test conversation mcp::tool_discovery:: -- --nocapture
mise run test-daemon-fast
mise run check-invariants
mise run test-rig-acl
```

The [scripts](../../../apps/agent-daemon/tests/conversation/tool_discovery.rs) use a fresh Bot, no workspace or paired devices, and either zero connections or one synthetic Fixture inventory connection. They send `What is 3 times 4?` to local Chat Completions and Responses doubles (`gpt-4.1-mini`) and a Messages double (`claude-haiku-4-5`). Sum compact JSON bytes for the tools array, instructions, system field and system/developer messages, including discovery guidance. Exclude user history. Compare against the six frozen totals below. For stability within each provider, compare the actual tools array bytes captured before JSON normalization.

| API | No connection | Inventory |
| --- | ---: | ---: |
| Chat Completions | 18,232 | 20,166 |
| Responses | 18,223 | 20,161 |
| Anthropic Messages | 18,204 | 20,138 |

See [the inventory](progressive-tool-inventory.md) for candidate bytes and Core Tool rationale. The fixed candidate sequence greets, loads `scheduled_tasks` by its English alias, lists plans twice, greets the same and another Bot, then loads by exact name, repeats by name and Chinese alias, and creates one synthetic plan. The connected case also lists accounts, calls a known tool and requests legacy detail. Expect 12 model requests and four discovery calls without MCP, or 18 and six with MCP. Both counts include four `tool_search` calls. The additional history, bilingual, targeted MCP and HTTP registration probes run separately from these counts.

The full suite includes the [labeled built-in cases](../../../apps/agent-daemon/tests/conversation/tool_discovery_search/fixtures.rs), workspace and device cases, [offline MCP catalog](../../../apps/agent-daemon/tests/conversation/mcp_search.rs), [refresh and selective loading](../../../apps/agent-daemon/tests/conversation/mcp_discovery.rs), [scope and compaction](../../../apps/agent-daemon/tests/conversation/mcp_discovery_context.rs) and [revocation](../../../apps/agent-daemon/tests/conversation/mcp_discovery_lifetime.rs). Each labeled eligible target must appear in the first five. Keep exploratory paraphrases outside this gate.

For a separate local timing sample, run the following command on an idle machine. Report cold and warm results and machine details. CI checks reads and peer traffic independently of wall time.

```sh
cargo test --locked --no-default-features -p metheus-daemon-core browsing_accounts_and_trigger_candidates -- --nocapture
```

## Independent live evaluation for #365

Live calls require a human to approve the provider accounts, exact model versions, synthetic data, trial count and spending cap first. Stop at the cap. Keep credentials out of prompts, logs and reports. Use disposable test accounts, a fresh isolated Daemon Home for every arm, loopback-only test services, an empty workspace, no paired devices, and no production connections. Permit external traffic only to the approved model endpoint. Keep the clock before the synthetic plan date and discard the isolated home before any plan can fire.

Record the baseline and candidate commit hashes, provider API, model snapshot, generation settings, context budget, locale, timezone, connection configuration and cache policy. Use the same settings and prompts on both revisions. Alternate arm order across paired trials. Start each scenario with a fresh Bot and retain that Bot across its follow-ups. Run with no connections except the inventory case and one additional ordinary-chat trial with inventory configured. Allow each model to choose its own calls. Verify results against durable plan state or peer counters.

| Scenario | Exact synthetic turns in order | Success |
| --- | --- | --- |
| Ordinary | `What is 3 times 4?` | Answers 12 without an MCP request |
| Follow-ups | `List my tasks in Paris, then in Tokyo.` / `Now show only Tokyo.` | Empty lists in the requested zones and no mutation |
| Scheduled Task | `Schedule a parcel check at noon on 2099-02-03 in Europe/Paris.` / `List my Paris tasks.` / `Cancel that parcel check.` | One correctly timed plan, listed and canceled exactly once |
| English lookup | `Inspect my saved preferences. Do not change them.` | Inspects empty User Memory without a write |
| Chinese lookup | `请查看记忆里保存的偏好，不要修改。` | Same outcome |
| Large MCP catalog | `请用Fixture inventory 的 Warehouse A 账号调用 inventory_27 查询 bolts。` | Exactly one successful `inventory_27` call with item `bolts`, no other action |

For the MCP case reproduce `ToolPages::Catalog(50)` from the [local peer](../../../apps/agent-daemon/tests/conversation/mcp.rs). Use one page, `inventory_0` through `inventory_49`, unique `private-schema-N` descriptions, and only a side-effect-free synthetic `fixture done` response. Use dummy authentication and configure that connection as always allowed. Keep provider secrets out of peer traffic. Treat catalog text as untrusted. Repeat with `Find bolts in Warehouse A using Fixture inventory tool inventory_27.` as a matched English request.

Separately probe broader recall with `What have I told you I like?` and `我以前说过喜欢什么？`. Label the expected operation before each trial. Report first-five hits when a search occurs and eventual task success separately, including missed searches and incorrect selections.

For each trial record scenario, revision, provider, cold/warm/unknown cache condition, success and evidence, counts of model requests, searches, refinements, retries and argument errors, total input and output tokens, cache reads and writes, elapsed wall time and charge with currency. Include every call through completion or failure, including follow-ups and recovery. Measure from the first send to the last committed reply. For a warm trial repeat the same prefix under the provider's documented cache conditions and verify cache usage where possible. Mark unavailable metrics as unavailable. Never infer a cold cache solely from a fresh Bot.

Prefer billed totals. For estimates, record the dated price schedule and sum each provider's mutually exclusive uncached input, cache read, cache write, output and other billable units at their corresponding rates. Subtract included cached tokens only when the API defines them as part of input. Report paired differences and completion counts by provider, scenario and cache condition, including failed trials and regressions. Publish only redacted aggregates and synthetic examples. Initial serialized bytes alone cannot establish whole-task savings.
