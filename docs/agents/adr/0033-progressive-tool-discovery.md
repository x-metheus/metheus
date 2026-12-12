# Discover built-in and MCP tools on demand

## Status

Accepted. Builds on [ADR 0017](0017-rig-agent-daemon.md) and keeps MCP routing and approvals with the [Agent Daemon](0018-route-tools-through-agent-daemon.md).

## Decision

A **Bot** has one continuous **Conversation**. Carrying every tool definition through unrelated requests consumes context, while repeatedly changing the tool list can invalidate a provider's prompt cache. Use one **Tool Discovery** module for built-in tools and **MCP Connections**. Control the costs of reading local definitions, connecting to remote servers and including schemas in model context independently.

- **Search locally.** Offer eligible **Core Tools** from an explicit allowlist, including `tool_search`. Declare a loading policy for every built-in and default new tools to deferred loading. Use deterministic lexical search over lightweight summaries. Ordinary searches and summaries-only requests stay local even for a named target with a stale or missing index. Read no credentials or full definitions. Show unindexed applications by name.
- **Resolve before connecting.** Only an explicit discovery or load request can refresh a selected MCP Connection. Resolve account ambiguity before network access. Ranking cannot choose an account. Connection discovery returns bounded candidates. A unique exact name or unambiguous capability match can load one complete definition in the same call. Reuse fresh, authorized data where available.
- **Filter read-only Runs before ranking.** When indexing, classify reads using the Metheus review list and exact endpoint, name and schema. Keep this evidence with the summary. Invalidate it when the endpoint, definition or review list changes. Exclude unverified tools from read-only results and recheck at execution.
- **Scope visibility to a turn.** Each **Agent** starts each turn with eligible Core Tools. Keep a bounded, in-memory **Tool Discovery History** of successfully loaded identifiers per Agent for ranking only. A **Subagent** or **Scheduled Task** **Run** owns its own visibility and history. Discard late results when their originating scope expires.
- **Keep requests stable.** Preserve deterministic tool ordering and reuse loaded definitions within a turn. Derive the discovery budget from **Model Token Limits** inside the daemon. A loaded MCP schema remains part of **Tool Visibility** even when carried in a tool result. Preserve it and its call through context fitting for every Agent. Compact other content first. Report budget exhaustion if a new definition cannot fit. If later pressure prevents a valid request, report context exhaustion before dispatch. Never send partial schemas or silently evict eligible tools. Revocation always takes precedence.
- **Preserve execution paths.** Expose selected built-ins as native Rig tools and return selected MCP schemas as tool results for `mcp_call`. Direct the model to `tool_search` for individual schemas. Keep `mcp_list` for account browsing, preserve explicit legacy detail responses and retain permitted direct calls. Discovery grants no execution rights. Recheck identity, current definition, **MCP Tool Permission**, approvals and effect guards at execution.

## Consequences

The daemon owns search and selection across providers. Standard tool calling remains a supported path. A provider adapter may use native deferred loading when it preserves the same behavior. Stable tool lists protect cache reuse, but revealing a built-in can still change the prefix. Evaluate total task cost and completion alongside first-request size.

Resetting visibility can require another search on a follow-up turn. This bounds context growth without coupling tool availability to conversation compaction. A cached directory can accelerate discovery but cannot establish authorization. Isolate private entries by authorization context, including credential rotation that leaves the connection revision unchanged.

See [specification #352](https://github.com/x-metheus/metheus/issues/352), the [implementation plan and acceptance checks](../plans/progressive-tool-discovery.md) and the [research note](../research/tool-discovery.md).
