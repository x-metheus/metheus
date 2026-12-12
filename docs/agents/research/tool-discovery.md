# 研究笔记：渐进式工具发现（Tool Discovery）与按需 MCP 加载

- 日期：2026-12-12
- 本文记录调研时的实现和方案比较。已采纳的决策见 [ADR 0032](../adr/0032-progressive-tool-discovery.md)，实施顺序与验收条件见[实施计划](../plans/progressive-tool-discovery.md)。
- **Tool Discovery** 和 **Core Tool** 的定义见 [GLOSSARY.md](../../../GLOSSARY.md)。
- 标记约定：**[API]** 表示模型提供方 API 的能力，**[Harness]** 表示某个 agent harness 的实际行为，**[Metheus]** 表示本仓库现状，**[推断]** 表示由证据推出、未经实测的结论，**[建议/待测]** 表示可以验证的提议。

## 0. 摘要

1. **模型上下文、远端连接和本地读取要分别验证**。减少首轮 schema token 不能证明 `tools/list` 或 SQLite 读取也减少了。
   - Anthropic：`defer_loading` 只影响上下文窗口，所有定义每次仍要放进请求 [API]（[Anthropic tool search](https://platform.claude.com/docs/en/agents-and-tools/tool-use/tool-search-tool)）。
   - Claude Code 的发现缓存可以让命中缓存的远端连接推迟到首次调用。它与 tool search 分别配置 [Harness]（[Claude Code MCP](https://code.claude.com/docs/en/mcp)）。
2. 两家 API 都支持「客户端自己执行的搜索」，但协议形状不同。Rig 0.47.1 对这两条路径都没有一等支持（见 §5）。
   - Anthropic：在 `tool_result` 中返回 `tool_reference`，被引用的工具必须已作为 `defer_loading: true` 出现在 `tools` 中 [API]。
   - OpenAI：用 `tool_search_call` / `tool_search_output`，仅 `gpt-5.4` 及以后的模型支持 [API]（[OpenAI tool search](https://developers.openai.com/api/docs/guides/tools-tool-search.md)）。
3. 已同意的方向（统一 `tool_search`、确定性词法检索、Core allowlist、turn 级可见性、预算、daemon 缓存、授权独立）都有一手先例。
   - Codex 在固定提交中使用 BM25 本地索引 [Harness]。
   - Metheus 已有 turn 级可见性的先例：`discover_scheduled_tasks` 会给 turn 打标记，再在 `PrepareSystems::Edit` 中删去工具 [Metheus]。
4. **需要比较整项任务的成本**。两家 API 的原生搜索都能把发现结果追加到上下文，保留已有前缀。Metheus 在发现内置工具后改变顶层 `tools`，在 Anthropic 上会使依赖旧工具清单的提示缓存失效。实际开销还取决于命中率、搜索往返与任务完成率（见 §6、§9）。

## 1. 一手资料与固定版本

| 来源 | URL / 版本 |
|---|---|
| Anthropic tool search tool | https://platform.claude.com/docs/en/agents-and-tools/tool-use/tool-search-tool |
| OpenAI tool search guide | https://developers.openai.com/api/docs/guides/tools-tool-search.md |
| Claude Code / Agent SDK tool search | https://code.claude.com/docs/en/agent-sdk/tool-search |
| Claude Code MCP | https://code.claude.com/docs/en/mcp |
| MCP tools（2025-11-25） | https://modelcontextprotocol.io/specification/2025-11-25/server/tools |
| MCP pagination（2025-11-25） | https://modelcontextprotocol.io/specification/2025-11-25/server/utilities/pagination |
| MCP tools（2026-07-28，当前版本） | https://modelcontextprotocol.io/specification/2026-07-28/server/tools ；版本见 https://modelcontextprotocol.io/specification/versioning |
| MCP 缓存（2026-07-28） | https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/caching |
| Anthropic 工具与提示缓存 | https://platform.claude.com/docs/en/agents-and-tools/tool-use/tool-use-with-prompt-caching |
| Codex（固定提交 `cc02805fc5bdf6690c3aae14678d5785c55909f8`） | [`core/src/tools/handlers/tool_search.rs`](https://github.com/openai/codex/blob/cc02805fc5bdf6690c3aae14678d5785c55909f8/codex-rs/core/src/tools/handlers/tool_search.rs)、[`tools/src/tool_discovery.rs`](https://github.com/openai/codex/blob/cc02805fc5bdf6690c3aae14678d5785c55909f8/codex-rs/tools/src/tool_discovery.rs)、[`core/src/tools/handlers/mcp.rs`](https://github.com/openai/codex/blob/cc02805fc5bdf6690c3aae14678d5785c55909f8/codex-rs/core/src/tools/handlers/mcp.rs)、[`codex-mcp/src/connection_manager/tool_catalog.rs`](https://github.com/openai/codex/blob/cc02805fc5bdf6690c3aae14678d5785c55909f8/codex-rs/codex-mcp/src/connection_manager/tool_catalog.rs) |
| Rig | `rig-core` / `rig-ecs` / `rig-harness` `=0.47.1`（`Cargo.lock`、`crates/agent/Cargo.toml`），本地 registry 源码 |
| MCP 客户端 | `rmcp =3.12.0`（`crates/daemon-core/Cargo.toml`） |

未采用：第三方博客中关于 Codex 版本号、「默认开启」时间点和节省百分比的说法，都无法用一手来源核实，本文不引用。

## 2. 一手证据

### 2.1 Anthropic API：tool search tool [API]

来源均为 [tool-search-tool](https://platform.claude.com/docs/en/agents-and-tools/tool-use/tool-search-tool)。

- **变体**：`tool_search_tool_regex_20251119` 和 `tool_search_tool_bm25_20251119`。两者都检索工具名、描述、参数名和参数描述。regex 使用 Python `re.search()`，不区分大小写。
- **延迟的范围**：原文为 “`defer_loading` controls what enters the context window, not what you send in the request.” 也就是说，**请求体和网络传输不会因此变小**。
- **约束**：
  - 至少一个工具必须不延迟；全部延迟会返回 400。
  - 每次请求最多 10,000 个延迟工具。
  - 默认每次搜索返回 5 个结果，`limit` 可设为 1–10,000。
  - regex pattern 最长 200 字符，BM25 query 最长 500 字符。
  - 文档建议把最常用的 3–5 个工具保持为不延迟。
- **缓存**：“the API excludes deferred tools from the system-prompt prefix”。发现的工具以 `tool_reference` 形式内联追加并在服务端展开。给延迟工具加 `cache_control` 会返回 400，缓存断点必须放在不延迟的工具上。
- **自定义（客户端）搜索**：在普通 `tool_result` 中返回 `[{type:"tool_reference", tool_name}]`。原文：“Every tool referenced must have a corresponding tool definition in the top-level `tools` parameter”。未知名称会返回 400。
- **失败模式**：
  - 返回 200，但 body 中带 `tool_search_tool_result_error`，`error_code` 为 `invalid_tool_input`、`unavailable` 或 `too_many_requests`。
  - 无匹配时返回空 `tool_references`，不报错。
- **计费与数据**：发现的定义按 input token 计费，不单独计量。文档说明 ZDR 适用（Covered Models 除外），检索在内存中完成，不留存数据。

### 2.2 OpenAI Responses API：tool search [API]

来源均为 [tools-tool-search](https://developers.openai.com/api/docs/guides/tools-tool-search.md)。

- **模型**：原文为 “only `gpt-5.4` and later models support `tool_search`”。
- **两种模式**：
  - hosted：由服务端检索并在同一响应中加载。
  - client-executed：模型发出 `tool_search_call`（`execution:"client"`，带 `call_id`），客户端返回同一 `call_id` 的 `tool_search_output`，其中包含 `tools` 定义。
- **加载前模型能看到什么**：“the model still sees the function name and description … tool search is mostly deferring the parameter schema”。如果用 namespace 或 MCP server，模型只能看到 namespace 或 server 的名称和描述。
- **缓存**：新工具 “injected at the end of the context window”，设计目标是 “preserve the model's cache”。在 client 模式下删除已加载的工具会 “invalidates the model's cache from that point on”。
- **最佳实践**：每个 namespace 少于 10 个函数。文档建议用代表性请求比较 “task completion, input-token usage, and latency”。
- **未说明的部分**：文档没有说明延迟加载的 MCP server 是否仍会执行 `tools/list`。

### 2.3 Claude Code：harness 实际行为 [Harness]

- **默认与开关**：tool search 默认开启。`ENABLE_TOOL_SEARCH` 的取值为 unset、`true`、`auto`、`auto:N`、`false`。`auto` 在可延迟定义达到上下文的 10% 后才启用（[agent-sdk/tool-search](https://code.claude.com/docs/en/agent-sdk/tool-search)）。
- **单次搜索结果**：每次搜索默认最多返回 5 个工具。加载后的工具 “stay available for subsequent turns until the SDK compacts”。也就是说，**可见性的作用域是会话，直到 compaction 为止，而不是单个 turn**（同上）。
- **远端连接**：在支持发现缓存的版本中，曾用过的 HTTP/SSE 服务器命中缓存时可从首条消息起提供工具，首次调用才连接。`MCP_DISCOVERY_CACHE` 控制缓存，默认值受版本和灰度发布影响（[mcp](https://code.claude.com/docs/en/mcp)）。
- **Core 例外**：
  - 服务器级 `alwaysLoad`。
  - 工具级 `_meta["anthropic/alwaysLoad"]`，由 MCP 服务器作者设置（同上）。
  - [Agent SDK](https://code.claude.com/docs/en/agent-sdk/tool-search) 默认预加载 Bash、Read、Edit 等核心工具，计算 `auto` 阈值时排除这些工具。
- **list_changed**：收到通知后刷新工具列表；刷新失败时保留之前的列表（同上）。

### 2.4 Codex：固定提交中的实现 [Harness]

- **检索**：`ToolSearchIndex::new` 对每个条目的 `search_text` 用 `bm25` crate 建索引，语言为 English（[tool_search.rs](https://github.com/openai/codex/blob/cc02805fc5bdf6690c3aae14678d5785c55909f8/codex-rs/core/src/tools/handlers/tool_search.rs)）。
- **默认条数**：`TOOL_SEARCH_DEFAULT_LIMIT = 8`（[tool_discovery.rs](https://github.com/openai/codex/blob/cc02805fc5bdf6690c3aae14678d5785c55909f8/codex-rs/tools/src/tool_discovery.rs)）。
- **MCP 的 `search_text`**：拼接扁平化工具名、可调用名、原始名、server 名，以及排序后的 `inputSchema.properties` 键（`build_mcp_search_text`，见 [mcp.rs](https://github.com/openai/codex/blob/cc02805fc5bdf6690c3aae14678d5785c55909f8/codex-rs/core/src/tools/handlers/mcp.rs)）。**它是确定性的，不依赖 embedding。**
- **输入校验**：空 query 或 `limit == 0` 会以 `RespondToModel` 的形式回给模型，不终止 turn。
- **目录缓存**：`tool_catalog.rs` 中的注释写明 “using cached MCP catalog without waiting for startup”。也就是说，**可以用缓存的目录跳过等待网络启动**（[tool_catalog.rs](https://github.com/openai/codex/blob/cc02805fc5bdf6690c3aae14678d5785c55909f8/codex-rs/codex-mcp/src/connection_manager/tool_catalog.rs)）。
- **索引构建**：索引由 `OnceLock` 懒构建，并按 sources 是否匹配来复用。

### 2.5 MCP 协议 [API]

- **分页**：
  - 客户端 “MUST treat cursors as opaque”，“MUST NOT assume a fixed page size”。
  - “Don't persist cursors across sessions”。
  - 无效 cursor 应返回 `-32602`（[pagination](https://modelcontextprotocol.io/specification/2025-11-25/server/utilities/pagination)）。
- **`listChanged`**：`notifications/tools/list_changed` 不带 payload，收到后需要重新 `tools/list`。在 2026-07-28 版本中，通知改为经由 `subscriptions/listen` 流发送（[2026-07-28 tools](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)）。
- **列表稳定性（2026-07-28 新增）**：工具集合 “MUST NOT vary per-connection or as a side effect of other requests”，但 “MAY vary by the authorization presented”；服务器 SHOULD 按确定顺序返回。**这直接支持「按账号/授权隔离缓存」。**
- **[2026-07-28 缓存规范](https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/caching)** 要求 `tools/list` 的完整结果携带 `ttlMs` 和 `cacheScope`。旧服务器缺少 `ttlMs` 时按 0 处理。`private` 结果禁止跨授权上下文共享，令牌变化需要隔离缓存。
  - 收到变更通知应立即将缓存标为过期，可在下次需要时刷新。TTL 是新鲜度提示，不应用作轮询周期或授权依据。
  - 各页分别计时。需要一致快照时应从第一页重取。刷新失败时协议允许返回旧数据，但 Metheus 的执行复核仍需当前授权与定义。
- **annotations**：“clients MUST consider tool annotations to be untrusted unless they come from trusted servers”（[2025-11-25 tools](https://modelcontextprotocol.io/specification/2025-11-25/server/tools)）。
- **工具名**：工具名只要求在单个 server 内唯一。聚合方 “SHOULD implement a disambiguation strategy such as prefixing”（2026-07-28）。
- **SEP 现状**：已 Final/Accepted 的 SEP 中没有 tool search 或 lazy loading 提案（[SEP 索引](https://modelcontextprotocol.io/seps.md)）。未检查草案 PR。

## 3. 「延迟」到底延迟了什么

| 成本 | Anthropic API | OpenAI API | Claude Code | Codex（固定提交） | Metheus 现状 |
|---|---|---|---|---|---|
| 目录准备 | 延迟定义仍在 `tools` | client 模式可后补 | 启动可见工具名和服务器说明 | 目录 + 懒建索引 | `mcp_list`/`mcp_call` 是静态工具；MCP 工具本身不注册为 Rig 工具 |
| 网络 `tools/list` | 与 API 无关 | 未说明 | 启动时拉取；discovery cache 可推迟 | 可用缓存目录跳过启动等待 | 选定可用连接并通过前置检查后，列详情、授权、派发分别发现（见 §4） |
| 请求体字节 | **不减少** | hosted 不减少；client 模式减少 | 未说明 | 采用 client 模式时减少 [推断] | MCP schema 只在 `mcp_list` 结果中出现 |
| 模型 schema token | 减少 | 主要延迟参数 schema；名称和描述仍可见 | 减少 | 减少 | 已经由 `mcp_list` 间接实现（schema 进入的是 tool result，不是 `tools`） |
| 前缀缓存 | 延迟工具不在前缀中，发现结果追加 | 追加在末尾以保住缓存 | 依赖 API | 依赖 API | 改动 `tools` 数组会改变前缀（见 §6） |
| 本地数据 / 隐私 | 检索在内存中完成，不留存 | 未说明 | 本地 | 本地 BM25 | SQLite `metadata.tools`，带 credential 脱敏（`redact_tools`） |

## 4. Metheus 现状 [Metheus]

- **MCP 工具注册**：`crates/agent/src/agent/mcp.rs` 只注册三个工具：`mcp_register`（仅 root）、`mcp_list`、`mcp_call`（`mcp.rs:38-44`）。
  - 每个 MCP 工具都通过 `mcp_call` 这一个通用工具，以 `app`/`account`/`tool`/`arguments` 参数调用。这就是 Q12 所说的「generic mcp_call」形态。
  - 当没有任何 MCP 连接时，`omit_unconfigured_tools` 会在 `PrepareSystems::Edit` 中把 `mcp_list`/`mcp_call` 从 `ModelRequest.tools` 中移除（`mcp.rs:46-59`）。
- **`mcp_list` 的两种调用**（`crates/daemon-core/src/mcp/tools.rs:31-74`）：
  - 不带 `app` 时仅列出应用和账号，**不访问网络**。但 `store/mcp.rs:17–48,171–179` 的 `list_mcp` 读取并反序列化所有连接的完整 `metadata.tools`。`mcp/resources.rs:107–130` 也用这条路径列出 Trigger 的候选连接。
  - 带 `app` 时先 `resolve` 再 `discover`。当凭据就绪且对端支持工具时实时执行 `tools/list`，成功后返回全部定义（含 `inputSchema`）。这份 JSON 会进入工具结果。在上下文压力下，`crates/agent/src/agent/memory/tool_context.rs:29–69` 可能截断它。
- **`mcp_call` 的授权流程**（`tools.rs:113-142`）依次是：
  1. `resolve`
  2. 检查 Blocked
  3. `prepare_effect`
  4. **再一次 `discover`**，即网络 `tools/list`
  5. `select_tool`
  6. `check_execution`
  7. 审批

  派发前还会再次发现，检查修订号、定义和适用的凭据，符合条件的读重试还会复核（`tools.rs:264–350`）。因此从列详情到成功执行，支持工具的正常连接通常有 **三轮发现**，每轮可跨多页。已知工具可以直接调用，省去列详情这一步（`apps/agent-daemon/tests/conversation/mcp.rs:357–378`）。
- **只读判断**：`is_read`（`registry.rs:540`）**不读 MCP annotations**，而是用 endpoint、name 和 `input_schema` 三者完全匹配一张已审核的 read 列表。这与 MCP 规范中「annotations 不可信」的要求一致。
- **分页**：最多 16 页（`MAX_TOOL_PAGES`），并拒绝重名工具和重复 cursor（`client.rs:285-330`）。
- **协议与缓存**：`mcp/client.rs:377–392` 优先协商 2026-07-28，支持回退。`rmcp` 3.12.0 的 [分页结果](https://docs.rs/crate/rmcp/3.12.0/source/src/model.rs#1954) 有 `ttl_ms` 和 `cache_scope`，可通过 [Peer::listen](https://docs.rs/crate/rmcp/3.12.0/source/src/service/client.rs#1339) 订阅，过滤条件包括 `tools_list_changed`。Metheus 的 `list_tools` 仅消费工具与游标，未将分页缓存提示带入目录，也未发现工具列表变更订阅。
- **授权隔离**：`store/mcp.rs:366–395` 的 `rotate_mcp_grant` 更新凭据时保留连接修订号。私有缓存如仅按连接和修订号复用，会遗漏这类授权变化。应在凭据轮换时失效，避免把明文凭据写进缓存键或日志。
- **Scheduled task 的按 turn 发现**（`crates/agent/src/agent/scheduled_tasks.rs:183-265`）：
  1. `discover_scheduled_tasks` 校验 `ActiveTurn` 和 `ToolAccess`，然后在 turn 实体上插入 `ScheduledTasksDiscovered`。
  2. `hide_until_discovered` 在 `PrepareSystems::Edit` 中把 `scheduled_tasks` 从未发现过它的 turn 的请求中删除。

  这就是一套现成的 **turn 级可见性 + Rig 请求编辑** 先例。
- **工具访问**：root agent 的 `ToolAccess::only(shared ∪ root_only)`（`conversation.rs:622-623`）。授权白名单与「是否可见」是两回事，已经分开。
- **已知工具名**：`daemon-core/src/tool_names.rs` 维护日志和恢复用的已知工具名，用于防止动态名称泄露 secret。`discover_scheduled_tasks` 和 `mcp_list` 不在这个列表中，会被记为 `"tool"`。如果新增 `tool_search` 或原生 MCP 工具名，需要决定是否加入。

## 5. 与 Rig 0.47.1 的关系 [Metheus/Rig 源码]

- **请求编辑**：`rig-ecs-0.47.1/src/stage.rs` 中的 `PrepareSystems::Edit` 文档写明：“The composed request is edited as it will be sent: its prompt, messages, tools and options”。**Q13 的「Rig 请求编辑」能力在当前版本已存在，并且已被两处使用**（§4）。
- **Anthropic provider**：
  - `providers/anthropic/completion.rs` 的 `tools()` 会把 Rig 工具和 `additional_params` 中的 `tools` **原样**拼在一起。
  - 缓存标记点会跳过 `defer_loading: true` 的工具（`spot_block` 中的 `rfind(... != defer_loading true)`）。
  - streaming 测试保留了 `server_tool_use`/`tool_search_tool_result` 原生块的顺序（`streaming/tests/envelope_regressions.rs`）。
  - 结论 [推断]：在 Anthropic 上，**服务端 tool search（regex/bm25）理论上可以通过 additional_params 注入**。但这意味着检索算法、上限和失败语义都由 Anthropic 决定，与「确定性、本地、跨 provider 一致」的已同意方向冲突。
  - [Rig 的 `ToolResultContent`](https://docs.rs/crate/rig-core/0.47.1/source/src/completion/message.rs#433) 只有 Text、Image、Json 三种。Anthropic [编码器](https://docs.rs/crate/rig-core/0.47.1/source/src/providers/anthropic/completion.rs#414) 把 Json 转成 `text(&value.to_string())`。普通工具返回 JSON 无法发出原生 `tool_reference` 块。保留服务端事件与构造客户端引用是两种能力。
- **OpenAI provider**：在 `rig-core-0.47.1/src/providers/openai` 中未找到 `tool_search` 或 `defer_loading` 的专用处理。尚无证据表明当前 Agent 循环能完成原生 `tool_search_call` / `tool_search_output` 往返。
- **对比**：本仓库目前没有任何 `defer_loading`/`tool_reference`/`tool_search` 的引用。
- **[推断] 由此可知**：
  - 两家原生协议需要分别适配。跨 provider 的起点可以是本地搜索，内置工具按需加入请求，MCP 定义走工具结果。也可以实验固定通用调用器，比较参数错误率和缓存命中率。
  - `rig-ecs` 的 `tools.rs:44,485–495` 和 `turn.rs:1221–1250` 显示，Rig 先按名称排序并收集获准定义的 `Arc`，随后才编辑请求。筛选能减少发送内容，注册与定义构建仍会发生。

## 6. 对已同意方向的证据检验

| 已同意项 | 支持证据 | 需要注意的反证或风险 |
|---|---|---|
| 统一 `tool_search` | Codex 有单一 `tool_search` 工具（§2.4）；Anthropic 和 OpenAI 也都只有一个检索入口 | 无 |
| 确定性词法检索 | Codex 用 BM25（§2.4）；Anthropic 提供 regex/BM25 变体 | Anthropic 的排障说明称 “Claude doesn't find expected tools” 通常是描述缺少关键词。词法检索对非英文 query 的召回未见一手评估；Codex 的 BM25 固定用 `Language::English`。Metheus 有 i18n（`docs/i18n.md`），中文 query 的召回需要实测 |
| Core allowlist | Anthropic 建议常用 3–5 个不延迟，Claude Code 有 `alwaysLoad` | Claude Code 的 `_meta` 扩展允许服务器表达常驻偏好，用户配置可以覆盖。Metheus 可继续由本地白名单决定。`_meta` 扩展与 MCP `annotations` 属于不同字段 |
| turn 级可见性 | Metheus 现有 scheduled task 先例 | **Claude Code 的作用域是会话直到 compaction**，OpenAI client 模式下已加载的工具也在后续 turn 保持可用。turn 级会让多 turn 任务反复搜索，每次搜索都是一次额外的模型往返（OpenAI 原文：“Discovery adds a step”） |
| 预算 | Anthropic 默认 5 条，Codex 默认 8 条，Claude Code 默认 5 条 | 预算应在「单次结果条数」和「每 turn 累计可见 schema 字节」两个维度分别度量；一手来源只给出前者的默认值 |
| daemon 缓存 | Codex 的缓存目录、Claude Code 的 `MCP_DISCOVERY_CACHE`、MCP 2026-07-28 的 `ttlMs` / `cacheScope` | 应分别处理目录浏览和执行复核，并覆盖凭据轮换 |
| 轻量本地读 | `mcp_list` 不带 app 时已只读 SQLite | 列出账号仍会解析完整工具清单，见 §4 |
| 授权独立 | MCP 建议保留人工确认能力。Metheus 的 `mcp_call` 执行前实时核对，`is_read` 走审核表 | 搜索命中无法代替执行授权 |

### 提示缓存的代价

- 两家 API 的原生设计都是 **`tools` 前缀保持稳定，发现结果追加到末尾**（§2.1、§2.2）。
- [Anthropic 缓存规则](https://platform.claude.com/docs/en/agents-and-tools/tool-use/tool-use-with-prompt-caching) 明确写出 `tools → system → messages` 的顺序，修改工具定义会使依赖原清单的整段缓存失效。`hide_until_discovered` 在展开时改变顶层清单。已有相同前缀的缓存能否命中、请求是否达到缓存门槛，仍需实际测量。
- `mcp_list` 将定义放入工具结果，可以保持顶层工具清单稳定。普通文本里的 schema 仍占用上下文，也可能在压缩时被截断。
- **[待测]**：比较「改 `tools` 数组」和「schema 放在 tool result + 通用调用器」两种方式的 cache read token 比例。

## 7. Q12–Q17 分析（不做决定）

### Q12：保留内置工具原生调用，MCP 是否继续使用 `mcp_call`

内置工具可沿用 Rig 的注册和派发流程，搜索后在下一次模型请求中提供定义。以下比较 MCP 的两种调用方式。

- **原生**：每个发现的 MCP 工具在发现后作为独立 Rig 工具出现在 `tools` 中。
  - 优点：
    - 模型可以直接看到参数约束。严格模式是否可用取决于模型和具体 schema。
    - 模型调用方式与内置工具一致。
  - 缺点：
    - 需要动态注册或按名分发。
    - 工具名要跨 server 去重，例如加前缀；MCP 2026-07-28 也建议这么做。
    - `tool_names.rs` 必须继续把动态名称记为 `"tool"`。
    - 改动 `tools` 数组带来缓存影响（§6）。
- **通用 `mcp_call`**（现状）：
  - 优点：
    - `tools` 稳定。
    - schema 经 tool result 进入上下文，只追加不改前缀。
    - 授权链已经集中在一处（`tools.rs:113`）。
  - 缺点：`CallArgs.arguments` 只声明通用对象（`tools.rs:643–654`），模型提供方无法据此约束某个远端工具的具体参数。需覆盖协议错误和带 `isError` 的执行结果。
- **可测指标**：参数错误率（`isError` 或 schema 校验失败）、cache read 比例、每任务往返次数。

### Q13：Rig 请求编辑

- 能力已存在（§5），不是阻塞点。
- 真正的问题是 **编辑的粒度和稳定性**：每个请求重算可见集时，是否保证工具顺序确定（避免无谓的缓存失效）？
- **可测**：同一 turn 内，工具可见范围和配置均未变化时，连续两次请求的 `tools` 序列化字节是否完全相同。

### Q14：agent / turn 作用域

- 先例分布：
  - turn：Metheus scheduled task。
  - 会话直到 compaction：Claude Code。
  - client 模式「无需再次加载」：OpenAI。
- [建议] 让 Subagent 独立维护发现集。现有 `ToolAccess` 已按 `shared` / `root_only` 缩小授权范围，父 Agent 的发现结果不应扩大该范围。
- **可测**：对多 turn 任务比较 turn 级与 agent 级作用域下的 `tool_search` 调用次数和总 input token。

### Q15：搜索时不做全局网络扇出

- **一手支持**：
  - MCP 2026-07-28 缓存规范建议避免将 TTL 当作轮询触发器。
  - Codex 可以使用缓存目录。
  - Anthropic 的搜索在单次调用的内存中完成。
- **风险**：
  - 缓存陈旧：没有 `list_changed` 处理，`ttlMs` 默认为 0。
  - 一个从未被 `discover` 过的连接，在缓存里没有工具，因此搜不到。
- [建议] 未索引时提供应用级条目，标明尚未获取工具清单，待选中连接再发现。将“未索引”和“已索引但无匹配”分开。
- **可测**：在连接新增或变更后，首次搜索的召回率。

### Q16：静态元数据

- [建议] 内置工具在注册位置声明名称、简述、别名、来源与加载策略。目录读取这些轻量字段，完整 schema 留到需要时展示。
- MCP 工具从已获取的数据提取可搜索摘要，缺少 `description` 时仍能按名称定位。服务器提供的文字只参与匹配。Core 白名单和只读分类由 Metheus 控制（§4）。

### Q17：`discover_scheduled_tasks` 与 `mcp_list` 的分阶段迁移

- [建议] `discover_scheduled_tasks` 与 `tool_search` 可以共享本轮的展开状态。仅列出候选时不自动展开全部匹配项。选定工具后仍检查当前轮次和 `ToolAccess`，兼容现有专用入口。
- `mcp_list` 同时承担两项职责：
  - 账号歧义消解：提示中写明 “If multiple connections match, ask the user”。
  - schema 获取。

  `tool_search` 若只做后者，账号选择逻辑仍需保留在 `resolve` 或 `mcp_call` 中。现有 `resolve` 已经独立于 `catalog`，这一点有利。
- **可测**：迁移前后 `apps/agent-daemon/tests/conversation/{mcp,scheduled_tasks}.rs` 的行为等价性，尤其是多账号歧义提示和 Blocked 拒绝。

## 8. 不确定性

1. 本文对照公开文档与锁定源码，未调用真实模型测量缓存命中率、任务总成本、召回率或延迟。其他产品的默认值无法替代本项目的基准测试。
2. `rmcp` 提供订阅能力。尚未对照真实服务器验证断线、重连、旧协议回退与通知丢失时的行为。
3. 协议结论以正式版本为准，未检查进行中的 MCP 草案 PR。

## 9. 验证方法

### 本地读取的合成实验

使用 Python `sqlite3` 和内存 SQLite 3.51.0，固定 100 个连接。按 `apps/agent-daemon/tests/conversation/mcp.rs:23` 的参数样例生成工具，名称包含连接和工具序号，使每行 metadata 不同。两种查询都返回相同的连接 ID 和状态。每种执行 15 次，去掉前两次，取其余 13 次的中位数。

| 每个连接的工具数 | 从完整 metadata 用 `json_extract` 取状态 | 从单独的摘要表读取状态 |
|---:|---:|---:|
| 10 | 0.271 ms | 0.024 ms |
| 100 | 2.208 ms | 0.024 ms |
| 500 | 10.917 ms | 0.025 ms |

这说明仅把字段提取移到 SQLite 内部，查询开销仍可能随 JSON 大小增加。实验仅比较两种候选查询，没有测量现有 Rust 路径、磁盘 I/O、摘要维护开销或端到端收益。是否值得单独存储摘要还要用实际目录规模验证。

### 待验证的实验

1. **缓存**：固定 transcript，对比「A：改 `tools` 数组」和「B：schema 放入 tool result」。在 Anthropic 和 OpenAI 上分别记录 `cache_read_input_tokens` 或等价指标。
2. **召回**：用中英文 query 和现有 catalog（`mcpCatalog.json`）构造金标集，测量 BM25 或词法检索的 top-k 命中率；k 取 5 和 8，对应 §2 中各家的默认值。
3. **往返次数**：多 turn 任务在 turn 级与 agent 级作用域下的 `tool_search` 调用次数。
4. **陈旧性**：在服务器变更工具后，测量从搜索结果到 `mcp_call` 执行前实时核对之间的失败率，以及错误信息是否可供模型自我纠正。
5. **隔离**：对同一应用的两个账号，以及连接修订号不变但凭据已轮换的情形，确认私有目录不会跨授权上下文复用。
6. **本地读取**：固定连接数，逐步增加每个连接的工具数量，比较完整反序列化、SQLite JSON 字段提取、独立摘要读取的分配量与耗时。检查普通搜索和无应用参数的目录查询均不连接远端。
