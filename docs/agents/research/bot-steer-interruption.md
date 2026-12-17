# 研究笔记：对话式 Agent 的中途转向（Steer）、打断（Interrupt）与消息排队机制

- 日期：2026-12-16
- 本文为历史调研与源码证据记录，聚焦主流 AI Agent 项目、模型提供方 API 与本仓库现状在 **bot steer / 打断 / 排队 / 取消** 方面的工程边界。已采纳的架构取舍见 [ADR 0043](../adr/0043-detach-and-steer-mid-turn-messages.md)，唯一权威的 Phase 1 产品规范、Protocol 19 契约与交付顺序见 [Bot Steer 规范](../../specs/bot-steer-interruption.md)。
- 标记约定：**[API]** 表示模型提供方 API 的能力与协议约束，**[Protocol]** 表示客户端/服务端或跨进程协议契约，**[Harness]** 表示某个 Agent 运行时、CLI 或 Daemon 的实际实现，**[Metheus]** 表示本仓库（基线 `cb941fa6`）及锁定版本 Rig 0.47.1 现状，**[推断]** 表示由一手证据推出的设计推论，**[待测]** 表示需在具体产品与负载下实测验证的问题。

## 0. 摘要

1. **社区已将“用户中途发消息”拆分为至少四类正交原语，而非单一“打断”按钮**：软转向（Soft Steer，不终止当前执行、在下个安全边界注入）、后续排队（Follow-up Queue，等当前轮次完全结束后开启新轮）、防抖合批（Collect / Debounce，多条连续输入合并成单轮）、硬停止/取消（Hard Stop / Interrupt，立即中止当前流与工具）以及回滚（Rollback / Rewind）。
2. **软转向的主流注入点已收敛到“步骤边界 / 工具批次结束之后”，而非强杀运行中工具** [Harness]：
   - **Pi** 早期版本在串行工具间检查 steer 并跳过剩余工具，引入并行工具执行后明确改为“等待当前 assistant 消息的整批工具执行完毕再注入 steer”，仅在硬 `abort()` 时跳过未启动工具并补合成错误结果。
   - **Codex** 的 `turn/steer` 将输入写入当前活跃 turn 的 `pending_input`，由主循环在下一次采样前消费（`AfterCompleteResponse` 模式下已缓冲但未派发的工具会在派发前复核并跳过）。
   - **OpenClaw** 做了最细粒度的折中：默认不打断普通工具，但会**立即打断纯等待类工具**（后台命令继续运行），并在并行批次启动前若已有 steer 等待时将批次**降级为串行**，以便执行首个调用后跳过未启动尾部并生成合成结果。
3. **“脱离等待（Detach / Background）”成为比“强杀进程”更优雅的中间层语义** [Harness]：Claude Code（`Ctrl+Enter` / `backgroundTasks()`）、OpenClaw（steer 打断 `exec`/`agents_wait` 等待但保留后台进程）、Cline（`proceedWhileRunningCommand`）不约而同把“让模型立刻读到新指令”与“杀死耗时命令/子 Agent”解耦。
4. **LLM Provider API 对中途打断施加了不可违背的结构与缓存不变量** [API]：
   - **配对不变量**：Anthropic 强制要求 `tool_use` 之后紧跟的 `user` 消息必须包含全部对应的 `tool_result`，且**所有 `tool_result` 块必须排在 `content` 数组最前面**、用户转向文本排在后面；OpenAI Responses API 同样要求每个 `function_call` 有对应 `call_id` 的 `function_call_output`。
   - **缓存与确定性**：两家提示缓存均按前缀严格匹配。追加式软转向（Append-Only）可保住已有前缀；Codex 甚至在历史修复层用固定 UUID 命名空间生成合成 `FunctionCallOutput` 的 ID，以防止反复规范化破坏提示缓存。需注意旧款带 thinking 的 Claude 模型在追加非 `tool_result` 用户文本时会剥离历史 thinking 块并使缓存失效（Opus 4.5+ / Sonnet 4.6+ / Haiku 5.5 等新模型默认保留）。
5. **在异步/多渠道 Daemon 中，并发竞态、子 Agent 级联止损与权限边界与主循环同等重要** [Protocol / Harness]：包括乐观并发校验（Codex `expectedTurnId`）、中断回执（Claude Code `interrupt_receipt_v1` 返回 `still_queued`）、单会话门铃与结算窗口（OpenCode `SessionRunCoordinator`）、递归停止树防晚到子汇报误唤醒（OpenCode `SessionStopTree`），以及多参与者转向不得提权（OpenClaw `allowCollaborativeSteering`）。

## 1. 一手资料与固定版本

