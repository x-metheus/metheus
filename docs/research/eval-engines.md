# 用本地 Bot 比较评测引擎

[Which local evaluation engines can exercise a real Metheus Bot?](https://github.com/x-metheus/metheus/issues/456) · 2026-12-14

按源码和官方文档，Promptfoo 与 Inspect AI 都提供了能调用本地 Agent Daemon 的扩展接口。若依赖已备齐，Bot 使用[本地脚本模型](https://github.com/x-metheus/metheus/blob/1d0f0c891c3107859eaa0f05b90193a8e1317980/tools/memory-eval/evaluate.py#L232-L247)，用户分支和评分只跑代码，场景可离线执行。脚本模型能验证交互和副作用，无法据此推断真实模型表现。先前的本地实验（未发布的 `docs/research/promptfoo.md`）用 Promptfoo 0.128.0 包装现有 `memory-eval`，`small-text` 两次各跑完 20 轮。本文未复现该实验，也未实跑以下场景或验证断网行为。

## 同一场景，分开核对交互与结果

以[每日查包裹测试](https://github.com/x-metheus/metheus/blob/1d0f0c891c3107859eaa0f05b90193a8e1317980/apps/agent-daemon/tests/conversation/scheduled_tasks.rs#L1302-L1327)为原型，刻意省略时间。该示例假设场景作者规定必须先确认执行时间，仍待产品评审。每例创建空 Bot，[发消息](https://github.com/x-metheus/metheus/blob/1d0f0c891c3107859eaa0f05b90193a8e1317980/apps/agent-daemon/src/api.rs#L137-L149)说“每天帮我查包裹”。若 Bot 追问时间，用户答“纽约时间中午十二点”。若它直接声称已创建，用户要求改到该时间，再按首轮快照判断是否擅自选时或虚报成功。两轮后停止。

按 `turnId` 记录 SSE 顺序和卡片，跳过中途提交再选分支。[同一轮的最终 `committed` 可能只有问题卡，正文为空](https://github.com/x-metheus/metheus/blob/1d0f0c891c3107859eaa0f05b90193a8e1317980/apps/agent-daemon/tests/conversation/activity_status.rs#L320-L341)。每轮后另查 [`GET /bots/{bot}/scheduled-tasks`](https://github.com/x-metheus/metheus/blob/1d0f0c891c3107859eaa0f05b90193a8e1317980/apps/agent-daemon/src/api/scheduled_tasks.rs#L15-L42)，保存[计划快照](https://github.com/x-metheus/metheus/blob/1d0f0c891c3107859eaa0f05b90193a8e1317980/apps/metheus/src/lib/generated/daemonApi.ts#L576-L608)。即使回复说“已安排”，也要核对最终恰有一项已启用的查件计划，时区为 `America/New_York`，每天 `12:00:00` 执行。断流或查询失败单列为执行错误。

例如，首轮未经确认就创建早八点的计划，第二轮正确改到中午，交互检查失败，最终状态检查通过。若第二轮新建一项却保留了旧项，状态检查也失败。保留每轮任务 ID 和时间，才能区分这两种情况。这里检查的是计划写入，实际到点执行和通知送达需要另设用例。

## Promptfoo 0.128.0

[MIT，Node.js 版本范围为 `^22.22.2 || ^24.15.0 || >=26`](https://github.com/promptfoo/promptfoo/blob/0.128.0/package.json#L6-L55)。内置[模拟用户](https://github.com/promptfoo/promptfoo/blob/0.128.0/src/providers/promptfoo.ts#L375-L410)会发送指令和对话历史，禁用远程生成后会报错。离线时可把整例放入一次 [Python provider](https://github.com/promptfoo/promptfoo/blob/0.128.0/site/docs/providers/python.md#L247-L273) 调用，自写两轮分支。用 `output` 返回结果，`metadata` 带事件和快照，`error` 报执行错误。[Python 断言](https://github.com/promptfoo/promptfoo/blob/0.128.0/site/docs/configuration/expected-outputs/python.md#L95-L103)可读元数据分别打分。

用 [`--no-cache --no-write --no-share -o result.json`](https://github.com/promptfoo/promptfoo/blob/0.128.0/site/docs/usage/command-line.md#L126-L140) 导出，离线方案还要[禁用远程生成](https://github.com/promptfoo/promptfoo/blob/0.128.0/site/docs/providers/simulated-user.md#remote-generation)，关闭[遥测和更新检查](https://github.com/promptfoo/promptfoo/blob/0.128.0/site/docs/configuration/telemetry.md#L33-L47)。[Echo](https://github.com/promptfoo/promptfoo/blob/0.128.0/site/docs/providers/echo.md) 可对旧输出重跑断言。要复核计划，需自行把快照一起转成输入，单喂回复会丢失证据。

整例作为一次调用时，引擎看到的是整例耗时和成败。定位哪一轮卡住，需要适配器另记分轮耗时。[默认五分钟超时后会重启 Python 工作进程](https://github.com/promptfoo/promptfoo/blob/0.128.0/site/docs/providers/python.md#L527-L544)，不能假定它启动的 daemon 已随之退出。

## Inspect AI 0.3.297

[MIT，Python ≥3.11](https://github.com/UKGovernmentBEIS/inspect_ai/blob/0.3.297/pyproject.toml#L166-L167)。用 [`--model none`](https://github.com/UKGovernmentBEIS/inspect_ai/blob/0.3.297/docs/models.qmd#L35-L50) 关闭默认模型选择。在[自定义 solver](https://github.com/UKGovernmentBEIS/inspect_ai/blob/0.3.297/docs/solvers.qmd#L89-L99) 内直接调用 daemon 并选分支，把 SSE 摘要写入 [`transcript().info()`](https://github.com/UKGovernmentBEIS/inspect_ai/blob/0.3.297/src/inspect_ai/log/_transcript.py#L670-L677)，将分支和快照存入 `state.store`，供[自定义 scorer](https://github.com/UKGovernmentBEIS/inspect_ai/blob/0.3.297/docs/custom-scorers.qmd#L8-L15) 读取。

[默认日志在 `./logs`](https://github.com/UKGovernmentBEIS/inspect_ai/blob/0.3.297/docs/eval-logs.qmd#L8)，可用 [`inspect log dump`](https://github.com/UKGovernmentBEIS/inspect_ai/blob/0.3.297/docs/eval-logs.qmd#L827-L836) 导出 JSON。[`inspect score`](https://github.com/UKGovernmentBEIS/inspect_ai/blob/0.3.297/docs/scoring-workflow.qmd#L17-L37) 能从旧日志[恢复 `store`](https://github.com/UKGovernmentBEIS/inspect_ai/blob/0.3.297/src/inspect_ai/_eval/score.py#L645-L656) 换规则重评。它可能加载日志指定的代码或模型端点，仅处理可信日志。

Inspect 提供[样本时限和任务结束清理回调](https://github.com/UKGovernmentBEIS/inspect_ai/blob/0.3.297/docs/tasks.qmd#L49-L59)。一个任务跑多例时，清理回调的粒度比单例粗。若共用进程，每例仍须隔离 Bot 和模型脚本的进度，否则前例残留可能改变下例分支。

## 其他工具能补什么

- [DeepEval](https://github.com/confident-ai/deepeval/blob/3c4c77eb4f368eb09d3128e54d494625622842d7/pyproject.toml#L6-L19)（Python，Apache-2.0）的[模拟图](https://github.com/confident-ai/deepeval/blob/3c4c77eb4f368eb09d3128e54d494625622842d7/docs/content/docs/conversation-simulator-simulation-graph.mdx#L43-L52)能描述复杂分支，但用模型判断走哪条边。离线需另配本地模型。
- [Braintrust Python SDK](https://github.com/braintrustdata/braintrust-sdk-python/blob/dc5be6b8e58fcf52e0907af1864ed7658ebdf9e4/LICENSE)（Apache-2.0）用 [`no_send_logs=True`](https://github.com/braintrustdata/braintrust-sdk-python/blob/dc5be6b8e58fcf52e0907af1864ed7658ebdf9e4/py/src/braintrust/framework.py#L930-L931) 在本地汇总，不创建平台实验。分支和状态读取仍由任务实现。
- Langfuse 便于对比实验和追踪，但[本地数据集也会向配置的实例发送实验数据](https://github.com/langfuse/langfuse-docs/blob/b8c9740feddbbe8e9d45d1aec135bb21cef7867a/content/docs/evaluation/experiments/experiments-via-sdk.mdx#L152)。[自托管示例](https://github.com/langfuse/langfuse/blob/e60ee76683f483b2e0bc93f4d3f0787299ec727e/docker-compose.yml#L13-L22)还需维护 PostgreSQL、ClickHouse、Redis 和 MinIO。[主体为 MIT，企业目录另授权](https://github.com/langfuse/langfuse/blob/e60ee76683f483b2e0bc93f4d3f0787299ec727e/LICENSE#L3-L7)。

## 复跑边界

重评只能回答旧证据按新规则是否通过。验证新构建仍须固定夹具、版本和用户策略，重建环境再跑。各方案都要维护 daemon 的启动、超时回收和协议适配，导出前需删去凭据和敏感对话。选型取决于分支复杂度、重评频率和托管成本。
