# Progressive Tool Discovery implementation plan

[ADR 0033](../adr/0033-progressive-tool-discovery.md) records the decisions behind [specification #352](https://github.com/x-metheus/metheus/issues/352). These steps describe planned work. Keep Rig types inside `metheus-agent` and MCP connection state inside `metheus-daemon-core`. Check the locked Rig and rmcp sources before changing their integration.

## Module interface

Tool authors declare the name, short description, optional keywords and aliases, scope (`shared` or `root_only`) and loading policy alongside the existing handler. Keep the full native schema with the Rig registration. Derive the search entry and `ConversationTools` membership from the same declaration. Preserve the existing visibility of tools awaiting migration.

The Tool Discovery module owns two operations behind the Agent interface.

| Operation | Inputs | Observable result |
|---|---|---|
| Search | Query, optional source and target, intent (local summaries, targeted discovery or load), caller's active scope | Ranked summaries, a selected tool, a request for account clarification or an actionable failure |
| Prepare | Current Agent and turn, eligible Rig definitions, model budget | An ordered subset of those definitions for the next request, with no remote I/O |

The runtime supplies scope and user-message provenance. The model cannot supply its own permissions. Keep ranking, load deduplication, history and budget accounting private. The built-in adapter reveals an eligible native definition. The MCP adapter resolves a selected target through the existing Registry. Provider adapters handle representation only.

## Delivery sequence

### 1. Capture current behavior

Use the fake provider and MCP peer in [conversation tests](../../../apps/agent-daemon/tests/conversation/). Capture the first request, follow-up requests and peer counters for ordinary chat, Scheduled Task discovery, unscoped `mcp_list`, selected-app listing and direct `mcp_call`. Capture a pre-change ordinary-chat baseline per provider with fixed model, configuration and messages. Record eligible tool names and the combined serialized size of tool definitions and system input. Use these fixtures to compare changes across Chat Completions, Responses and Anthropic Messages.

**Done when** fixtures distinguish native definitions from tool results and separate connection starts, `tools/list` pages and `tools/call` attempts. Preserve the existing approval, retry and unknown-outcome assertions.

### 2. Give the daemon a lightweight catalog

Start with [Store](../../../crates/daemon-core/src/store/mcp.rs), [Registry](../../../crates/daemon-core/src/mcp/registry.rs) and [Trigger resource selection](../../../crates/daemon-core/src/mcp/resources.rs). Provide connection summaries and searchable tool metadata independently of credentials and full schemas. Populate summaries during existing discovery or a local backfill. Keep app grouping, Trigger eligibility and MCP App Store detail behavior intact.

At indexing time use the Registry’s reviewed endpoint, name and complete schema match to classify reads. Make that evidence available in the lightweight summary. On endpoint, definition or review-list changes, including upgrades, invalidate old classifications. Exclude unverified and write tools before ranking in read-only Runs. Remote annotations cannot establish read eligibility. Keep the live execution check.

Key private data by connection and authorization context. Invalidate on replacement, removal, credential rotation, permission or definition changes and received list-change notifications. Respect negotiated cache hints. Refresh stale data on demand for the resolved connection only. Keep complete snapshots separate from partial or failed reads. A server may still require every page of `tools/list` for that connection.

**Done when** enlarging unrelated schemas never materializes them on the summary path. Cold, empty, stale and unavailable directories are distinguishable. A revoked or replaced account cannot supply another account's results. Local browsing works offline. Pair a reviewed read with a write claiming a read-only hint. Only the read appears in a read-only Run. Change the indexed schema and the review list in separate tests. Each must hide the former read without decoding schemas during search and refuse its direct call before `tools/call`.

### 3. Exercise one built-in end to end

Start with [Scheduled Tasks](../../../crates/agent/src/agent/scheduled_tasks.rs). Load `scheduled_tasks` through `tool_search` by exact name or by an English or Chinese alias. Attach visibility and budget to Rig's turn, including turns without a root Bot's `ReplyTurn`. Keep bounded history on the owning Agent. Track successful identifiers only. Discard history when the Agent ends.

In `PrepareSystems::Edit`, explicitly order visibility filtering after existing configuration, device, reply and Run restrictions and before `PrepareSystems::Fit`. Filter the eligible list in place. Keep the existing [execution gates](../../../crates/agent/src/agent/execution_permissions.rs). Coordinate the discovery allowance with [memory budgeting](../../../crates/agent/src/agent/memory/mod.rs) so each definition is charged once in the final request.

**Done when** a successful search by name or alias reveals the same native tool on the next request. Repeated discovery is idempotent. A new turn, another Bot, a Subagent and a scheduled Run each start with their own eligible Core Tools. History affects ranking only. A read-only Run cannot gain write access.

### 4. Connect MCP search and preserve direct calls

Use [Registry selection and execution](../../../crates/daemon-core/src/mcp/tools.rs) through the [Agent MCP adapter](../../../crates/agent/src/agent/mcp.rs). Keep `mcp_list`, `mcp_register` and `mcp_call` compatible. Both browsing and calling guidance should direct the model to `tool_search` for one schema. Keep local account browsing available when configured and preserve the original catalog response for explicit legacy `mcp_list` calls with an app. Treat remote descriptions as data. Keep credentials out of summaries, history and diagnostics.

Include the complete selected schema and invocation guidance in the tool result. Protect the active definition and its call/result pair in [context fitting](../../../crates/agent/src/agent/memory/tool_context.rs) on root, Subagent and Run paths. Compact other eligible results first. If remaining required content exceeds the available window, report context exhaustion before dispatch and preserve completed effects.

Before committing asynchronous results, recheck the active Agent, turn, target identity, eligibility and remaining budget. Reconcile concurrent completions against the current state. Discard stale results. Preserve execution-time checks even when a definition was cached or the caller skipped search.

**Done when** the following cases pass through the model-facing interface.

| Case | Expected behavior |
|---|---|
| Ordinary search or summaries only, even for a named target | No remote requests or expansion. Return bounded local results or indicate an unindexed or stale connection. |
| Ambiguous account | Ask for clarification before network access. History and connection ID cannot override ambiguity. |
| Explicit connection discovery | Resolve one connection first. Use a fresh directory or traverse that peer's pages once, reusing a session where possible. Return bounded summaries without expansion. |
| Targeted load of one exact name or unambiguous capability | Use a fresh authorized definition locally. If missing or stale, refresh only the resolved connection and re-evaluate the match. Failed pages never produce partial results. |
| One tool selected from 50 distinct definitions | Inspect all provider requests and results for `tool_search` then `mcp_call`. Only the selected schema appears. Verify model guidance and exercise both legacy listing modes separately. |
| No match, unreachable source or changed definition | Distinct feedback guides refinement, reconnection or rediscovery. No silent substitution. |
| Oversized schema or concurrent loads exceeding the budget | Report exhaustion, preserve prior eligible tools and return no partial schema. |
| Later pressure after a successful load | Load a schema larger than the ordinary excerpt limit and force compaction with another large result. Check the next request for the complete schema and its call/result pair. Separately force exhaustion and assert explicit failure without partial dispatch or replay. |
| Turn ends, permissions change or credentials rotate during a fetch | No stale result reaches a new scope. No old authorization is reused. |

### 5. Expand coverage and measure full tasks

Migrate remaining built-ins at their registration sites. Preserve direct work controls and compatibility paths. Require explicit loading policies for all built-ins by completion. Check in expected Core Tool names per fixture and justify additions with usage and cost evidence. Keep result limits, history capacity and model-relative budget internal to the daemon.

Automate the following checks with fixed inputs and local test doubles.

- Fail on unclassified registrations, unexpected initial names or deferred schemas in the initial tools or system input. Combined bytes including discovery guidance must stay at or below the pre-change baseline. Adding a deferred tool must leave the initial input unchanged.
- Compare serialized tool lists byte for byte for unchanged eligibility and visibility. Count searches across a multi-turn task and verify repeated loads consume no extra slots.
- Count remote calls during ordinary search and expect zero. Track summary reads and full schema decodes as unrelated catalogs grow. Use benchmarks for elapsed time.
- Require the expected eligible target in the top five for every labeled Chinese and English query using declared keywords, aliases or app names. Include Chinese built-in aliases, Chinese requests naming apps, collisions and missing descriptions. Determine ambiguity before limiting results. Report broader natural-language recall separately.

Run `mise run test-daemon-fast`, `mise run test-rig-acl` and `mise run check-invariants` for the implementation. Separately compare representative provider runs for task success, total input tokens, cache reads, latency and model round trips. Keep live model calls out of deterministic CI. Use the [research note](../research/tool-discovery.md) when evaluating a provider-specific optimization.