| 来源 | URL / 固定版本 |
|---|---|
| OpenAI Codex（`main` 固定提交 `1d81b7db0f9f5e63556f922043a321676a1ae1a7`） | [`app-server-protocol/src/protocol/v2/turn.rs`](https://github.com/openai/codex/blob/1d81b7db0f9f5e63556f922043a321676a1ae1a7/codex-rs/app-server-protocol/src/protocol/v2/turn.rs)、[`core/src/session/turn_input.rs`](https://github.com/openai/codex/blob/1d81b7db0f9f5e63556f922043a321676a1ae1a7/codex-rs/core/src/session/turn_input.rs)、[`core/src/session/turn.rs`](https://github.com/openai/codex/blob/1d81b7db0f9f5e63556f922043a321676a1ae1a7/codex-rs/core/src/session/turn.rs)、[`core/src/session/sampling_interrupt.rs`](https://github.com/openai/codex/blob/1d81b7db0f9f5e63556f922043a321676a1ae1a7/codex-rs/core/src/session/sampling_interrupt.rs)、[`core/src/tasks/mod.rs`](https://github.com/openai/codex/blob/1d81b7db0f9f5e63556f922043a321676a1ae1a7/codex-rs/core/src/tasks/mod.rs)、[`core/src/stream_events_utils.rs`](https://github.com/openai/codex/blob/1d81b7db0f9f5e63556f922043a321676a1ae1a7/codex-rs/core/src/stream_events_utils.rs)、[`core/src/tools/parallel.rs`](https://github.com/openai/codex/blob/1d81b7db0f9f5e63556f922043a321676a1ae1a7/codex-rs/core/src/tools/parallel.rs)、[`core/src/context_manager/normalize.rs`](https://github.com/openai/codex/blob/1d81b7db0f9f5e63556f922043a321676a1ae1a7/codex-rs/core/src/context_manager/normalize.rs)、[`tui/src/keymap.rs`](https://github.com/openai/codex/blob/1d81b7db0f9f5e63556f922043a321676a1ae1a7/codex-rs/tui/src/keymap.rs)、[`tui/src/app_server_session/user_message_submission.rs`](https://github.com/openai/codex/blob/1d81b7db0f9f5e63556f922043a321676a1ae1a7/codex-rs/tui/src/app_server_session/user_message_submission.rs) |
| Claude Code & Claude Agent SDK 官方文档 | [Interactive mode](https://code.claude.com/docs/en/interactive-mode.md)、[Agent SDK: Streaming input](https://code.claude.com/docs/en/agent-sdk/streaming-vs-single-mode.md)、[Agent SDK: Agent loop](https://code.claude.com/docs/en/agent-sdk/agent-loop.md)、[TypeScript SDK reference](https://code.claude.com/docs/en/agent-sdk/typescript.md)、[Python SDK reference](https://code.claude.com/docs/en/agent-sdk/python.md) |
| Pi（`earendil-works/pi`，原 `badlogic/pi-mono`，固定提交 `18a1212c1dc6bf61bef2c18c458ffe66a8dd4af5`） | [`packages/agent/src/agent.ts`](https://github.com/earendil-works/pi/blob/18a1212c1dc6bf61bef2c18c458ffe66a8dd4af5/packages/agent/src/agent.ts)、[`packages/agent/src/agent-loop.ts`](https://github.com/earendil-works/pi/blob/18a1212c1dc6bf61bef2c18c458ffe66a8dd4af5/packages/agent/src/agent-loop.ts)、[`packages/agent/CHANGELOG.md`](https://github.com/earendil-works/pi/blob/18a1212c1dc6bf61bef2c18c458ffe66a8dd4af5/packages/agent/CHANGELOG.md)、[`packages/coding-agent/docs/settings.md`](https://github.com/earendil-works/pi/blob/18a1212c1dc6bf61bef2c18c458ffe66a8dd4af5/packages/coding-agent/docs/settings.md)、[`packages/coding-agent/docs/keybindings.md`](https://github.com/earendil-works/pi/blob/18a1212c1dc6bf61bef2c18c458ffe66a8dd4af5/packages/coding-agent/docs/keybindings.md) |
| OpenClaw（`openclaw/openclaw`，固定提交 `ec1fb9b578b78680736e3fce03e47aecc45f97de`） | [`docs/concepts/queue.md`](https://github.com/openclaw/openclaw/blob/ec1fb9b578b78680736e3fce03e47aecc45f97de/docs/concepts/queue.md)、[`docs/concepts/queue-steering.md`](https://github.com/openclaw/openclaw/blob/ec1fb9b578b78680736e3fce03e47aecc45f97de/docs/concepts/queue-steering.md)、[`src/auto-reply/reply/queue/normalize.ts`](https://github.com/openclaw/openclaw/blob/ec1fb9b578b78680736e3fce03e47aecc45f97de/src/auto-reply/reply/queue/normalize.ts)、[`src/auto-reply/reply/queue/queue-settings.types.ts`](https://github.com/openclaw/openclaw/blob/ec1fb9b578b78680736e3fce03e47aecc45f97de/src/auto-reply/reply/queue/queue-settings.types.ts) |
| LangGraph / LangSmith Agent Server（`langchain-ai/langgraph`，固定提交 `e9711e6a0177877dde3ba2dfa08dbba69f678a7e`） | [`libs/sdk-py/langgraph_sdk/schema.py`](https://github.com/langchain-ai/langgraph/blob/e9711e6a0177877dde3ba2dfa08dbba69f678a7e/libs/sdk-py/langgraph_sdk/schema.py)、[`libs/langgraph/langgraph/types.py`](https://github.com/langchain-ai/langgraph/blob/e9711e6a0177877dde3ba2dfa08dbba69f678a7e/libs/langgraph/langgraph/types.py)、[LangSmith Double texting](https://docs.langchain.com/langsmith/double-texting.md) |
| OpenCode（`anomalyco/opencode`，固定提交 `bd7edc7f0b6dd3aed4381e21f6829e59b0333231`） | [`packages/schema/src/session-inbox.ts`](https://github.com/anomalyco/opencode/blob/bd7edc7f0b6dd3aed4381e21f6829e59b0333231/packages/schema/src/session-inbox.ts)、[`packages/core/src/session/inbox.ts`](https://github.com/anomalyco/opencode/blob/bd7edc7f0b6dd3aed4381e21f6829e59b0333231/packages/core/src/session/inbox.ts)、[`packages/core/src/session/run-coordinator.ts`](https://github.com/anomalyco/opencode/blob/bd7edc7f0b6dd3aed4381e21f6829e59b0333231/packages/core/src/session/run-coordinator.ts)、[`packages/core/src/session/runner/index.ts`](https://github.com/anomalyco/opencode/blob/bd7edc7f0b6dd3aed4381e21f6829e59b0333231/packages/core/src/session/runner/index.ts)、[`packages/core/src/session/runner/step.ts`](https://github.com/anomalyco/opencode/blob/bd7edc7f0b6dd3aed4381e21f6829e59b0333231/packages/core/src/session/runner/step.ts)、[`packages/core/src/session/stop-tree.ts`](https://github.com/anomalyco/opencode/blob/bd7edc7f0b6dd3aed4381e21f6829e59b0333231/packages/core/src/session/stop-tree.ts)、[`packages/cli-rs/crates/tui/src/prompt/submit.rs`](https://github.com/anomalyco/opencode/blob/bd7edc7f0b6dd3aed4381e21f6829e59b0333231/packages/cli-rs/crates/tui/src/prompt/submit.rs) |
| OpenHands Software Agent SDK（`OpenHands/software-agent-sdk`，固定提交 `9df2299e7174e7cd527bfb5e42c96ee18d3a0584`） | [`cancellation.py`](https://github.com/OpenHands/software-agent-sdk/blob/9df2299e7174e7cd527bfb5e42c96ee18d3a0584/openhands-sdk/openhands/sdk/conversation/cancellation.py)、[`impl/local_conversation.py`](https://github.com/OpenHands/software-agent-sdk/blob/9df2299e7174e7cd527bfb5e42c96ee18d3a0584/openhands-sdk/openhands/sdk/conversation/impl/local_conversation.py)、[`turn_pickup.py`](https://github.com/OpenHands/software-agent-sdk/blob/9df2299e7174e7cd527bfb5e42c96ee18d3a0584/openhands-sdk/openhands/sdk/conversation/turn_pickup.py) |
| Cline（`cline/cline`，固定提交 `df56020eed56a6f375e39f04746968d41d0b4df6`） | [`apps/vscode/src/core/controller/task/cancelTask.ts`](https://github.com/cline/cline/blob/df56020eed56a6f375e39f04746968d41d0b4df6/apps/vscode/src/core/controller/task/cancelTask.ts)、[`cancelQueuedPrompt.ts`](https://github.com/cline/cline/blob/df56020eed56a6f375e39f04746968d41d0b4df6/apps/vscode/src/core/controller/task/cancelQueuedPrompt.ts)、[`proceedWhileRunningCommand.ts`](https://github.com/cline/cline/blob/df56020eed56a6f375e39f04746968d41d0b4df6/apps/vscode/src/core/controller/task/proceedWhileRunningCommand.ts) |
| Anthropic Messages API 官方文档 | [Handle tool calls](https://platform.claude.com/docs/en/agents-and-tools/tool-use/handle-tool-calls.md)、[Prompt caching](https://platform.claude.com/docs/en/build-with-claude/prompt-caching.md)、[Streaming](https://platform.claude.com/docs/en/build-with-claude/streaming.md)、[Handling stop reasons](https://platform.claude.com/docs/en/build-with-claude/handling-stop-reasons.md) |
| OpenAI Responses API 官方文档 | [Background mode](https://developers.openai.com/api/docs/guides/background.md)、[Function calling](https://developers.openai.com/api/docs/guides/function-calling.md)、[Streaming responses](https://developers.openai.com/api/docs/guides/streaming-responses.md)、[Prompt caching](https://developers.openai.com/api/docs/guides/prompt-caching.md)、[Conversation state](https://developers.openai.com/api/docs/guides/conversation-state.md) |

未采用：所有未经一手源码或官方文档核实的二手博客总结。说明：`badlogic/pi-mono` 仓库已迁移/重定向至 `earendil-works/pi`；OpenHands 的核心 Python Agent 运行时位于 `OpenHands/software-agent-sdk` 而非 `OpenHands/OpenHands` 主前端仓库。

---

## 2. 一手证据：七大生态与协议实现

### 2.1 OpenAI Codex CLI（`openai/codex`）[Protocol / Harness]

- **App Server 协议原语**（[`v2/turn.rs`](https://github.com/openai/codex/blob/1d81b7db0f9f5e63556f922043a321676a1ae1a7/codex-rs/app-server-protocol/src/protocol/v2/turn.rs)）：
  - `TurnStatus` 显式区分四态：`Completed`、`Interrupted`、`Failed`、`InProgress`。
  - 三个核心 RPC：`turn/start`（`TurnStartParams`）、`turn/steer`（`TurnSteerParams`）、`turn/interrupt`（`TurnInterruptParams { thread_id, turn_id }`）；另有实验性 `turn/settings/update`（`TurnSettingsUpdateParams`），允许对运行中的单个 turn 动态修改 `model`、`effort`、`summary`、`approvals_reviewer`、`environments` 等参数且只影响后续步骤，不改变已捕获步骤或未来 turn。
  - **`expected_turn_id` 乐观并发前提**：`TurnSteerParams` 强制携带 `expected_turn_id: String`（以及可选的 `client_user_message_id`、`additional_context`）。服务端在 [`turn_input.rs`](https://github.com/openai/codex/blob/1d81b7db0f9f5e63556f922043a321676a1ae1a7/codex-rs/core/src/session/turn_input.rs) 的 `steer_input()` 中持 `active_turn` 锁原子校验：若无活跃 turn 返回 `NotSubmittedReason::NoActiveTurn`，若 `expected_turn_id != active_turn_id` 返回 `NotSubmittedReason::ExpectedTurnMismatch { expected, actual }`。客户端（[`user_message_submission.rs`](https://github.com/openai/codex/blob/1d81b7db0f9f5e63556f922043a321676a1ae1a7/codex-rs/tui/src/app_server_session/user_message_submission.rs)）据此解析 `ActiveTurnSteerRace` 并在 ID 漂移时同步后重试一次。
  - **不可转向的特殊任务**：`steer_input()` 只允许 `TaskKind::Regular` 接收 steer；`TaskKind::Review` 与 `TaskKind::Compact` 直接拒绝并返回 `NotSubmittedReason::ActiveTurnNotSteerable { turn_kind: NonSteerableTurnKind::Review | Compact }`。同时要求 `final_output_json_schema` 匹配，否则返回 `ActiveTurnOutputSchemaMismatch`。
- **Steer 的注入时机与工具边界**：
  - 在 [`session/turn.rs`](https://github.com/openai/codex/blob/1d81b7db0f9f5e63556f922043a321676a1ae1a7/codex-rs/core/src/session/turn.rs) 的主循环顶部，每次进入下一次 `run_sampling_request` 之前调用 `sess.input_queue.get_pending_input(&sess.active_turn)`，运行提示词 hook 并以 `PersistContext::SteeredUserInput` 持久化写入历史，然后构造新的 `SamplingInput`。
  - 在 [`tasks/mod.rs`](https://github.com/openai/codex/blob/1d81b7db0f9f5e63556f922043a321676a1ae1a7/codex-rs/core/src/tasks/mod.rs) 的 `on_task_finished()` 中，最终收尾与检查 `state.pending_input.is_empty()` 在同一把 `active_turn` 锁内原子完成：若在 turn 即将结束的瞬间有 steer 赢得竞态，则不结束 turn，而是继续采样循环（避免“迟到的 steer 被吃掉”）。
  - 在 [`stream_events_utils.rs`](https://github.com/openai/codex/blob/1d81b7db0f9f5e63556f922043a321676a1ae1a7/codex-rs/core/src/stream_events_utils.rs) 中，流式输出的每个工具调用在派发前检查取消标记；在 `ResponseProcessMode::AfterCompleteResponse` 模式下，已缓冲的工具调用还会额外在锁内检查 `!state.pending_input.has_user_input() && !preempt.is_cancelled()`，若用户已在响应落定期间 steer，则不真正执行该工具，直接调用 [`ToolCallRuntime::aborted_before_dispatch()`](https://github.com/openai/codex/blob/1d81b7db0f9f5e63556f922043a321676a1ae1a7/codex-rs/core/src/tools/parallel.rs) 返回 `success: Some(false)`、文本 `"aborted before dispatch"` 的合成 `FunctionCallOutput`。
- **硬打断（`turn/interrupt`）与子 Agent 采样边界中断**：
  - [`tasks/mod.rs`](https://github.com/openai/codex/blob/1d81b7db0f9f5e63556f922043a321676a1ae1a7/codex-rs/core/src/tasks/mod.rs) 中的 `handle_task_abort()` 执行四步清理：① 调用 `task.cancellation_token.cancel()` 并（当启用 `Feature::CodeModeInterrupt`）中断活跃 Code Mode cells；② 给任务最多 `GRACEFULL_INTERRUPTION_TIMEOUT_MS = 100` ms 的优雅退出宽限期，超时后强制 `handle.abort()`；③ 调用 `session_task.abort(...)` 并清空该 turn 的 `pending_input`（特意在任务观察到取消之后再清 pending approval，防止审批等待先于 `TurnAborted` 变成模型可见拒绝）；④ 按 `InterruptedTurnHistoryMarker`（`Disabled | ContextualUser | Developer`）写入一条模型可见的中断标记（`TurnAborted::INTERRUPTED_GUIDANCE`）。
  - 针对多 Agent 架构，[`sampling_interrupt.rs`](https://github.com/openai/codex/blob/1d81b7db0f9f5e63556f922043a321676a1ae1a7/codex-rs/core/src/session/sampling_interrupt.rs) 实现了 `SamplingInterrupt`：启用后仅取消子 Agent 的工具令牌与 MCP elicitation，同时允许其保留已采样的 item 或安装摘要，避免粗暴丢弃子 Agent 已完成的阶段性结论。
- **历史配对修复与缓存友好 ID**（[`context_manager/normalize.rs`](https://github.com/openai/codex/blob/1d81b7db0f9f5e63556f922043a321676a1ae1a7/codex-rs/core/src/context_manager/normalize.rs)）：
  - 每次 `for_prompt()` 发送前执行 `normalize_history()`：`ensure_call_outputs_present()` 扫描所有 `FunctionCall`、`LocalShellCall`、`CustomToolCall`、`ToolSearchCall`，对缺少配对输出的调用原地紧随其后插入合成输出（正文 `"aborted"`；`ToolSearchOutput` 返回空 `tools`），随后 `remove_orphan_outputs()` 删除无对应调用的孤儿输出。
  - **关键细节**：合成输出的 `id` 通过 `Uuid::new_v5(&SYNTHETIC_OUTPUT_ID_NAMESPACE, ...)` 从原调用的 `item_id` 确定性派生，源码注释明确写道：“Prompt normalization can run repeatedly without persisting its synthetic outputs, so the namespace and name format must remain stable across retries and resumes to preserve prompt-cache reuse.”
- **TUI 交互键位**（[`tui/src/keymap.rs`](https://github.com/openai/codex/blob/1d81b7db0f9f5e63556f922043a321676a1ae1a7/codex-rs/tui/src/keymap.rs)、[`chat_composer.rs`](https://github.com/openai/codex/blob/1d81b7db0f9f5e63556f922043a321676a1ae1a7/codex-rs/tui/src/bottom_pane/chat_composer.rs)）：
  - 任务运行中：`Enter`（`composer.submit`）默认触发 **Steer**；`Tab`（`composer.queue`）将草稿放入 **Queue** 等待下一轮；`Shift+Left` / `Alt+Up`（`edit_queued_message`）取回编辑排队消息。

### 2.2 Claude Code 与 Anthropic Claude Agent SDK [Harness / Protocol]

- **交互式 CLI 行为**（[Interactive mode](https://code.claude.com/docs/en/interactive-mode.md)）：
  - **默认 `Enter` = 排队/同 turn 软转向**：Claude 工作期间输入并按 `Enter` 不会打断当前轮次，排队条目在界面上以灰色展示（直到 Claude 开始响应）并保留发送时附带的 IDE 选区。消息类型决定投递时机：
    - **普通文本消息**：若在工具调用期间排队，工具调用结束后在**同一 turn 内**直接传给 Claude；若 turn 已先结束，则按顺序自动发出。
    - **斜杠命令与 `!` shell 命令**：推迟到整个 turn 结束后逐条按序执行（但 `/model`、`/effort`、`/fast`、`/status` 等少数命令会即时执行，其中 `/model` 确认缓存警告后在当前 turn 的下一次请求即生效，`/effort` 在工具调用期间排队消息即可在当前 turn 生效，`/fast` 保持到下一 turn）。
  - **立即发送（`Ctrl+Enter` / `Ctrl+X Ctrl+S`，`chat:sendNow`）**：v2.1.275 引入，v2.1.281 细化了分层语义：
    - 若正在运行 Bash、子 Agent 或其他**可后台化**的工作，该工作会被**移入后台继续运行**，Claude 在同一 turn 内立刻读取你的消息；
    - 若仅在生成文本回复，或运行不可后台化的任务，则**中断当前 turn** 并立即发送排队消息（若队列前部是 `!` shell 命令也直接中断 turn）。
  - **硬打断与取回**：
    - `Esc`：中断当前响应或工具调用（保留已完成工作），不提交草稿，但**保留并立即发送已排队的消息**。
    - `Up`（光标在首行且有排队消息时）：将排队消息取回输入框编辑。
    - `Ctrl+X Ctrl+K`（3 秒内按两次）：停止当前会话全部后台子 Agent，且可在后台子 Agent 的权限弹窗打开时直接触发。
    - `Esc Esc` / `rewind_files()`：基于文件 checkpoint 回滚代码状态。
- **Claude Agent SDK（TypeScript / Python）**（[Streaming input](https://code.claude.com/docs/en/agent-sdk/streaming-vs-single-mode.md)、[TypeScript SDK](https://code.claude.com/docs/en/agent-sdk/typescript.md)、[Python SDK](https://code.claude.com/docs/en/agent-sdk/python.md)）：
  - **流式输入与运行中注入**：通过 TS 的 `AsyncGenerator<SDKUserMessage>` / `streamInput(stream)` 或 Python 的 `ClaudeSDKClient.query()` 保持会话打开。在工具调用期间注入的用户消息，会在该批工具完成后送达 Claude 并与前序消息合并在同一响应中处理（结果消息通过 `user_message_uuids` 对齐响应覆盖了哪些用户消息）。
  - **`interrupt()` vs `AbortController` / `close()`**：
    - `query.interrupt()` / `client.interrupt()`（仅流式输入模式可用）：软终止当前响应但**保持会话存活**。被中断的响应以 `subtype: "error_during_execution"` 结束，其 `terminal_reason` 为 `"aborted_streaming"` 或 `"aborted_tools"`。已入队但尚未被 Claude 读取的消息在中断结束后仍会被处理。
    - **中断回执协议（`interrupt_receipt_v1`，v2.1.205+）**：`interrupt()` 解析返回 `SDKControlInterruptResponse { still_queued: string[]; cancelled?: string[] }`，显式告知调用方哪些待处理消息 UUID 仍在队列中（包括已出队准备进入下一轮的消息），彻底解决调用方“不知道哪条消息被吃掉、哪条还会执行”的竞态盲区。
    - `abortController` / `query.close()`：强制中止底层查询并终止子进程，消费循环抛出 `AbortError`。
    - 细粒度后台化控制：`backgroundTasks(toolUseId?)`（等同交互式 `Ctrl+B`）可将阻塞当前 turn 的 Bash/子 Agent 移入后台；`stopTask(taskId)` 按任务 ID 精准停止单个后台任务。
- **未核实项**：Claude Code CLI 为闭源分发，其内部在 `aborted_tools` 时向 Anthropic API 补发合成 `tool_result` 的具体文案与并发工具取消机制无法从公开源码核实。

### 2.3 Pi（`earendil-works/pi`，原 `badlogic/pi-mono`）[Harness]

- **双队列 API 与模式**（[`agent.ts`](https://github.com/earendil-works/pi/blob/18a1212c1dc6bf61bef2c18c458ffe66a8dd4af5/packages/agent/src/agent.ts)、[`settings.md`](https://github.com/earendil-works/pi/blob/18a1212c1dc6bf61bef2c18c458ffe66a8dd4af5/packages/coding-agent/docs/settings.md)）：
  - 当 `this.activeRun` 存在时调用 `agent.prompt()` 会直接抛出错误，强制调用方显式选择 `agent.steer(message)`（`steeringQueue`）或 `agent.followUp(message)`（`followUpQueue`）。
  - 两个队列均通过 `PendingMessageQueue` 配置消费粒度：`steeringMode` 与 `followUpMode` 可选 `"one-at-a-time"`（默认）或 `"all"`。前者每次边界只取出一条，后者一次倾空全部积压消息。提供 `peekQueuedMessages()` 供 UI 预览而不消费。
- **从“工具间跳过”到“等批次完成”的关键演进**（[`CHANGELOG.md`](https://github.com/earendil-works/pi/blob/18a1212c1dc6bf61bef2c18c458ffe66a8dd4af5/packages/agent/CHANGELOG.md)、[`agent-loop.ts`](https://github.com/earendil-works/pi/blob/18a1212c1dc6bf61bef2c18c458ffe66a8dd4af5/packages/agent/src/agent-loop.ts)）：
  - 社区早期广为流传的 Pi 设计是“在每次工具调用之间轮询 `getSteeringMessages()`，一旦有 steer 就跳过后续工具调用并补合成错误结果”。
  - **现行实现已变更**：在 `v0.58.3` 引入默认 `toolExecution: "parallel"` 并行工具执行后，后续版本的 `CHANGELOG.md:553` 明确记录：*“Fixed steering messages to wait until the current assistant message's tool-call batch fully finishes instead of skipping pending tool calls.”*
  - 在固定提交的 `agent-loop.ts` 中，`runLoop()` 的双层循环结构非常干净：
    - **内层循环**：拉取 `getSteeringMessages()` → 追加到 `currentContext.messages` → `streamAssistantResponse()` → 若 `stopReason` 为 `"error"` 或 `"aborted"` 则立刻 `finishTurn` 并硬退出 → 若存在 `toolCalls`，若 `stopReason === "length"` 则走 `failToolCallsFromTruncatedMessage()` 全部报错（防止执行被截断的不完整 JSON 参数），否则调用 `executeToolCalls()` 完整跑完本批工具（顺序或并行，最终 `ToolResultMessage` 严格按 assistant 源码顺序落盘）→ `finishTurn` → 再次轮询 `getSteeringMessages()`，若仍有工具结果或 steering 消息则继续内层循环。
    - **外层循环**：仅当内层循环自然停止（无工具调用且无 steering）时，才轮询 `getFollowUpMessages()`，有则装入 `pendingMessages` 重启内层循环。
- **硬中止（`agent.abort()`）与合成 `ToolResultMessage`**：
  - `CHANGELOG.md:29`（`#9986`）记录了对批次中途 abort 的修复：当 `signal?.aborted` 在并行或串行工具批次执行过程中触发时，`prepareToolCall` 和 `executeToolCallsParallel` 不会再查找工具或调用 `beforeToolCall` hook，而是直接为每一个未启动/被跳过的工具调用生成 `isError: true`、内容为 `"Operation aborted"` 的 `ToolResultMessage`，确保 transcript 中不存在悬空的 `toolCall`。
- **TUI 键位**（[`keybindings.md`](https://github.com/earendil-works/pi/blob/18a1212c1dc6bf61bef2c18c458ffe66a8dd4af5/packages/coding-agent/docs/keybindings.md)）：
  - 运行中 `Enter` = Steer；`Alt+Enter`（Windows/WSL `Ctrl+Q`）= `app.message.followUp`；`Alt+Up`（Windows/WSL `Alt+Q`）= `app.message.dequeue` 取回编辑器；`Escape` = `app.interrupt` 硬中止；双 `Escape`（空编辑器）按 `doubleEscapeAction` 打开会话树 `/tree` 或 fork。

### 2.4 OpenClaw（`openclaw/openclaw`）[Harness]

OpenClaw 面向多聊天通道（WhatsApp、Telegram、Slack、Discord、Signal、iMessage、WebChat、CLI）与多后端（嵌入式 Pi、CLI、原生 Codex app-server），其队列与转向设计是当前开源社区对**对话式 Bot Daemon**工程边界覆盖最全的参考之一。

- **会话邮箱与 Lane 调度**（[`docs/concepts/queue.md`](https://github.com/openclaw/openclaw/blob/ec1fb9b578b78680736e3fce03e47aecc45f97de/docs/concepts/queue.md)）：
  - 所有后端（CLI、embedded、Codex）共享同一个物理**会话控制器邮箱（session controller mailbox）**，先在单会话维度严格串行化，再进入全局并发 lane（`main` 默认 `max(8, CPU * 4)`，受 `agents.defaults.maxConcurrent` 限制；子 Agent 使用 `agents.defaults.subagents.maxConcurrent` 默认 8；Swarm 收集器独立预算默认 32）。
  - 带老化上限的优先级调度：前台请求最多可超越普通任务 15s、后台任务 30s，超过后防饥饿，且**绝不抢占正在运行的 turn**。
- **队列模式与演进**（[`queue.md`](https://github.com/openclaw/openclaw/blob/ec1fb9b578b78680736e3fce03e47aecc45f97de/docs/concepts/queue.md)、[`normalize.ts`](https://github.com/openclaw/openclaw/blob/ec1fb9b578b78680736e3fce03e47aecc45f97de/src/auto-reply/reply/queue/normalize.ts)）：
  - 现行 `QueueMode` 仅四种：`steer`、`followup`、`collect`、`interrupt`。历史上的 `steer-backlog` / `steer+backlog` 已退役（`normalizePersistedQueueMode` 将其兼容映射为 `followup`，将旧 `queue` 映射为 `steer`）。
  - 通道默认值：默认 `mode: "steer"`，但 **Slack DM 默认 `"followup"`**（使连续消息各自成轮）。解析优先级：会话内 `/queue` 覆盖 > `messages.queue.byChannel.<channel>` > `messages.queue.mode` > 默认 `steer`。支持单条消息逃逸命令 `/followup <msg>` 与 `/steer <msg>`。
  - **持久入站与 `collect` 约束**：使用持久入站确认（durable ingress admission）的通道（如 Discord、Telegram）每条消息拥有独占确认生命周期，`collect` 会退化为 `followup`，避免某条消息已提交而同批另一条被拒造成确认撕裂；Gateway `chat.send` 仍支持 `collect` 合并，并在单事务中写入合并轮次并标记源输入已消费。
- **防抖、容量与溢出策略**（[`queue.md`](https://github.com/openclaw/openclaw/blob/ec1fb9b578b78680736e3fce03e47aecc45f97de/docs/concepts/queue.md)）：
  - `debounce`：内置默认 `500ms`（按单调耗时计算，不受系统时钟跳变影响），用于 `followup`/`collect` 出队静默窗，也用作 Codex `steer` 批处理发送 `turn/steer` 的静默窗；可按 `debounceMsByChannel` 覆写。
  - `cap`：默认 `20`（单会话可作为独立 turn 运行的队列上限）。
  - `drop` 策略（`QueueDropPolicy`）：
    - `"summarize"`（默认）：将超出 `cap` 的最旧消息合并为单个组合 turn（复用 `collect` 的 `[Queued messages while agent was busy]` 头），**保留全文与各自发送者上下文**，由 compaction 控制上下文大小而非丢弃正文。
    - `"old"`：丢弃最旧条目且不向模型暴露正文，仅向下一轮注入一条系统计数提示（如 `Dropped 2 queued messages because the session queue was full (drop: old). Latest sender: "Ana".`）。
    - `"new"`：队满直接拒绝最新消息。
  - 满载降级：可选的环境聊天事件（ambient room events）优先于用户请求被卸载；在 `summarize` 下转为最多 `min(cap, 20)` 条截断预览（正文限 160 字符）附加到待执行用户轮次作为非受信任背景上下文，不产生额外模型轮次。
- **精细的运行时 Steer 边界与并行降级**（[`docs/concepts/queue-steering.md`](https://github.com/openclaw/openclaw/blob/ec1fb9b578b78680736e3fce03e47aecc45f97de/docs/concepts/queue-steering.md)）：
  1. **打断等待，不杀后台**：若 steer 到达时模型正阻塞在等待类工具（`exec` 等待结果、`process` 轮询、`agents_wait`、`wait`），立即结束等待并返回 `"Interrupted by a new message."`，底层命令或子 Agent **继续在后台运行**并在结束时正常汇报，steer 在同一 turn 内直达模型。
  2. **串行批次**：首条可执行工具调用直接启动（视作已提交计划）；之后每条调用前（含异步解析、校验与前置 hook 后）检查 steer；若已有 steer，跳过未启动的剩余串行尾部。
  3. **并行批次的“启动前降级”**：若并行批次准备启动时已有 steer 在等待，OpenClaw 将该批次**降级为串行执行**（执行第一条后可跳过尾部）；但若并行批次已经启动后 steer 才到达，则不跳过，等全批结算后再注入。
  4. **合成跳过结果**：每个被跳过的工具调用均按 assistant 源码顺序发出成对 start/end 事件与合成结果 `"Skipped to process an incoming message."`（Control UI 标为 **Skipped**），保证历史配对有效。
  5. **UI 状态反馈与 `Send now` 升级**：等待中消息在 Control UI 下方显示状态（工具运行中显示 **Waiting for the current step to finish**，否则显示 *“The agent will see this before its next reply.”*）；对有写权限的用户额外提供 **Send now** 按钮，可在不结束整轮的前提下主动中断支持中断的运行中工具（不支持的工具会提示必须等待完成）。
- **多人协作与权限隔离**（[`queue.md`](https://github.com/openclaw/openclaw/blob/ec1fb9b578b78680736e3fce03e47aecc45f97de/docs/concepts/queue.md)、[`queue-steering.md`](https://github.com/openclaw/openclaw/blob/ec1fb9b578b78680736e3fce03e47aecc45f97de/docs/concepts/queue-steering.md)）：
  - `allowCollaborativeSteering`（默认 `true`，但 **Discord 群组频道/帖子中默认对不同认证发起者隔离为独立 followup**）：开启时同会话他人消息可进入活跃 turn，但**活跃 turn 保持原发起者的身份、已准备权限与工具绑定不变**（文档明确提示其安全含义：若开启，Bob 可能影响使用 Alice 权限执行的动作）；关闭时他人消息静默排队（或配 `collaborativeSteeringFallback: "reject"` 拒绝），由其本人在新轮次中按自身当前策略执行。
  - 待答问题优先拦截：当 Agent 正等待用户回答提问（pending question）时，纯文本输入优先路由给提问创建者（校验创建者权限与活跃 run），不走普通队列，且确认丢失时报告不确定性而不盲目重发。

### 2.5 LangGraph / LangSmith Agent Server（`langchain-ai/langgraph`）[Protocol / Harness]

LangGraph 生态中最容易被混淆的是**服务端并发防重（Double-Texting）**与**图内协作暂停（HITL `interrupt()`）**，两者机制与语义完全不同：

- **Double-Texting 四策略（`MultitaskStrategy`）**（[`sdk-py/langgraph_sdk/schema.py:86`](https://github.com/langchain-ai/langgraph/blob/e9711e6a0177877dde3ba2dfa08dbba69f678a7e/libs/sdk-py/langgraph_sdk/schema.py)、[LangSmith Double texting](https://docs.langchain.com/langsmith/double-texting.md)）：
  - 官方文档明确声明：**Double-texting 属于 LangSmith Agent Server 的特性，不包含在开源 LangGraph 框架内核中**。
  - `MultitaskStrategy = Literal["reject", "interrupt", "rollback", "enqueue"]`（默认 `enqueue`）：
    - `enqueue`：允许当前 run 完整跑完，后续请求按到达顺序依次执行。
    - `reject`：运行中拒绝并发新 run，原 run 不受干扰。
    - `interrupt`：立即停止当前 run（状态标为 `interrupted`）并保留最近一次已持久化的 checkpoint，以新输入从该 checkpoint 启动新 run。官方文档专门警示：**图逻辑必须自行处理中断边界的半成品状态（例如已发起但尚未完成的工具调用），必要时清理或补全，以免破坏后续状态**。
    - `rollback`：停止当前 run 并**彻底回滚删除**其全部中间进度（连同原 run 的初始输入一并从数据库抹除），以新输入从原 run 开始前的状态重跑。
  - 此外 SDK 还定义了 `DisconnectMode = Literal["cancel", "continue"]`（[`schema.py:79`](https://github.com/langchain-ai/langgraph/blob/e9711e6a0177877dde3ba2dfa08dbba69f678a7e/libs/sdk-py/langgraph_sdk/schema.py)），决定客户端断连时服务端 run 是取消还是继续执行。
- **图内 HITL `interrupt()`**（[`langgraph/types.py:976`](https://github.com/langchain-ai/langgraph/blob/e9711e6a0177877dde3ba2dfa08dbba69f678a7e/libs/langgraph/langgraph/types.py)）：
  - 由节点主动调用，抛出可恢复的 `GraphInterrupt` 异常并借助 Checkpointer 挂起图状态；客户端通过 `Command(resume=...)` 恢复。
  - **关键语义**：恢复时**从该节点的开头重新执行**全部逻辑（并非从 `interrupt()` 下一行续跑），因此节点内 `interrupt()` 之前的代码若有外部副作用必须幂等。这是一种同步协作审批机制，而非外部异步打断。

### 2.6 OpenCode、OpenHands SDK 与 Cline [Harness]

- **OpenCode（`anomalyco/opencode`）**：
  - **持久化 Inbox 与双投递语义**（[`session-inbox.ts`](https://github.com/anomalyco/opencode/blob/bd7edc7f0b6dd3aed4381e21f6829e59b0333231/packages/schema/src/session-inbox.ts)、[`inbox.ts`](https://github.com/anomalyco/opencode/blob/bd7edc7f0b6dd3aed4381e21f6829e59b0333231/packages/core/src/session/inbox.ts)、[`runner/index.ts`](https://github.com/anomalyco/opencode/blob/bd7edc7f0b6dd3aed4381e21f6829e59b0333231/packages/core/src/session/runner/index.ts)）：
    - `Session.Inbox.Delivery` 定义 `"steer" | "queue"`，默认 `"steer"`。`SessionRunner.reach()` 明确划分边界权限：步间继续（`Continue`）只提升 `steer`，进入/空闲边界才提升队首的 `queue` 项。TUI 中若输入框为空直接按 `Enter`，会自动把队首的 `queue` 消息即时提升为 `steer`（[`submit.rs:43-47`](https://github.com/anomalyco/opencode/blob/bd7edc7f0b6dd3aed4381e21f6829e59b0333231/packages/cli-rs/crates/tui/src/prompt/submit.rs)）。
  - **单 Fiber 协调器与门铃机制**（[`run-coordinator.ts`](https://github.com/anomalyco/opencode/blob/bd7edc7f0b6dd3aed4381e21f6829e59b0333231/packages/core/src/session/run-coordinator.ts)）：
    - 每个 session 至多由一个 fiber 拥有，用 `pendingWake`（门铃）弥合“最后一次检查队列”与“切回空闲”之间的非原子窗口（合并多次唤醒时 `"input"` 覆盖 `"steer"`）。
    - `interrupt()` 立即置 `stopping = true`、清零归属本次意图的旧门铃，并异步 `Fiber.interrupt` 让接口立即应答；清理期间新到达的唤醒会保留，并在 `settle` 阶段自动拉起后继执行，避免丢消息。
  - **协作取消与兄弟工具联动停止**（[`runner/step.ts`](https://github.com/anomalyco/opencode/blob/bd7edc7f0b6dd3aed4381e21f6829e59b0333231/packages/core/src/session/runner/step.ts)）：
    - 用户触发停止时，`stopTools` 先对注册了协作取消的工具调用 `cancel.trigger()` 并等待 `COOPERATIVE_STOP` 宽限期，超时再对未收敛工具执行 `Fiber.interruptAll`；进程关闭（`shutdown`）则直接全部中断。
    - 并发工具执行使用 `Effect.raceAll` 监听首个失败/用户拒绝（`Permission.DeclinedError` / `QuestionTool.CancelledError`），一旦某个工具被拒，立刻调用 `stopTools` 停掉所有仍在跑的兄弟工具，避免步骤被长尾兄弟工具卡住。
    - 最终在 `Effect.uninterruptibleMask` 内统一结算：为未完成工具写入 `TOOLS_INTERRUPTED`（`"Tool execution interrupted"`）或 `RESULT_MISSING`，并将 assistant 步骤标记为 `STEP_INTERRUPTED`。
  - **子 Agent 递归停止树**（[`stop-tree.ts`](https://github.com/anomalyco/opencode/blob/bd7edc7f0b6dd3aed4381e21f6829e59b0333231/packages/core/src/session/stop-tree.ts)）：
    - `stopTree(sessionID)` 在循环中清空待处理 inbox、标记 `CodeModeAgents.markStopping`（阻止晚到结算向父会话汇报）、安静取消后台 jobs、中断当前 session 并递归停止全部子 session，直到 inbox 为空、自身非活跃且无新生子 session 为止。
- **OpenHands Software Agent SDK（`OpenHands/software-agent-sdk`）**：
  - **清晰分离 `pause()` 与 `interrupt()`**（[`local_conversation.py`](https://github.com/OpenHands/software-agent-sdk/blob/9df2299e7174e7cd527bfb5e42c96ee18d3a0584/openhands-sdk/openhands/sdk/conversation/impl/local_conversation.py)、[`cancellation.py`](https://github.com/OpenHands/software-agent-sdk/blob/9df2299e7174e7cd527bfb5e42c96ee18d3a0584/openhands-sdk/openhands/sdk/conversation/cancellation.py)）：
    - `pause()` 为步间协作暂停：若 step 正在运行则立即返回、等该 step 结束再切为 `PAUSED`；若正等待 LLM 响应则状态立刻标为 `PAUSED`，但已发出的 LLM 调用自然完成。
    - `interrupt()` 为立即硬中断：先置位基于 `threading.Event` 的跨线程 `CancellationToken`（既可被事件循环线程也可被线程池 worker 读取，供 `ParallelToolExecutor` 跳过未启动工具与工具早退），再取消 `asyncio.Task` 立即打断飞行中 LLM 调用并记录 `InterruptEvent`（同步 `run()` 回退到 `pause()`）。
    - 被中断的工具调用发出带 `cancelled=True` 的 `AgentErrorEvent`（`"Tool call interrupted before completion. The conversation was paused."`）。
    - `send_message()` 非阻塞返回，待当前 step 释放状态锁后写入；[`turn_pickup.py`](https://github.com/OpenHands/software-agent-sdk/blob/9df2299e7174e7cd527bfb5e42c96ee18d3a0584/openhands-sdk/openhands/sdk/conversation/turn_pickup.py) 还通过 Unix socket 向宿主机发送 `turn_pickup` / `turn_finished` 信号，用于精确反馈“用户消息何时真正被 Agent 消费”。
- **Cline（`cline/cline`）**：
  - 任务控制器层显式区分四类控制 RPC（[`cancelTask.ts`](https://github.com/cline/cline/blob/df56020eed56a6f375e39f04746968d41d0b4df6/apps/vscode/src/core/controller/task/cancelTask.ts)、[`cancelQueuedPrompt.ts`](https://github.com/cline/cline/blob/df56020eed56a6f375e39f04746968d41d0b4df6/apps/vscode/src/core/controller/task/cancelQueuedPrompt.ts)、[`proceedWhileRunningCommand.ts`](https://github.com/cline/cline/blob/df56020eed56a6f375e39f04746968d41d0b4df6/apps/vscode/src/core/controller/task/proceedWhileRunningCommand.ts)）：终止整任务（`cancelTask`）、按 ID 撤销排队提示（`cancelQueuedPrompt`）、取消后台命令（`cancelBackgroundCommand`），以及 **`proceedWhileRunningCommand`**——脱离正在前台运行的终端命令，将已有部分输出返还给当前 Agent turn 继续推进，同时命令继续留在用户终端运行并将后续输出重定向至日志文件。

### 2.7 LLM Provider API 硬约束与提示缓存语义 [API]

#### Anthropic Messages API
- **`tool_use` / `tool_result` 强配对与块顺序不变量**（[Handle tool calls](https://platform.claude.com/docs/en/agents-and-tools/tool-use/handle-tool-calls.md)）：
  1. 若 `assistant` 消息包含 `tool_use` 块，紧跟其后的 `user` 消息**必须**为每一个 `tool_use.id` 提供对应的 `tool_result` 块（即便工具失败或被取消，此时设 `is_error: true`）；**二者之间不得插入任何其他消息**。
  2. 在该 `user` 消息的 `content` 数组中，**所有 `tool_result` 块必须排在最前面**，任何文本内容（例如用户的中途 steer 消息）**必须放在所有 `tool_result` 之后**。
  3. 支持异步慢工具扩展（`tool_result` 的 `status` 字段，见 [Make tool calls async](https://platform.claude.com/docs/en/agents-and-tools/tool-use/make-tool-calls-async)）：可先为慢工具回复首条状态 `tool_result` 以满足紧邻配对约束，待完成后再在后续消息回传最终结果。
- **流式终止与客户端断流**（[Streaming](https://platform.claude.com/docs/en/build-with-claude/streaming.md)、[Handling stop reasons](https://platform.claude.com/docs/en/build-with-claude/handling-stop-reasons.md)）：
  - `stop_reason` 仅表达服务端结束原因（`end_turn`、`max_tokens`、`stop_sequence`、`tool_use`、`pause_turn`、`refusal`、`model_context_window_exceeded`）。客户端主动中止 HTTP/SSE 流没有专门的 API 取消端点或 `stop_reason`：harness 必须在本地通过 `AbortController` / 断连终止读取，并妥善处置半成品 assistant 消息（例如截断的 `tool_use` 块绝对不可直接送去执行，若保留则需补足错误 `tool_result` 或整条丢弃/截断为纯文本）。
- **提示缓存与中途转向的耦合**（[Prompt caching](https://platform.claude.com/docs/en/build-with-claude/prompt-caching.md)）：
  - 前缀层级固定为 `tools → system → messages`，修改靠前层会使后续缓存全部失效；回看窗口为 20 块（但连续多个 `tool_use` 或连续多个 `tool_result` 各只占 1 个位置，因此并行多工具调用本身不会把缓存挤出窗口）。
  - 5 分钟默认 TTL 从**写/读缓存请求的开始时间**起算（而非响应结束时间）：如果一次长推理流式输出或长工具耗时 4 分钟，后续 steer 请求必须在约 1 分钟内发出才能命中缓存。
  - **Thinking 块与转向文本的微妙差异**：仅追加 `tool_result` 时缓存保持有效；在较新模型（Opus 4.5+、Sonnet 4.6+、Haiku 5.5、所有 Fable 与 Mythos 模型）上，追加非 `tool_result` 的用户转向内容默认保留历史 thinking 块，缓存不失效；但**在更早的模型上，追加非 `tool_result` 用户文本会剥离所有历史 thinking 块并导致缓存失效**。
  - 部分新模型（Opus 4.8+ / 5+、Sonnet 5.5、Haiku 5.5、Fable/Mythos 等）支持在 `messages` 中追加 `{"role": "system"}`（中途系统消息），可在不修改顶层 `system` 的前提下注入运行中指令并保住前缀缓存。

#### OpenAI Responses API
- **`function_call` / `function_call_output` 配对与状态管理**（[Function calling](https://developers.openai.com/api/docs/guides/function-calling.md)、[Conversation state](https://developers.openai.com/api/docs/guides/conversation-state.md)）：
  - 模型输出的每个 `function_call` 携带 `call_id`，后续请求需通过带相同 `call_id` 的 `function_call_output` 回传结果。无论采用无状态完整重放还是 `previous_response_id` / Conversations API 链式状态，悬空的 `function_call` 都会破坏对话契约，因此 Codex 在本地重放路径中强制做 `ensure_call_outputs_present` 兜底修复。
- **流式终止与显式服务端取消**（[Streaming responses](https://developers.openai.com/api/docs/guides/streaming-responses.md)、[Background mode](https://developers.openai.com/api/docs/guides/background.md)）：
  - 文档明确规定：在收到 `response.completed` 之前所有流式文本都应视为临时态（`response.output_text.done` 仅代表单个文本分片完成）；若流迭代器未收到终态事件（`completed` / `failed` / `incomplete`）就结束，调用方须将其视作中断响应并标记半成品为未完成。
  - OpenAI 提供显式服务端取消接口 `POST /v1/responses/{response_id}/cancel`，但**仅适用于 `background: true` 创建的异步响应**（状态转为 `cancelled`）；普通同步/流式请求只能由客户端主动断开 HTTP 连接来终止。
- **提示缓存与追加式转向**（[Prompt caching](https://developers.openai.com/api/docs/guides/prompt-caching.md)）：
  - GPT-5.6+ 最低缓存长度 1,024 tokens，提供 30 分钟（1.25× 写）与 12 小时（2.5× 写）TTL，读低至 0.1× / 0.05×。前缀查找在隐式模式下会自动检查显式断点、隐式断点及最多 20 个历史消息结尾。
  - GPT-6.2+ 将顶层 `instructions` 附加于 `input` 末尾（缓存断点之外），改变每轮临时指令不会使历史前缀缓存失效。
- **[推断] 跨厂商缓存推论**：无论是 Anthropic 还是 OpenAI，**追加式（Append-Only）转向**（保留已有工具调用与结果前缀，将合成取消结果与新用户转向消息追加到末尾）在缓存成本上显著优于回滚或修改历史消息；并且合成结果的文本与 ID 必须稳定可复现，不能在每次重试时随机变化。

---

## 3. 核心架构维度横评

### 3.1 中断与排队模式分类学（Taxonomy）

| 模式 | 典型意图 | 对飞行中 LLM 流 | 对飞行中工具 | 对上下文 / 历史 | 代表实现 |
|---|---|---|---|---|---|
| **Hard Stop / Cancel（硬停止）** | “立刻停下，方向错了” | 立即中止流（`AbortController` / 取消 token） | 发取消信号（可配短宽限期后强杀）；未启动工具补合成错误 | 保留已发生事实 + 合成错误 `tool_result` + 可选中断标记 | Codex `turn/interrupt`、Claude `Esc` / `interrupt()`、Pi `abort()`、OpenHands `interrupt()`、OpenCode `stopTree` |
| **Soft Steer（软转向）** | “顺便补充/纠偏，别重来” | 不打断当前采样（或等步骤完成） | 默认不杀普通运行中工具；在批次结束或下一工具前注入 | Append-Only：在 `tool_result` 之后追加新 `user` 消息，**保留缓存前缀** | Codex `turn/steer`、Claude `Enter`、Pi `steer()`、OpenClaw `mode: "steer"`、OpenCode `delivery: "steer"` |
| **Wait-Detach / Background（脱离等待）** | “别等这个慢命令了，先听我说” | 不终止会话 | 结束工具等待并返还部分/中断提示，**后台进程或子 Agent 继续运行** | 以合成/部分 `tool_result` 闭合等待，同 turn 注入新消息 | Claude Code `Ctrl+Enter` / `backgroundTasks()`、OpenClaw steer 打断 wait 工具、Cline `proceedWhileRunningCommand` |
| **Follow-up Queue（后续排队）** | “做完当前任务后再做这件事” | 不打断 | 不打断 | 当前 turn 完全结束后，按 FIFO 逐条开启新 turn | Codex `Tab`、Pi `followUp()`、OpenClaw `followup`、OpenCode `delivery: "queue"`、LangGraph `enqueue` |
| **Collect / Debounce（防抖合批）** | 用户连续连发 3 条短消息 | 不打断 | 不打断 | 静默窗（如 500ms）后将兼容消息合并为单个结构化 turn | OpenClaw `collect` + `debounceMs`、Codex 经 OpenClaw 批量 `turn/steer` |
| **Rollback / Rewind（回滚）** | “撤销刚才这一轮，重来” | 中止 | 中止并丢弃进度（文件可选 checkpoint 回滚） | 抹除本轮输入与中间状态，从上个检查点重跑（**可能失配缓存**） | LangGraph `rollback`、Claude Code `Esc Esc` / `rewind_files()`、OpenCode `revert.ts` |

### 3.2 注入时机与粒度（Injection Granularity）

一个典型的 Agent Turn 在执行期间存在四个打断/注入切入点，其延迟、副作用风险与协议复杂度呈阶梯式上升：

```mermaid
flowchart LR
    A["用户/通道到达新消息"] --> B{"意图分类"}
    B -- "Hard Stop" --> C["切入点 1：Mid-LLM-Stream Abort<br/>断流 + 处置半成品输出"]
    B -- "Hard Stop / Send Now" --> D["切入点 4：Mid-Tool-Execution Kill / Detach<br/>协作取消 -> 宽限期强杀 或 脱离转后台"]
    B -- "Soft Steer" --> E["切入点 2：After-LLM-Step / Before-Tool-Batch<br/>已缓冲工具派发前跳过 或 并行降级为串行"]
    B -- "Soft Steer" --> F["切入点 3：Between-Tool-Calls / After-Tool-Batch<br/>补全合成 tool_result -> 末尾追加 steer -> 下次采样"]
    B -- "Follow-up / Collect" --> G["Turn 结束空闲边界<br/>防抖合批后开启新 Turn"]
```

| 切入点 | 响应延迟 | 副作用风险 | 协议/历史处理难度 | 典型采用 |
|---|---|---|---|---|
| **1. Mid-LLM-Stream Abort**（推理/输出流中途断流） | 极低（毫秒级） | 无本地工具副作用 | 中：需丢弃或清理截断的 `tool_use` 块；未完成流无服务端 `stop_reason` | Codex `turn/interrupt`、Claude `Esc`/`interrupt()`、Pi `abort()`、OpenHands `interrupt()` |
| **2. After-LLM-Step / Before-Tool-Batch**（拿到完整响应、派发工具前） | 低 | 无（工具尚未启动） | 中：所有未派发工具须补合成 `tool_result` 才能继续对话 | Codex `AfterCompleteResponse` 派发前检查、OpenClaw 并行启动前降级为串行 |
| **3. Between-Tool-Calls / After-Tool-Batch**（串行工具间或整批工具后） | 中（受当前单个工具或整批最慢工具耗时限制） | 低（运行中工具自然完成，状态一致） | 低：已跑工具给真实结果，跳过工具给合成错误，紧接着追加 steer | **Pi（现行：整批后）**、**Codex（采样循环顶）**、**Claude Code（工具批次后）**、**OpenClaw（串行间 + 整批后）** |
| **4. Mid-Tool-Execution Kill / Detach**（运行中工具强停或脱离） | 极低 | **高**（Kill 可能导致半写文件、孤儿进程、外部 API 已生效但本地未知）；**低**（Detach 仅断开等待） | 高：需协作取消令牌 + 超时强杀 + 进程组清理 + 合成错误结果 | OpenCode `COOPERATIVE_STOP` + `Fiber.interruptAll`、Codex 100ms 宽限强杀、OpenClaw **Send now**、Cline `proceedWhileRunningCommand` |

### 3.3 工具执行、兄弟工具与子 Agent 级联语义

1. **并行工具与软转向的工程张力**：
   - 在串行工具年代，“跑完当前工具 → 检查 steer → 跳过剩余工具”非常自然。但当模型一次发出 4 个并行工具调用时，所有工具几乎同时启动，“工具间跳过”变得极难定义，且容易出现半个计划已落地、半个被跳过的混乱状态。
   - **社区出现两种成熟解法**：
     - **简洁派（Pi 现行、Claude Code、Codex）**：软转向等待当前工具批次全部完成再注入；如果用户真的等不及，提供显式的升级动作（`Esc` 硬打断、`Ctrl+Enter` 后台化）。
     - **自适应派（OpenClaw）**：若并行批次**尚未启动**时已有 steer 等待，主动降级为串行（只跑第一个，跳过尾部并补合成 `"Skipped to process an incoming message."`）；已启动则不跳过。
2. **兄弟工具失败/拒绝的联动取消**：
   - 当并行工具中某个工具被用户拒绝审批或取消提问时，OpenCode（`runner/step.ts`）通过 `Effect.raceAll` 立刻中止同批其余兄弟工具，避免步骤被长耗时兄弟工具拖住，并统一对未结算工具写入 `TOOLS_INTERRUPTED`。
3. **两阶段取消（优雅宽限 + 强制撕裂）**：
   - 相比直接 kill，主流工程均采用“先通知协作取消 → 等待短宽限期让工具刷新日志/写回结果 → 超时再强杀”：Codex 设为 `GRACEFULL_INTERRUPTION_TIMEOUT_MS = 100ms`；OpenCode 对用户停止先触发工具 `cancel` 并等待 `COOPERATIVE_STOP`，对进程关闭则直接强杀；OpenHands 先置跨线程 `CancellationToken` 再取消 `asyncio.Task`。
4. **子 Agent 级联传播与防晚到唤醒**：
   - 仅中断父会话会导致后台子 Agent 继续消耗 token、改写文件，甚至完成后发回通知重新唤醒已取消的父会话。
   - OpenCode 的 `SessionStopTree.stopTree` 给出了完整范式：先标 `markStopping` 屏蔽晚到汇报 → 取消排队 inbox → 安静取消后台 job → 中断本层 → 递归停止全部子会话并循环复查是否新生成子会话。
   - Codex 的 `SamplingInterrupt` 则展示了另一条路径：对受控子 Agent 取消其工具与审批等待，但允许它保留已采样内容或产出收尾摘要，减少父 Agent 信息损失。
   - Claude Code 在交互层面提供独立的全局止损热键（`Ctrl+X Ctrl+K`），允许用户专门清理后台子 Agent 而不必杀死主会话。

### 3.4 会话历史、协议不变量与状态机竞态

在持久化对话式 Daemon 中，最容易在生产环境触发 `400 Bad Request` 或消息丢失的不是正常路径，而是**中断与并发竞态的边缘状态**：

1. **四条不可违背的历史不变量**：
   - **配对完整**：凡是写入历史的 `tool_use` / `function_call`，必须在下一次发送给模型前拥有对应的 `tool_result` / `function_call_output`（即使是因为 abort、steer 跳过、max_tokens 截断或进程崩溃恢复所致）。
   - **Anthropic 块序刚性**：同一条 `user` 消息内，所有 `tool_result` 块必须排在 `content` 数组头部，转向文本排在尾部；且 `assistant(tool_use)` 与 `user(tool_result)` 之间不可插队任何其他消息。
   - **半成品流隔离**：未收到合法终态事件或因 `max_tokens` 截断的 `tool_use` 参数 JSON 绝不可交给工具执行器（Pi 的 `failToolCallsFromTruncatedMessage` 与 OpenAI 文档均明确要求）。注：协议层面 Anthropic 以 `message_stop` 标示流结束、OpenAI Responses 以 `response.completed` 标示完整终态，但不同 SDK 适配器的终态判定略有差异——锁定版本 `rig-core 0.47.1` 中，Anthropic 适配器以携带 stop reason 的 `message_delta` 判定结束、OpenAI Chat 允许已有 finish reason 且缺 `[DONE]` 的结束、Responses 将 `response.incomplete` 视为真实终态 [Metheus]。
   - **合成输出确定性**：若历史修复是在构建请求时动态投影而非落盘，合成结果的 ID 与内容必须确定性派生（如 Codex 的 `SYNTHETIC_OUTPUT_ID_NAMESPACE`），否则每次重发都会破坏提示缓存。
2. **三类高频状态机竞态与一手解法**：
   - **“转向打空 / 漂移到下一轮”竞态**：客户端发 steer 时原 turn 恰好刚结束。解法：Codex 要求 `turn/steer` 带 `expectedTurnId`，服务端在 `active_turn` 锁内校验并报错返回当前 `actual_turn_id`，且在 `on_task_finished` 持同一把锁做“收尾还是被新 steer 续命”的原子裁决。
   - **“中断后哪些排队消息还会跑”盲区**：客户端发 `interrupt()` 时不知道已提交的消息是已被取消还是仍在队列里。解法：Claude Agent SDK 的 `interrupt_receipt_v1` 返回 `SDKControlInterruptResponse { still_queued, cancelled }`，显式对账消息 UUID。
   - **“清理窗口期间新消息到达”竞态**：旧执行正在跑异步清理（finalizers / settled hook），此时新消息入队容易丢失唤醒或启动双写。解法：OpenCode `SessionRunCoordinator` 区分 `draining` / `stopping` / `settled`，旧中断只清零清理前的旧门铃，清理期间到达的新唤醒保留并在 `settle()` 时无缝拉起后继执行。

### 3.5 UX、多渠道排队与权限语义

#### 交互式终端/客户端键位对比

| 产品 | 运行中 `Enter` | 运行中排队（Follow-up） | 立即升级 / 后台化 | 硬中断 | 取回编辑排队消息 |
|---|---|---|---|---|---|
| **Codex TUI** | **Steer**（`turn/steer`） | `Tab`（`composer.queue`） | — | `Esc` / `Ctrl+C` | `Shift+Left` / `Alt+Up` |
| **Claude Code** | **Queue / 同 turn Steer**（工具后注入） | 同 `Enter`（命令等 turn 结束） | `Ctrl+Enter` / `Ctrl+X Ctrl+S`（可后台化则转后台，否则中断） | `Esc`（中断但保留并发出队列） | `Up`（首行） |
| **Pi** | **Steer**（整批工具后注入） | `Alt+Enter`（Win/WSL `Ctrl+Q`） | — | `Escape`（`app.interrupt`） | `Alt+Up`（Win/WSL `Alt+Q`） |
| **OpenCode TUI** | **Steer**（空 `Enter` 将队首 `queue` 提为 `steer`） | 显式 `queue` 投递 | — | 中断当前执行 | 支持编辑/取消 inbox 项 |

#### 对话式聊天通道（IM / 多端 Daemon）的特殊需求

与单人本地 TUI 不同，接入 IM（Telegram、Slack、Discord、WebChat 等）的对话式 Agent Daemon 面临三类额外约束：
1. **无快捷键，只能靠默认策略 + 防抖 + 指令逃逸**：IM 用户无法按 `Tab` 或 `Ctrl+Enter`，且习惯“把一句话拆成 3 条短消息连发”。OpenClaw 的实践表明：需要可按通道覆盖的默认模式（如普通通道 `steer`、Slack DM `followup`）、内置防抖静默窗（默认 `500ms`）、支持 `/followup` / `/steer` / `/queue` 逃逸指令，以及对队列溢出提供 `summarize`（保全文合批）而非静默丢消息。
2. **明确的视觉与投递状态反馈**：消息“服务端已收到并持久化”≠“Agent 已读到并开始处理”。Claude Code 将未消费消息置灰；OpenClaw 在 Control UI 区分 *Waiting for the current step to finish* 与 *The agent will see this before its next reply* 并提供 **Send now**；OpenHands SDK 甚至通过 `turn_pickup` 信号向宿主机通告消息真正被拾取的时刻。
3. **多参与者与多端权限边界**：群聊或共享会话中，用户 B 在用户 A 发起的 turn 运行期间发消息，若无隔离地执行 steer，可能借用用户 A 的已授权上下文/工具权限（OpenClaw 文档将其明确列为安全边界，并在 Discord 群组频道默认对不同认证用户强制拆分为独立 `followup`）。

---

## 4. 对对话式 Agent Daemon（如 Metheus）的架构启示 [推断 / 建议]

以下并非既定决策，而是从一手先例中提炼的六条核心设计原则，供后续 ADR 与原型验证参考：

1. **显式建立四层控制原语，由单会话协调器（Session Coordinator）统一串行裁决**：
   - 将输入提交拆分为 `steer`（默认软转向）、`followup`（后续独立 turn，IM 通道可配 `collect` 防抖合批）、`interrupt`（硬停止当前 turn，保留会话）与 `detach/background`（脱离耗时等待但保留后台作业）。
   - 参考 Codex `active_turn` 锁 + `expected_turn_id` 与 OpenCode `SessionRunCoordinator` 门铃模式，确保“turn 正常收尾”与“新 steer 到达”、“清理窗口”与“后继唤醒”均无竞态；硬中断应返回类似 Claude `SDKControlInterruptResponse` 的回执，告知调用方哪些排队消息仍在待处理队列中。
2. **默认将软转向的注入点设在“工具批次完成后、下一次 LLM 请求前”，但对“等待型工具”提供即刻脱离**：
   - 优先沿用 Pi（现行）/ Codex / Claude Code 的简洁一致性模型：软转向不强杀正在修改状态的普通工具，避免半写副作用与并行批次撕裂。
   - 若未来希望进一步降低多工具延迟，可借鉴 OpenClaw 的“启动前若已有 steer，将并行批次降级为串行”策略，并对等待后台命令/子 Agent 的阻塞工具单独支持“打断等待、后台续跑”。
3. **在发送模型请求前设立确定性的历史规范化护栏（History Normalizer）**：
   - 无论因硬中止、审批拒绝、跳过工具、输出截断还是进程崩溃恢复，在构造 provider 请求前统一校验并修复 `tool_use`/`tool_result`（以及 `function_call`/`function_call_output`）配对。
   - 面向 Anthropic 时，强制保证同条 `user` 消息中所有 `tool_result` 置于 `content` 数组首位、转向文本置于其后；面向双厂商缓存时，参考 Codex 为合成输出使用确定性 ID 与稳定文案。
4. **以 Append-Only 转向作为默认路径以保住 Prompt Cache，把 Rollback 留作显式动作**：
   - 中途纠偏优先通过追加合成结果 + 新 `user` 消息实现，避免修改或删除前序历史触发全量缓存重建。
   - **[待测]** 在带 extended thinking 的旧款 Claude 模型上，评测“将 steer 附加在 `tool_result` 后”对缓存命中率与 thinking 剥离的实际开销；并关注 5 分钟缓存 TTL 在长工具执行期间的过期风险。
5. **面向多通道接入设计有界队列、防抖合批与持久入站兼容**：
   - 借鉴 OpenClaw：`debounceMs`（如 500ms）折叠连续短消息，`cap` + `drop: "summarize"` 在洪峰时合并而不丢用户正文；若某通道依赖逐条消息的入站确认/回执，禁止跨消息 `collect` 破坏确认语义。
6. **落实停止树（Stop Tree）与转向权限隔离**：
   - 硬停止父会话时，参考 OpenCode `SessionStopTree` 先置停止标志、取消待处理队列与子作业、递归停止子 Agent，防止孤儿后台任务消耗额度或晚到汇报误唤醒已停止会话。
   - 若会话支持多用户或多端协作，默认**禁止不同身份的用户通过 steer 复用当前活跃 turn 的高权限上下文**（参考 OpenClaw 在群聊中的隔离策略），而是路由为以其自身权限执行的新 `followup` turn。

---

## 5. 不确定性与未核实项

1. **Claude Code 闭源内核细节**：本文关于 Claude Code 的结论全部来自官方公开文档与 Agent SDK 类型定义，无法核实其 CLI 闭源内部在 `aborted_tools` 时合成 `tool_result` 的精确格式、并发工具取消的宽限时长与内部重试逻辑。
2. **OpenAI 同步流式断连的服务端行为**：OpenAI 官方文档明确了 `background: true` 响应的 `POST /v1/responses/{response_id}/cancel` 端点，但未公开说明普通同步/流式请求在客户端断开 TCP/HTTP 连接后，服务端多久停止推理及截断输出的精确计费规则。
3. **LangSmith Agent Server 闭源后端实现**：`MultitaskStrategy` 枚举来自开源 `langgraph_sdk`，文档亦明确其仅在闭源 LangSmith Agent Server 可用；服务端在 `interrupt` 模式下是否对底层模型/工具发出协作取消以及如何处理未完成工具调用，无法通过公开源码核实。
4. **Cline 内部队列消费循环**：本次仅核实了 Cline VS Code 控制器的任务控制 RPC 接口（`cancelTask`、`cancelQueuedPrompt`、`proceedWhileRunningCommand`），未深入阅读其内部完整消息循环与工具中断清理源码。
5. **实测指标缺失**：不同注入策略（整批完成 vs 并行降级 vs 硬打断）在真实对话中的端到端延迟、用户误触发率，以及各模型在转向注入后的 `cache_read_input_tokens` 命中率变化，均需在目标工作负载下实测验证。

---

## 6. Metheus 现状源码证据索引（基线 `cb941fa6` / Rig 0.47.1）[Metheus]

本节记录对本仓库（`crates/agent`、`crates/daemon-core`、`apps/agent-daemon`、`apps/metheus`）与 `Cargo.lock` 锁定版本 **Rig 0.47.1**（`rig-ecs`、`rig-harness`、`rig-basics`、`rig-core`）的静态源码核验事实，作为决策依据留档。

### 6.1 关键源码事实（F1–F5 与运行时边界）

| 编号 | 核实事实 | 影响范围 |
|---|---|---|
| **F1** | 在途纯文本模型请求不被取消；当旧请求返回纯文本终稿且 inbox 已有新消息时，Rig `commit_reply`（以及同帧的 `inbox::carry_on_accepted`）会先将旧终稿写入内部 `Conversation` 再继续同一 Turn。Metheus 仅提交带工具调用的 **Interim Reply**，导致**用户看不到该终稿，模型却以为自己说过** [Metheus]。 | 纯思考替换、未展示终稿投影、无关汇报暂存 |
| **F2** | Rig 的 `DeliveryMode::Queue` 走同一条 `carry_on` 路径（继续**同一 Turn**，且会被后续 `Steer` 插队），既不提供独立 Turn 也不提供跨设备权限隔离，还会打破 `TurnDelivery` 的消息 ID 单调递增断言并吞掉前序终稿 [Metheus]。 | **Card Response** 与跨设备调度不得使用裸 Rig `Queue` |
| **F3** | `TurnDelivery.source` 仅绑定请求历史中最后一个仍存在的 delivered entry（甚至可能是 `CardResponse` 或 `Continuation`）：不仅导致连发多条消息时 `stop_work`/`redirect_work`/`scheduled_tasks`/`duties`/`user_memory` 的原文证据丢失前序消息 [Metheus]，自动审批 reviewer（[`store/approvals.rs`](../../../crates/daemon-core/src/store/approvals.rs)）也仅读单条来源，用户补一句简短约束时存在审批弹窗增多的风险 [推断 / 待测]。同时 `daemon-core/src/approvals.rs` 中 `Allow Without Asking` 优先级高于 `request_authorization` [Metheus]。 | 批次用户原文溯源与审批决策优先级 |
| **F4** | `redirect_work` 的 `mask_superseded` 修改的是 `ModelRequest.history` 中的 `UserContent::ToolResult`，将纠偏前所有非协调工具结果统一替换为 `"Result superseded"`，包括已成功执行的写操作；且 `UserContent::ToolResult` 已将结构化结果压缩为 `is_error: bool`，仅靠遍历 `Entry` 无法可靠恢复三态执行证据 [Metheus]。 | Subagent 纠偏与结构化结算证据记录 |
| **F5** | 若对 `Steer` 消息挂 `HoldOf`，它仍被 Rig 视为“在路上”（`inboxes.coming`），`end_turns` 会永久等待而无法结算 Turn [Metheus]。 | 无关 **Subagent Report** 暂存必须留在 Inbox 外或转为 `Inform` |

补充核实的三条关键运行时边界 [Metheus]：
1. **双层 Steer 守卫与同帧竞态**：`rig-ecs` 对用户 `Steer` 既有 `GateSystems::Fallback` 的 `skip_steered`，也有 `Stage::Start` 中 `start()` 对 `inboxes.user_steering(agent)` 的第二层检查；但 `user_steering()` 仅匹配 `AuthorKind::User`，因此父 Bot 发给 Subagent 的 `Correction`（`Author::agent`）仅靠自定义 Gate 无法防住同帧接纳竞态。同时 `skip_steered` 不区分 `Footprint`（`Touches::Independent` 在冲突检测中按 `Reads(Anything)` 处理）。
2. **`ModelRequest.history` 消费时机与可观测边界**：`rig-ecs/src/turn.rs` 在插入 `Started` 之前已执行 `model.history.take()`，因此必须在 `Stage::Start` 之前冻结本次请求包含的持久消息 ID；此外 `Started` 仅证明 daemon 已启动本地模型调用，不能证明远端 Provider 已收到 HTTP 请求或模型已理解内容。
3. **`Interim Reply` 持久化边界**：`commit_interim_replies` 执行时 Assistant 回复已被 Rig 写入内部历史，直接跳过持久化会破坏 `LiveSources` 与 `empty-final-after-interim`。

### 6.2 权威决策与规范入口

本文不再重复维护最终产品规范、协议定义或交付顺序。请直接查阅：
- 架构取舍与拒绝方案：[ADR 0043](../adr/0043-detach-and-steer-mid-turn-messages.md)（同时修订 [ADR 0032](../adr/0032-native-questions-and-a2ui-bot-cards.md) 与 [ADR 0040](../adr/0040-send-bot-messages-whole.md)）。
- Phase 1 唯一权威规范、Protocol 19 `ChatWait` 契约、21 票 Delivery Order、L1 验收门槛与既有 Issue 处置：[docs/specs/bot-steer-interruption.md](../../specs/bot-steer-interruption.md)。
