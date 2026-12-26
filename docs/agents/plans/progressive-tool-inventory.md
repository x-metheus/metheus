# Native tool inventory

[Progressive Tool Discovery](progressive-tool-discovery.md) uses these registration policies. `Native::shared` and `Native::root_only` require an explicit `Loading` policy. Use `Loading::Deferred` for a new tool unless its measured usage and serialized input cost justify updating the Core Tool fixtures below. Rig access, device, configuration, reply and Run restrictions still apply to every row.

The migration inventory is empty. Runtime assembly compares every Rig definition against the declarations before applying access filters. A missing, duplicate or unmatched declaration fails startup and the daemon tests, including for per-call and device tools.

| Policy | Scope | Names |
| --- | --- | --- |
| Core | Shared | `tool_search`, `task`, `message`, `wait` |
| Core | Root only | `work_status`, `stop_work`, `redirect_work` |
| Deferred | Root only | `scheduled_tasks`, `set_status`, `set_bot_duties`, `recall`, `remember_user_memory`, `inspect_user_memory`, `forget_user_memory` |
| Deferred | Shared, reply required | `ask_question`, `show_card`, `card_components`, `attach_images` (also requires workspace read access) |
| Deferred | Root only | `mcp_register` |
| Core | Shared, configured MCP connections | `mcp_list`, `mcp_call` |
| Deferred | Shared | `request_credential`, `vault_list`, `http_request`, `web_search`, `web_fetch` |
| Deferred | Shared, subject to Execution Target availability | `read`, `edit`, `write`, `shell` |

Each file or shell call requires a `target` as defined in [ADR 0036](../adr/0036-name-the-execution-target-in-every-operation.md). Use `host` for the Agent Workspace or the full paired device name. Tool definitions stay fixed for the turn. The `execution_targets` prompt section lists the live targets and marks the sending device on each request. Ask the user when the destination is unclear.

File, shell, credential and network operations depend on the requested task and destination. Deferring their schemas keeps ordinary chat small without adding a Core Tool. Search checks the workspace, paired sender and online targets, HTTP configuration and Web Search provider availability. Scheduled Runs omit interactive Credential Requests. Normal Runs can also read, edit and write files on online paired devices using the saved request for approval. Device shell commands are always unavailable to Runs. Read-only Runs can only read files in the Agent Workspace. Direct attempts still reach the existing recovery handlers for Credential Requests and shell credential attachments.

The [scripted provider fixtures](../../../apps/agent-daemon/tests/conversation/tool_discovery.rs) keep the original names and byte measurements separate from current expectations. Use `tool_search` to load `scheduled_tasks`. Calling an eligible tool by its known name still works without loading its schema.

### Discovery and ordinary chat

The fixed task sequence makes four `tool_search` calls covering exact names, English and Chinese aliases, and repeated loads. Its Chat Completions definition costs 644 bytes excluding array punctuation. It provides the shared entry point for all deferred built-ins and targeted MCP discovery. The initial allowlists in the [provider fixtures](../../../apps/agent-daemon/tests/conversation/tool_discovery.rs) apply in Rig name order across the three providers. The configured case adds only `mcp_call` and `mcp_list`. Disabling the `http_request` registration leaves both serialized inputs unchanged. A subsequent search checks the difference in eligibility.

### MCP browsing and execution

The [scripted MCP flows](../../../apps/agent-daemon/tests/conversation/tool_discovery.rs) use `mcp_list` twice and `mcp_call` once in the fixed sequence per configured provider. The separate bilingual scenario makes one more `mcp_call` after a targeted load. Keeping both available costs 1,713 bytes in Chat Completions including array punctuation. This allows local account browsing and direct invocation without an extra model request. Adding a Custom MCP is a separate setup task, so `mcp_register` loads on demand.

For a single schema, use `tool_search` with `intent` set to `load`, a tool name or capability in `query` and the app, connection or tool ID in `target`. Supply the account as named by the user. `discover` returns summaries from one resolved connection. Omitting intent or setting `summaries_only` keeps MCP searches local. A successful load returns the selected `inputSchema` and arguments for the stable `mcp_call` entry. The [50-tool fixture](../../../apps/agent-daemon/tests/conversation/mcp_discovery.rs) exercises one targeted listing, two live execution checks and one call.

Initial serialized bytes from the #364 ordinary-chat scripts include all native tools and system input. Deltas use the frozen #353 baseline. See the [evaluation protocol](progressive-tool-evaluation.md) for reproduction and whole-task measurements.

| Provider | MCP configured | Tools | System | Combined | Delta |
| --- | --- | ---: | ---: | ---: | ---: |
| Chat Completions | No | 5,997 | 1,981 | 7,978 | −10,254 |
| Chat Completions | Yes | 7,710 | 1,981 | 9,691 | −10,475 |
| Responses | No | 6,011 | 1,928 | 7,939 | −10,284 |
| Responses | Yes | 7,728 | 1,928 | 9,656 | −10,505 |
| Anthropic Messages | No | 5,997 | 1,953 | 7,950 | −10,254 |
| Anthropic Messages | Yes | 7,710 | 1,953 | 9,663 | −10,475 |

### Conversation controls

The two [work control scenarios](../../../apps/agent-daemon/tests/conversation/work_control.rs) and the [interleaved Subagent report](../../../apps/agent-daemon/tests/conversation/subagent_reports.rs) exercise `task` eight times, `wait` three times and `message` once. Their definitions cost 3,672 bytes together in the Chat Completions fixture, excluding array punctuation. Keeping them shared avoids separate searches when Agents delegate and coordinate nested work.

The same scripts redirect twice, check status once and stop work once. These three root definitions cost 1,673 bytes together. Keeping them immediately available lets a user check, correct or cancel work while it is still running. These counts describe scripted use only.
