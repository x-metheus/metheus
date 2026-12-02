# Metheus 插件机制架构调研（Client 与 Daemon）

> **历史设计提案。** 本文的插件目录与凭据设计沿用旧版 [ADR 0019](../agents/adr/0019-use-one-root-per-daemon-instance.md)，包括 `<instance-root>/data/` 和 `master.key`。后续插件设计须以 [ADR 0021](../agents/adr/0021-simplify-daemon-home-and-startup.md) 和 [Daemon Home 规格](../specs/daemon-directory-layout.md) 为准。

调研日期 2026-12-01。本文面向 Metheus 的 **Agent Daemon**（`apps/agent-daemon`，Rust + Rig 0.47.1）与 **Desktop Client**（`apps/metheus`，Tauri v2 + React/Vite），系统调研**独立于现有 MCP 子系统**的 Metheus 原生插件机制，涵盖 Daemon 端插件、Client 端插件、运行时隔离模型、扩展点映射、跨设备分发及安全信任模型，并给出分阶段落地建议。证据均来自仓库源码、ADR 与规格书、`Cargo.lock` 锁定版本及上游官方文档与规范。

> **范围界定**：本项目现有的 **MCP / Connect Apps**（`apps/agent-daemon/src/mcp/`）用于通过标准 MCP 协议连接外部第三方工具服务，**不在本文所讨论的插件体系范围内**。本文设计的插件机制与 MCP 正交并行：MCP 解决“连接外部服务”，插件体系解决“扩展 Metheus Daemon 与 Client 自身的能力、生命周期与界面”。

## 建议

1. **采用“Daemon 托管为主、Client 渲染为辅”的混合插件架构（Daemon-Hosted Hybrid Plugin Architecture），并明确区分两类插件归属**：
   - **全栈/功能型插件（Daemon-Hosted Plugins）**统一安装在 **Daemon Instance Root**（`<instance-root>/plugins/<id>/`）下；Daemon 负责插件生命周期、凭据密封、工具/Hook/Trigger 调度与私有数据持久化，并通过已配对连接向任意本地或远程客户端（Desktop 及未来 Mobile）下发该插件的声明式 UI 配置与沙箱前端资源。
   - **纯客户端本地插件（Client-Local Plugins）**保存在客户端本地配置目录，用于主题、快捷键、本地视图布局或纯展示增强，不依赖远端 Daemon，也不触碰 Daemon 文件系统。
   - 该划分严格守住 [ADR 0017](../agents/adr/0017-rig-agent-daemon.md)、[ADR 0018](../agents/adr/0018-route-tools-through-agent-daemon.md) 与 [ADR 0019](../agents/adr/0019-use-one-root-per-daemon-instance.md) 的架构不变量。
2. **Daemon 端采用“声明式包 + 进程外 JSON-RPC + Wasm Component Model”三层运行时，明确排除原生动态库（`cdylib`）**：
   - **声明式插件包**（`manifest.json` + Skills/Prompt 模板 + 声明式配置）：零代码执行，适合轻量工作流与领域指令扩展。
   - **进程外 IPC 插件（`metheus-plugin-rpc/v1`，基于 JSON-RPC 2.0 over stdio / UDS / Named Pipe）**：提供进程级崩溃隔离与全语言生态（TypeScript/Bun、Python、Go、Rust），适合有长连接、重 I/O 或依赖本地 SDK 的插件（如 IM Channel 适配器、Webhook 接收器、重型工具、自定义模型网关）。
   - **WebAssembly Component Model（`wasmtime` + WIT + WASI 0.2/0.3）**：提供进程内强能力沙箱与亚毫秒级冷启动，适合高频调用的生命周期 Hook、Prompt 上下文注入、[ADR 0020](../agents/adr/0020-pass-precheck-findings-to-the-bot.md) 无模型 Precheck 与纯数据转换逻辑。
   - **排除 Rust 原生动态库（`libloading` / `abi_stable`）**：受 `#[repr(Rust)]` 非稳定 ABI、同进程崩溃域和零内存隔离限制，无法用于第三方插件。
3. **Client 端采用“声明式贡献点优先 + 沙箱 `iframe`（`metheus-ui/v1` over `postMessage`）”，首期不向第三方开放宿主同 DOM 动态 ESM**：
   - Tauri v2 的 `tauri-plugin-*` 属于**编译期** Rust crate，无法承担用户运行时安装的第三方客户端插件。
   - 关键源码安全事实：[apps/metheus/src-tauri/src/shell.js](../../apps/metheus/src-tauri/src/shell.js#L15-L80) 在主 WebView 的 `window` 上直接暴露了 `window.__METHEUS_SHELL__`（包含 `service.deviceToken()`）与 `__TAURI_INTERNALS__`。若允许第三方 ESM 插件直接在主 DOM 执行，任意插件一行脚本即可窃取配对 Bearer Token 或直接调用 Tauri Commands。
   - 推荐以**声明式 Contribution Points / JSON Schema UI** 覆盖 Settings 表单、Slash Commands、侧边栏入口、结构化卡片与 CSS Token 主题；以**沙箱 `iframe` + JSON-RPC over `postMessage`（`metheus-ui/v1`）**承载富交互自定义面板、消息/Artifact 渲染器与工具结果视图，由 Host 代理全部 Daemon RPC，确保插件帧永远接触不到设备 Token 与原生 IPC。若未来确需支持 Obsidian 风格的宿主内 Trusted ESM 插件，必须先将配对凭据移出前端 `window` 并建立显式“受信任本地插件”开关。
4. **复用统一审批、凭据密封与审计护栏**：插件注册的所有工具与写动作均须进入 Daemon 现有的 [src/approvals.rs](../../apps/agent-daemon/src/approvals.rs) 审批流与工具审计表；插件 Secret 仅由 Daemon 持有 `master.key` 加密落盘，严禁泄漏至 Chat、日志、审批摘要或客户端插件视图。

---

## 一、Metheus 现有架构、扩展能力与约束（仓库一手证据）

### 1.1 技术栈与关键锁定版本

从仓库 `Cargo.lock` 与各应用清单核实，Metheus 当前依赖基线如下：

| 组件 | 路径 | 关键依赖与锁定版本 |
| --- | --- | --- |
| **Agent Daemon** | [apps/agent-daemon/Cargo.toml](../../apps/agent-daemon/Cargo.toml) · [Cargo.lock](../../Cargo.lock) | Rust edition 2024；`rig-core`/`rig-ecs`/`rig-harness`/`rig-basics` `=0.47.1`（基于 `bevy_ecs =0.20.1`）；`axum 0.8.9`；`rusqlite 0.32.1`（bundled）；`tokio 1.54.1`；`reqwest 0.13.5`；`ring`（加密与签名基元） |
| **Desktop Client** | [apps/metheus/package.json](../../apps/metheus/package.json) · [apps/metheus/src-tauri/Cargo.toml](../../apps/metheus/src-tauri/Cargo.toml) | Tauri `=2.12.5`（编译期内置 `deep-link`、`dialog`、`opener`、`single-instance`、`updater`）；React `19.3.1`；Vite `8.3.8`；Tailwind CSS v4；`@tanstack/react-query 5.108.4`；`@base-ui/react` + shadcn/ui；`keyring 3.6.3` |
| **共享实例契约** | [crates/daemon-instance/src/lib.rs](../../crates/daemon-instance/src/lib.rs) | `Root` 解析、`config.toml`（`layout_version = 1`）、`data/daemon.lock`、实例健康证明 `health_proof` |

### 1.2 Metheus 已有扩展点现状与插件体系的定位边界

Metheus 现有模块中已包含若干专项配置或外连能力，梳理其边界有助于明确**原生插件体系真正要填补的空缺**：

| 现有子系统 | 仓库位置与职责 | 与“Metheus 插件机制”的边界与缺口 |
| --- | --- | --- |
| **MCP / Connect Apps**（独立子系统，不在插件范围内） | [src/mcp.rs](../../apps/agent-daemon/src/mcp.rs) · [specs/mcp-and-cross-device-execution.md](../specs/mcp-and-cross-device-execution.md) | 专注通过 MCP 协议连接外部第三方服务。本文设计的插件体系与其完全解耦，不以 MCP 作为插件运行时或 UI 载体；仅共用 Daemon 底层审批与脱敏基础设施。 |
| **自定义模型 Provider** | [src/settings/providers.rs](../../apps/agent-daemon/src/settings/providers.rs) · [specs/provider-settings.md](../specs/provider-settings.md) | 目前仅支持 OpenAI / Anthropic 与 OpenAI-compatible Responses 协议；缺少通过 Daemon 插件扩展非标准模型协议或私有鉴权适配器的入口。 |
| **Scheduled Tasks（定时与后台工作）** | [src/agent/scheduled_tasks.rs](../../apps/agent-daemon/src/agent/scheduled_tasks.rs) · [specs/scheduled-tasks.md](../specs/scheduled-tasks.md) · [ADR 0020](../agents/adr/0020-pass-precheck-findings-to-the-bot.md) | 已基于 Rig `WakeAt` / `SpawnSubagent::task` 驱动定时 Run，并规划了外部事件 Trigger 与无模型 Precheck，但尚无插件化的 Trigger / Precheck 注册与运行接口。 |
| **Paired Desktop Tools（本机工具）** | [apps/agent-daemon/src/desktop_tools.rs](../../apps/agent-daemon/src/desktop_tools.rs) · [apps/metheus/src-tauri/src/desktop_tools.rs](../../apps/metheus/src-tauri/src/desktop_tools.rs) | 能力在 `src-tauri` 编译期固定；Client 侧尚无任何运行时 UI 扩展点（消息/Artifact 渲染器、侧边栏/抽屉面板、Composer 命令、主题等）。 |
| **Daemon 实例目录契约** | [旧版 daemon-instance](https://github.com/x-metheus/metheus/blob/36571c9b82450adfe858de1da0dfc8891e8398f6/crates/daemon-instance/src/lib.rs) · [旧版目录规范](https://github.com/x-metheus/metheus/blob/36571c9b82450adfe858de1da0dfc8891e8398f6/docs/specs/daemon-directory-layout.md) | 单根实例目录 + SQLite 独占锁 + `master.key` 密封凭据已就位，但尚未定义 `plugins/` 包目录及按插件隔离的数据/缓存/日志子树。 |

### 1.3 必须遵守的架构不变量与安全边界

任何插件方案都必须遵守以下来自仓库 ADR 与源码的硬约束（若确需突破，须按 [docs/agents/domain.md](../agents/domain.md) 显式重开对应 ADR）：

1. **Daemon 与 Client 严格分离（[ADR 0017](../agents/adr/0017-rig-agent-daemon.md)）**：Agent 执行、Conversation 持久化、Memory、Scheduled Task 与所有上游凭据全部归属 Agent Daemon。Desktop 客户端可随时关闭或切换，重连后通过 per-Bot SSE（`GET /bots/{bot}/events` + `Last-Event-ID`，[src/api/events.rs](../../apps/agent-daemon/src/api/events.rs)）恢复状态。
2. **工具统一经由 Daemon 路由与审批（[ADR 0018](../agents/adr/0018-route-tools-through-agent-daemon.md)）**：Agent 始终运行在 Daemon 上；跨设备操作通过 Target Device 的已配对通道下发并在目标端本地审批。客户端插件**不得**绕过 Daemon 直接驱动 LLM 或私自持有服务凭据。
3. **每实例单一根目录与单一写入者（[ADR 0019](../agents/adr/0019-use-one-root-per-daemon-instance.md) · [旧版目录规范](https://github.com/x-metheus/metheus/blob/36571c9b82450adfe858de1da0dfc8891e8398f6/docs/specs/daemon-directory-layout.md)）**：所有 Daemon 持久化资产归属 `<instance-root>`，客户端永远不直接修改 Daemon 的 SQLite 或根目录文件；远程配对更不能假设客户端能直接访问 Daemon 文件系统。
4. **Rig 0.47.1 基于 Bevy ECS 的事件与拦截模型（[src/agent.rs](../../apps/agent-daemon/src/agent.rs) · [src/agent/conversation.rs](../../apps/agent-daemon/src/agent/conversation.rs)）**：Daemon 运行在 Bevy ECS `App` 主循环之上，HTTP / SQLite / 外部 I/O 运行在独立的 Tokio `Runtime`（通过 `TokioRuntime` Resource 与 `AsyncComputeTaskPool` + `Wake` 桥接，见 [src/main.rs](../../apps/agent-daemon/src/main.rs#L122-L196)）。因此，**Daemon 插件执行绝不能阻塞 ECS 调度线程**，必须通过 Tokio 异步任务或独立工作线程执行，再经 `Running::answering`、`Decision::decide`、`AgentCommand` 等通道回传 ECS。
5. **Tauri v2 与 Daemon 现有的网络/DOM 安全护栏**：
   - [apps/metheus/src-tauri/tauri.conf.json](../../apps/metheus/src-tauri/tauri.conf.json#L16) 强制实施严格 CSP：`frame-src 'none'`、`object-src 'none'`、`base-uri 'none'`、`form-action 'none'`，`connect-src` 仅在 [src-tauri/src/main.rs](../../apps/metheus/src-tauri/src/main.rs#L394-L398) 运行时动态追加当前已配对的 Daemon Origin。
   - [src-tauri/src/main.rs](../../apps/metheus/src-tauri/src/main.rs#L317-L326) 的 `allows_app_navigation` 禁止主窗口导航到非 `tauri://localhost` / `http(s)://tauri.localhost`（开发态仅限 `http://127.0.0.1:7322`）的外部地址。
   - [src-tauri/src/shell.js](../../apps/metheus/src-tauri/src/shell.js#L15-L80) 将 `window.__METHEUS_SHELL__` 注入主 WebView，其中直接暴露 `service.deviceToken()` 并调用 `__TAURI_INTERNALS__.invoke`。**任何共享主窗口 JS 上下文的第三方代码都将直接获取设备 Bearer Token 与全部 Tauri Commands。**
   - Daemon 的 CORS 中间件（[src/api/pairing.rs](../../apps/agent-daemon/src/api/pairing.rs#L291-L333)）仅放行 Tauri 应用 Origin 与本地开发 Origin，且受保护路由按 `Access::{Conversation, Settings, Device, Operator}` 鉴权，并支持实时撤销（`watch::Sender<()>` 立即中断在途 HTTP 与 SSE 流）。

---

## 二、Daemon 端插件架构（`apps/agent-daemon`，Rust）

### 2.1 运行时与执行模型对比

在 Rust 编写的常驻 Agent Daemon 中承载第三方原生插件，业界主流有五类执行模型。下表基于一手官方文档与规范进行横向对比：

| 模型 | 代表方案与一手来源 | 隔离与安全性 | 跨平台与异步 I/O 体验 | 语言生态与开发门槛 | 维护成本与关键限制 |
| --- | --- | --- | --- | --- | --- |
| **1. 声明式扩展包（Declarative Bundle）** | [Claude Code Plugins](https://code.claude.com/docs/en/plugins)（`plugin.json` + `skills/SKILL.md` + 声明式命令/配置）；[Zed Extensions](https://zed.dev/docs/extensions/developing-extensions)（`extension.toml`） | 极高（无任意代码执行）；主要风险为 Prompt Injection | 极佳，纯文本/JSON 零平台差异 | 极低（Markdown + JSON） | 无法表达有状态逻辑、实时拦截或网络交互，需与代码运行时配合 |
| **2. 进程外 IPC（JSON-RPC 2.0 over stdio / UDS / Named Pipe）** | [JSON-RPC 2.0 Specification](https://www.jsonrpc.org/specification)；[VS Code Extension Host](https://code.visualstudio.com/api/advanced-topics/extension-host)；LSP 进程架构 | **进程级崩溃隔离**（插件 panic/OOM 不影响 Daemon），但**默认无 OS 沙箱**（与 Daemon 同 OS 账户运行，须配合环境变量清洗与显式开关） | 全平台通用；天然适配 Tokio 异步 I/O、WebSocket/IM 长连接、本地 CLI 包装与原生依赖库 | **任意语言**（TypeScript/Bun、Python、Go、Rust），复用生态极强 | 需维护子进程监督器（拉起、心跳、指数退避重启、孤儿进程清理如 Unix process group / Windows Job Object）；若插件非单二进制则依赖宿主机运行时；高频同步 Hook 有 IPC 序列化开销 |
| **3. WebAssembly Component Model（`wasmtime` + WIT / `extism`）** | [Wasmtime Docs](https://docs.wasmtime.dev/)；[Bytecode Alliance Component Model & WIT](https://component-model.bytecodealliance.org/)；[WASI](https://wasi.dev/)；[Extism Rust SDK](https://github.com/extism/extism)；[Zed `wasm32-wasip2`](https://zed.dev/docs/extensions/developing-extensions) | **最强进程内沙箱**：默认零能力（deny-by-default），按 Capability 注入 Host 接口；支持线性内存上限、**Fuel**（确定性指令预算）与 **Epoch**（低开销墙钟抢占，约 ~10% 开销）打断死循环 | 一次编译跨 Linux/macOS/Windows 运行；支持 `wasmtime` 异步执行与协作式 `async yield`。**关键边界**：Fuel/Epoch 仅中断 CPU 循环，无法打断阻塞在宿主 I/O Poll 上的调用（须由宿主 Future 超时控制）；原生 `async func`/`stream<T>` 依赖 WASI 0.3 生态成熟 | Rust / Go(TinyGo) / JS(ComponentizeJS) / Python(componentize-py) 均可；非 Rust 产物体积偏大（数 MB~十余 MB）且调试不如原生成熟 | 宿主需长期维护版本化 `.wit` 契约与 `bindgen!` 绑定；`wasmtime` + Cranelift 会增加 Daemon 二进制体积与编译耗时；`extism` 接入更轻但以扁平 JSON/bytes 为主，复杂资源句柄弱于 Component Model |
| **4. 嵌入式脚本引擎（QuickJS / Lua / V8）** | [`rquickjs`](https://github.com/DelSkayn/rquickjs)（QuickJS-NG）；[`mlua`](https://github.com/mlua-rs/mlua)（Lua 5.4 / Luau）；[Figma QuickJS 插件沙箱](https://www.figma.com/blog/how-we-built-the-figma-plugin-system/) | 内存隔离、默认无系统 API，支持内存上限与指令中断；但底层 C 引擎存在 C 内存安全 CVE 风险 | `rquickjs` / `mlua` 体积小（百 KB~几 MB）且可桥接 Tokio Future；但无完整 Node/npm 生态（不支持原生 addon 与多数 Node 内置模块） | JS/TS 与 Lua 上手快、免编译、热重载体验好 | 若用 QuickJS，开发者常误以为可直接引入任意 npm 包而踩坑；若内嵌完整 V8/`deno_core`，二进制体积与常驻内存会显著膨胀，偏离轻量本地 Daemon 定位 |
| **5. 原生动态库（`libloading` / `abi_stable`）** | [Rust Reference: Type Layout (`#[repr(Rust)]`)](https://doc.rust-lang.org/reference/type-layout.html)；[`abi_stable`](https://github.com/rodrimati1992/abi_stable_crates) | **零隔离**：任意 UB/panic 直接崩溃整个 Daemon，且插件共享 Daemon 进程全部内存（可直接读取内存中解密后的 `master.key` 与 SQLite 句柄） | 需为每个 OS × 架构组合分别编译与签名 | 仅限 Rust/C，跨平台分发矩阵爆炸 | Rust 默认 `#[repr(Rust)]` 无稳定 ABI，工具链小版本升级即可破坏内存布局；即使采用 `abi_stable` 也无法解决安全隔离与崩溃隔离问题。**明确不建议用于第三方插件。** |

#### 对 Metheus Daemon 的运行时选型结论

- **排除方案 5（原生动态库）**：与 Metheus 守住 `master.key` 凭据边界、高可用常驻服务及跨平台分发的目标根本冲突。
- **采用“三层组合、按需演进”**：
  1. **声明式扩展包（Tier 0）**：承载纯 Prompt / `SKILL.md` / 命令模板，零执行风险；
  2. **进程外 JSON-RPC 2.0 插件协议 `metheus-plugin-rpc/v1`（Tier 2）**：作为首期即可落地的通用代码插件运行时，直接通过标准 `stdio`（或 Unix Domain Socket / Windows Named Pipe）双向通信，让社区用 Rust、TypeScript/Bun、Python、Go 迅速编写工具、Channel 适配器、Webhook 触发器与自定义模型网关；
  3. **Wasmtime Component Model + WIT（Tier 1）**：作为高隔离进程内运行时，专为高频、低延迟、需零信任沙箱的 Hook、Prompt 上下文注入、ADR 0020 Precheck 与轻量跨平台工具而设，无需用户在宿主机安装 Python/Node/Bun。

> 行业印证：Zed 编辑器采用“Wasm Component（`wasm32-wasip2`）承担轻量胶水与生命周期编排 + 进程外子进程承担重型语言/工具服务”的混合模式，已在 Rust 跨平台桌面/常驻服务生态中被验证为工程与安全性的最佳折中（[Zed Extensions](https://zed.dev/docs/extensions/developing-extensions)）。

### 2.2 Daemon 插件通信协议（`metheus-plugin-rpc/v1`）与监督设计

对于进程外 Daemon 插件，建议定义一套简洁、双向、传输无关的 **JSON-RPC 2.0** 协议（[JSON-RPC 2.0 Specification](https://www.jsonrpc.org/specification)），首期使用行分隔 JSON（NDJSON）或 `Content-Length` 帧封装（同 LSP）跑在 `stdin`/`stdout`（`stderr` 全部重定向到 `<instance-root>/logs/plugins/<id>.log` 并脱敏）：

- **Daemon → Plugin（宿主调用插件）**：
  - `plugin/initialize`：传入 `pluginId`、已授予的 `capabilities`、非密配置 `settings`、协议版本及插件私有数据目录路径；插件返回其动态声明的 `tools`、`hooks`、`prechecks`、`triggers`、`rpcMethods`。
  - `plugin/shutdown`：优雅停机信号（超时后强制终止整个进程组 / Job Object）。
  - `tool/execute`：执行插件工具（携带 `toolName`、`arguments`、`botId`、`conversationId`、`runId`、取消令牌 `cancelId`）。
  - `hook/before_model_request`、`hook/before_tool_call`、`hook/after_tool_result`：同步拦截调用（受严格超时控制）。
  - `precheck/run`：执行 ADR 0020 无模型 Precheck，返回 `changed: bool` 与结构化 `finding`。
  - `event/notify`：单向 Notification，推送已落盘的 `ConversationEvent`。
  - `rpc/call`：转发来自客户端 UI 或 HTTP API `/plugins/{id}/rpc` 的自定义方法调用。
- **Plugin → Daemon（插件回调宿主能力，均受 Capability 白名单校验）**：
  - `host/storage.get` / `host/storage.set` / `host/storage.delete`：读写隔离在插件命名空间内的 KV 状态。
  - `host/secrets.get` 或 `host/http.fetch`：访问已授权 Secret，或更安全地由宿主代注凭据并发起白名单出站 HTTP。
  - `host/conversation.send`：仅授予 `channels:ingress` 权限的 Channel 插件可用，以明确 provenance 注入用户/外部消息。
  - `host/trigger.emit`：触发关联的 Scheduled Task / Precheck Run。
  - `host/ui.publish_event`：向订阅 `/plugins/{id}/events` 的客户端推送实时状态更新。
  - `host/log`：写入结构化插件日志（自动脱敏）。

### 2.3 Daemon 扩展点映射到 `apps/agent-daemon` 真实模块

下表将六类核心插件扩展点直接映射到 `apps/agent-daemon/src/` 的真实代码与 Rig 0.47.1 原语：

| 扩展点 | 对应的现有模块与 Rig 原语 | 插件接入设计 | 关键约束与注意事项 |
| --- | --- | --- | --- |
| **1. 原生插件 Tools** | [src/agent/conversation.rs](../../apps/agent-daemon/src/agent/conversation.rs)（`ConversationTools { shared, root_only }`）；[src/mcp/tools.rs](../../apps/agent-daemon/src/mcp/tools.rs#L65-L95)（`PrepareSystems::Edit` 动态裁剪/编辑 `ModelRequest.tools` 的范式）；[src/approvals.rs](../../apps/agent-daemon/src/approvals.rs) | 在 `PrepareSystems::Edit` 阶段根据当前 Bot 已启用插件，将插件声明的 `ToolDefinition` 动态注入 `ModelRequest.request_mut().tools`（命名空间前缀如 `plugin__<plugin_id>__<tool_name>` 防止与内置工具冲突），并注册统一的插件工具分派处理器将调用路由至 Wasm 或 JSON-RPC 插件运行时；若单个插件导出工具过多，也可提供 `plugin_tools_list` / `plugin_tool_call` 聚合入口避免撑爆上下文窗口。 | **所有插件工具均须经过 `approvals.rs` 统一审批策略**（`AlwaysAllow` / `AutomaticReview` / `RequiresApproval` / `Blocked`）与 `store.record_tool` 审计记录；写操作中断或超时时保持“结果未知，须显式重试”语义。 |
| **2. Lifecycle Hooks & Interceptors** | [src/agent/host_approval.rs](../../apps/agent-daemon/src/agent/host_approval.rs)（`rig_core::serve::Intercept` + `handler.0.0.layered(...)`）；[src/user_memory.rs](../../apps/agent-daemon/src/user_memory.rs#L385-L399)（`PrepareSystems::Edit` 向 `call.prompt.sections` 推入 `Section`）；[src/store/events.rs](../../apps/agent-daemon/src/store/events.rs) | 明确区分两类 Hook：<br>**(a) 同步可修改/可否决拦截（Blocking Hooks）**：`before_model_request`（注入带命名空间的 `Section::new("plugin:<id>", ...)`，限制字节上限）；`before_tool_call`（利用 `rig_core::serve::Intercept::before` 返回 `Proceed` / `Deny` / 修改参数）；`after_tool_result`（结果结构化增强、附带自定义 UI 渲染提示或脱敏）。须设置硬超时（如 2s）与确定性失败策略，且只在异步任务/Wasm 中运行，绝不阻塞 Bevy ECS 主循环。<br>**(b) 异步只读事件订阅（Event Subscribers）**：消费已落盘的 `ConversationEvent`（`committed`、`work`、`tool`、`approval`、`bot_created`/`deleted`），用于审计、统计、外部通知同步。 | 插件 `before_tool_call` 只能**加严**（拒绝），绝不能绕过或覆盖用户的 `RequiresApproval`/`Blocked` 决策；Prompt 注入内容必须效仿 [src/user_memory.rs](../../apps/agent-daemon/src/user_memory.rs#L103-L114) 做标签转义并声明为不可信数据边界。 |
| **3. Triggers、Prechecks 与 Channels** | [src/agent/scheduled_tasks.rs](../../apps/agent-daemon/src/agent/scheduled_tasks.rs)（`WakeAt`、`SpawnSubagent::task`）；[ADR 0020](../agents/adr/0020-pass-precheck-findings-to-the-bot.md)；[src/api.rs](../../apps/agent-daemon/src/api.rs)（`ConversationCommand`） | 1. **Trigger & Precheck 插件**：实现 [specs/scheduled-tasks.md](../specs/scheduled-tasks.md#scheduling) 中的外部事件触发器（Webhook、文件监控、自定义轮询）与无模型 `precheck` 探测器（极适合 Wasm 运行），仅在检测到变更时产出结构化 `Finding`，由 Daemon 创建单个 `Run` 交给 Bot 决策，严格遵守 ADR 0020 单 Run 语义与并发防重入。<br>2. **Channel 插件（如 Slack / Telegram / Discord / 邮件双向接入）**：以进程外插件运行长连接或 Webhook 监听，经 `host/conversation.send` 转化为 `ConversationCommand::Message` 注入指定 Bot 会话，并订阅 `committed` 事件回推回复。 | 重启后绝不自动补跑错过的触发或续跑中断的 Run（遵守 [specs/scheduled-tasks.md](../specs/scheduled-tasks.md#out-of-scope)）；Channel 入站消息须携带来源 provenance，防止未经用户本人授权的外部消息篡改 `UserMemory` 或 `duties`（延续 [src/duties.rs](../../apps/agent-daemon/src/duties.rs) 与 [src/user_memory.rs](../../apps/agent-daemon/src/user_memory.rs) 的证据校验机制）。 |
| **4. Context / Recall / Memory Providers** | [src/user_memory.rs](../../apps/agent-daemon/src/user_memory.rs)（`CurrentMemory`）；[src/recall.rs](../../apps/agent-daemon/src/recall.rs)（`Recall` 检索工具） | 优先以**按需检索工具（Pull）**方式暴露外部知识库/本地索引，由 Bot 自主决定何时拉取；对确需每轮注入的轻量状态，通过 `before_model_request` 提供限长（如 `<= 4 KiB`）只读 `Section`。 | 核心 `UserMemory` 与 `Observational Memory` 的**写入权**保留给 Daemon 核心；插件仅在获得 `memory:read` 权限后只读查询，禁止直接写核心 SQLite 表。 |
| **5. Model Providers** | [src/settings/providers.rs](../../apps/agent-daemon/src/settings/providers.rs)（`OpenAIConfig`、`ModelAdapter`、`ProviderHttp`） | 除现有 OpenAI-compatible Responses 端点外，若需通过插件支持私有推理协议、本地引擎专用方言或企业 SSO 模型网关，可让进程外插件在 `127.0.0.1` 随机环回端口暴露 OpenAI Responses 兼容代理，或通过 `metheus-plugin-rpc/v1` 实现自定义 `ModelAdapter` 桥接，避免将协议细节耦合进 Rig 核心。 | 严禁插件读取或拦截其他 Provider 的 API Key 与上下游模型请求体（遵守 [specs/provider-settings.md](../specs/provider-settings.md#runtime-logging) 脱敏原则）。 |
| **6. Plugin HTTP/SSE 路由与隔离持久化** | [src/api.rs](../../apps/agent-daemon/src/api.rs)（`router`、`pairing.protect`）；[src/store.rs](../../apps/agent-daemon/src/store.rs)；[crates/daemon-instance/src/lib.rs](../../crates/daemon-instance/src/lib.rs) | 1. **API 路由命名空间**：`/plugins`（安装/列表/启停/配置，受 `Access::Settings` 或 `Access::Operator` 保护）；`/plugins/{id}/rpc`、`/plugins/{id}/events`（SSE）、`/plugins/{id}/assets/{*path}`（受 `Access::Conversation` 保护）；可选 `/plugins/{id}/webhook`（若声明外部入站，须使用插件独立签名密钥验签，与配对鉴权隔离）。<br>2. **隔离持久化**：插件私有文件与 KV 状态严格隔离在 `<instance-root>/data/plugins/<id>/`，凭据以 `plugin_id` 绑定 AAD 存入 Daemon SQLite。 | 插件**不得**直接读写 `data/metheus.sqlite3` 或访问 `secrets/master.key`。 |

### 2.4 遵循 ADR 0019 的 Daemon 目录扩展布局

这个提案以 `layout_version = 1` 为基础，向 `<instance-root>` 扩展插件目录。备份和恢复沿用同一目录契约，并保持单一写入者。 [旧版目录规范](https://github.com/x-metheus/metheus/blob/36571c9b82450adfe858de1da0dfc8891e8398f6/docs/specs/daemon-directory-layout.md#configuration-and-workspace)

```text
<instance-root>/
  config.toml                  # 新增可选 [plugins] 配置段（enabled、allow_subprocess、max_memory_mb 等）
  data/
    metheus.sqlite3            # Daemon 插件注册表（版本、启停、已授权限、按 plugin_id AAD 加密的插件凭据、插件 KV）
    plugins/
      <plugin-id>/             # 插件持久化数据目录（随实例备份；卸载时可选择保留或清理）
  secrets/
    master.key                 # 仅由 Daemon 主进程持有，绝不直接暴露给插件
    settings-token
  plugins/                     # 已安装的插件包目录（只读解压内容）
    <plugin-id>/
      manifest.json            # 统一插件清单
      daemon/                  # 可选：component.wasm 或受控子进程可执行/脚本入口
      client/                  # 可选：声明式 UI schema 或沙箱 iframe 静态资源包
      skills/                  # 可选：SKILL.md 与提示词模板
  workspace/                   # 共享 Agent Workspace（未获 workspace 权限的插件不可访问）
  cache/
    plugins/<plugin-id>/       # 可重建缓存（如 Wasm 预编译缓存 `.cwasm`、本地索引；不纳入备份）
  logs/
    plugins/<plugin-id>.log    # 插件独立轮转日志（与主日志隔离，自动脱敏凭据）
```

> **安全诚实边界**：与 [daemon-directory-contract.md](daemon-directory-contract.md#workspace-resolution-and-instance-boundaries) 对 `shell` 工具的说明一致，在个人桌面同 OS 账户下，**进程外子进程插件（Tier 2）** 默认不具备内核级文件系统硬隔离，因此必须默认关闭或显式 Opt-in，并在拉起子进程时效仿 [src/host_tools.rs](../../apps/agent-daemon/src/host_tools.rs#L27-L28) 清洗敏感环境变量；需要强零信任隔离的插件应使用 Wasm 运行时（Tier 1）。

---

## 三、Client 端插件架构（`apps/metheus`，Tauri v2 + React/Vite）

### 3.1 澄清：`tauri-plugin-*` 与运行时客户端插件的本质区别

Tauri v2 官方文档中的 [Plugin Development](https://v2.tauri.app/develop/plugins/)（`tauri-plugin-{name}`）是指**编译期静态链接进 Rust 主二进制的原生功能扩展**，配套预构建 JS Guest Bindings 与编译/打包期声明的 [Capabilities / ACL](https://v2.tauri.app/security/capabilities/)。Metheus 在 [apps/metheus/src-tauri/Cargo.toml](../../apps/metheus/src-tauri/Cargo.toml#L13-L52) 中使用的 `tauri-plugin-deep-link`、`tauri-plugin-dialog`、`tauri-plugin-opener`、`tauri-plugin-single-instance`、`tauri-plugin-updater` 均属此类。

**结论**：`tauri-plugin-*` 仅适合封装 Metheus 第一方官方维护的原生能力（如后续新增系统托盘、全局快捷键等），**无法用来加载用户运行时安装的第三方客户端插件**。运行时客户端插件必须在 Web 渲染层（React 宿主 + 声明式扩展点 + 沙箱 `iframe` / 受控协议）实现发现、加载与隔离。

### 3.2 Client UI 插件隔离与渲染模型对比

| 模型 | 代表方案与一手来源 | 隔离强度 | 视觉一致性与交互自由度 | 对 Metheus（Tauri v2 + React）的适配结论 |
| --- | --- | --- | --- | --- |
| **1. 声明式 Contribution Points / Schema UI** | [VS Code Contribution Points](https://code.visualstudio.com/api/references/contribution-points)（命令、菜单、配置 Schema、侧栏条目）；JSON Schema 表单；结构化结果卡片 | **最高（无第三方 JS 执行）** | 100% 复用 Metheus 原生 shadcn/ui + Tailwind v4 组件与深浅色主题，天然兼容未来 Mobile 端；但仅限宿主预置组件类型 | **首选用于配置表单、Slash Commands、菜单/侧栏入口、结构化卡片、CSS Token 主题与快捷键**，零 CSP 放宽成本 |
| **2. 沙箱 `iframe` + JSON-RPC over `postMessage`（`metheus-ui/v1`）** | [VS Code Webview API](https://code.visualstudio.com/api/extension-guides/webview)；[Figma Plugin UI iframe](https://developers.figma.com/docs/plugins/how-plugins-run/) | **高（跨源 DOM/JS/Storage 隔离）**；插件帧彻底无法触及主窗口 `window.__METHEUS_SHELL__`、设备 Token 或 `__TAURI_INTERNALS__` | 完整 HTML/CSS/JS/Canvas/SVG 能力，支持图表、看板、表单向导、代码/文档 Diff、Artifact 交互预览；由 Host 通过 `postMessage` 注入主题变量（`light`/`dark`）与尺寸自适应 | **首选用于所有需要自定义交互前端的插件视图**（内联卡片、右侧抽屉、独立主面板）；需正确处理 Tauri v2 CSP 与跨平台自定义协议 Origin（见 3.3 节） |
| **3. 独立 JS 沙箱逻辑 + 宿主原生组件渲染（Remote UI / Worker Proxy）** | [Figma 主线程 QuickJS 沙箱模型](https://www.figma.com/blog/how-we-built-the-figma-plugin-system/) | **高**（逻辑在 Web Worker / QuickJS 中无 DOM 权限，仅发送虚拟 UI 指令给宿主 React 渲染） | 原生视觉一致性极佳且允许插件写动态逻辑，适合高频状态联动的表单/列表 | 实现与维护一套自定义虚拟 UI 协议/Reconciler 成本较高，不建议在首期自研；可作为中期增强选项 |
| **4. 宿主同进程动态 ESM（`import()` + Host React/DOM SDK）** | [Obsidian Community Plugins](https://help.obsidian.md/plugin-security)（`main.js` 直接加载到渲染进程，依靠 Restricted Mode 与社区审查） | **无 DOM/内存隔离**。Obsidian 官方明确说明桌面社区插件继承主应用全部权限，无法可靠沙箱化 | 最高自由度，可直接操作主应用路由、React 树与任意 UI 细节 | **当前架构下风险极高**：主窗口持有 `window.__METHEUS_SHELL__.service.deviceToken()` 和 Tauri IPC，第三方 ESM 可直接窃取 Token 或调用原生命令。**默认不应开放**；若未来确需为高级用户提供“受信任本地插件（Trusted Local Plugins）”模式，须先将 `deviceToken` 与敏感 IPC 从前端 `window` 剥离至 Rust 代理层，并实施显式关闭“受限模式”的二次确认。 |

### 3.3 Tauri v2 下承载沙箱 `iframe` / 自定义协议的关键工程细节

结合 [Tauri v2 官方文档](https://v2.tauri.app/) 与 Metheus 现有配置（[tauri.conf.json](../../apps/metheus/src-tauri/tauri.conf.json)、[src-tauri/src/main.rs](../../apps/metheus/src-tauri/src/main.rs)），落地客户端插件 UI 需解决四个关键工程问题：

1. **严格的 `iframe` 沙箱与最小化 CSP**：
   - 使用 `<iframe sandbox="allow-scripts">`（默认**不加** `allow-same-origin`，使每个插件视图落入不透明唯一源 `null` origin，杜绝与宿主共享 Storage/Cookie 或逃逸 DOM）。
   - 每个插件视图附加 deny-by-default CSP：`default-src 'none'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src 'none'; object-src 'none'; base-uri 'none'`；除非插件在 `manifest.json` 声明外部域名并经用户批准，否则 `connect-src` 保持 `'none'`（所有业务请求走 Host 转发的 `postMessage` RPC）。
2. **单文件轻视图 vs 多文件复杂面板的两种加载路径**：
   - **路径 A（`srcdoc` + `postMessage`）**：适合自包含单文件 HTML 视图（如消息内联卡片、工具结果交互卡片、Artifact 预览）。在 Linux / macOS / Windows 上行为 100% 一致（均为 `null` origin），无需新增协议即可运行，只需宿主在注入 HTML 前强制写入 `<meta http-equiv="Content-Security-Policy" ...>` 并通过 `postMessage` 注入初始上下文与主题 Token。
   - **路径 B（Tauri 异步自定义协议 `metheus-plugin://`）**：适合多文件前端 Bundle（含拆分 JS chunk、CSS、字体、Wasm、图片的大型侧栏面板或独立视图）。利用 Tauri v2 的 `tauri::Builder::register_asynchronous_uri_scheme_protocol`（[docs.rs/tauri/2.12.5](https://docs.rs/tauri/2.12.5/tauri/struct.Builder.html#method.register_asynchronous_uri_scheme_protocol)）：
     - Rust 原生层接收 `iframe` 对 `metheus-plugin://<plugin-id>/<asset-path>` 的请求，按插件来源分别从本地 Client 插件目录或已配对 Daemon 的 `/plugins/{id}/assets/{*path}` 拉取资源（由 Rust 层代附 `Authorization: Bearer <device_token>` 并校验内容哈希），附加插件级严格 CSP 响应头后返回给 `iframe`。
     - **优势**：插件 `iframe` 全程接触不到 `deviceToken`，也无需对插件 Origin 放宽 Daemon 的 CORS 策略。
     - **跨平台 Origin 差异陷阱**：macOS（WKWebView）与 Linux（WebKitGTK）上自定义协议 Origin 为 `metheus-plugin://<plugin-id>`，而 Windows（WebView2）与 Android 会将其映射为 `http://metheus-plugin.localhost/<plugin-id>/...`（或开启 `use_https_scheme` 后的 `https://metheus-plugin.localhost/...`）。必须：
       1. 在 [tauri.conf.json](../../apps/metheus/src-tauri/tauri.conf.json#L16) 中仅将 `frame-src` 从 `'none'` 精准放宽为 `metheus-plugin: http://metheus-plugin.localhost`（绝不放宽为 `https:` 或 `*`）；
       2. 保持 [src-tauri/src/main.rs](../../apps/metheus/src-tauri/src/main.rs#L317-L326) 的 `allows_app_navigation` 仅允许主窗口停留在应用自身 Origin，禁止主窗口直接跳转到 `metheus-plugin://`；
       3. 绝不在 Tauri `capabilities` 中为 `metheus-plugin` 协议授予任何 Tauri IPC 权限（[Tauri v2 Capabilities](https://v2.tauri.app/security/capabilities/)）。
3. **Metheus Client UI Bridge（`metheus-ui/v1` over `postMessage`）**：
   - 在 `iframe` 与 React 宿主之间建立标准 JSON-RPC 2.0 通道（建议握手后通过 `MessageChannel` 建立专属 `MessagePort`，避免广播冲突与伪造消息）：
     - **Host → Plugin**：`ui/init`（插件元数据、当前 `botId`/`conversationId`、初始数据、CSS 主题变量包）、`ui/theme_changed`、`ui/data_updated`、`ui/event`（订阅的 Daemon 插件事件）。
     - **Plugin → Host**：`ui/resize`（内容高度自适应）、`ui/rpc`（由宿主校验权限后代理至 Daemon `POST /plugins/{id}/rpc`）、`ui/action`（受限宿主动作，如向 Composer 插入草稿文本、请求跳转会话、弹出确认框、在外部浏览器打开经确认的 `https://` 链接）、`ui/toast`。
   - 提供轻量官方 `@metheus/plugin-ui-sdk`（零强制框架依赖，支持 React/Vue/Svelte/Vanilla）封装 `MessagePort` 握手、主题变量自动同步与类型安全的 RPC 调用。
4. **Tauri v2 Multiwebview（`WebviewBuilder`）的定位**：
   - 原生子 WebView 虽可通过 `capabilities` 赋予空权限集，但存在浮层 z-index 裁切（无法随消息列表平滑滚动）、Linux WebKitGTK 布局同步复杂、内存占用高（每个视图一个独立 WebView 进程/实例）等问题。因此 **Multiwebview 不适合聊天流内联卡片，仅可作为未来独立弹出式插件窗口的可选承载方式**。

### 3.4 Client 扩展点映射到 `apps/metheus/src/` 真实组件

| 扩展点 | 对应的现有前端模块 | 建议承载方式 | 具体能力与约束 |
| --- | --- | --- | --- |
| **1. 消息 / 工具结果 / Artifact 自定义渲染器** | [AgentConversation.tsx](../../apps/metheus/src/components/AgentConversation.tsx#L80-L117)（`ConversationMessage`、`ToolActivity`）；[AssistantMarkdown.tsx](../../apps/metheus/src/components/AssistantMarkdown.tsx)；[conversationSession.ts](../../apps/metheus/src/lib/conversationSession.ts#L82-L129) | **高价值首选**。简单结构化结果用声明式卡片组件渲染；富交互展示（数据图表、表格筛选、代码/原型/Diagram 预览、交互表单）用 `<SandboxedPluginFrame>`（`srcdoc` + `metheus-ui/v1`）渲染。 | 匹配方式支持按 `toolName`、消息/附件 `mimeType`、代码块语言标签（如自定义 fenced block）或后端附带的 `ui: { pluginId, viewId, props }` 触发；卡片内触发的写操作须走 Daemon `/plugins/{id}/rpc` 或标准审批流。 |
| **2. 侧边栏入口、右侧抽屉与独立主面板** | [AgentDesktop.tsx](../../apps/metheus/src/components/AgentDesktop.tsx#L73-L125)（左侧 `Sidebar`、右侧同级于 `ScheduledTasks.tsx` 的抽屉、主内容区） | 导航图标、标题、未读徽标由 `manifest.json` 声明；展开的面板内容由声明式视图或沙箱 `iframe`（经 `metheus-plugin://` 加载）承载。 | 遵循 [specs/provider-settings.md](../specs/provider-settings.md#settings-dialog) 的会话保活原则：打开/切换插件抽屉或主面板时必须保留当前 Bot 会话的挂载态、实时 SSE 连接、未发送草稿与草稿附件。 |
| **3. Composer 扩展（Slash Commands、附件源、上下文 Pill）** | [AgentConversation.tsx](../../apps/metheus/src/components/AgentConversation.tsx#L133-L175)（`InputGroup`、`InputGroupTextarea`、`InputGroupAddon`）；[agentAttachments.ts](../../apps/metheus/src/lib/agentAttachments.ts) | **声明式贡献**。插件声明 `/command` 触发词、参数提示、动态补全 RPC（调用 `/plugins/{id}/rpc` 拉取候选列表）及附加在输入框上方的上下文 Pill；提交时随消息携带结构化元数据或附件。 | 附件总大小、数量与类型校验统一收口在 `agentAttachments.ts` 与 Daemon `attachments.rs`。 |
| **4. Settings 插件管理与配置页** | [components/settings/Settings.tsx](../../apps/metheus/src/components/settings/Settings.tsx#L20-L52)（`settings.children` hash 路由树） | 新增 `#/settings/plugins` 与 `#/settings/plugins/<id>` 路由；常规配置项直接由 `manifest.json` 的 `settingsSchema`（JSON Schema）渲染为原生 shadcn 表单；复杂配置页允许挂载沙箱 `iframe` 视图。 | 含 `"x-secret": true` 的配置字段只写不回显（回读仅返回 `hasSecret: true`），沿用 [src/settings/providers.rs](../../apps/agent-daemon/src/settings/providers.rs#L140) 的脱敏范式。 |
| **5. 主题与快捷键（Client-Local 插件）** | [lib/appearance.tsx](../../apps/metheus/src/lib/appearance.tsx)；[index.css](../../apps/metheus/src/index.css)；[typeset.css](../../apps/metheus/src/typeset.css) | **Client-local 声明式包**。仅允许覆盖白名单 CSS Custom Properties（Tailwind v4 / shadcn 语义 token）与受控快捷键映射，禁止任意 `@import` / `url()` 防止 CSS 侧信道外泄。 | 保存在桌面端本地配置目录，独立于所连接的远程 Daemon。 |
| **6. 本机桌面能力边界** | [src-tauri/src/desktop_tools.rs](../../apps/metheus/src-tauri/src/desktop_tools.rs) · [src-tauri/src/main.rs](../../apps/metheus/src-tauri/src/main.rs) | 依据 [ADR 0017](../agents/adr/0017-rig-agent-daemon.md) 与 [ADR 0018](../agents/adr/0018-route-tools-through-agent-daemon.md)，涉及本机文件系统、剪贴板、系统通知、本地审批的原生操作保留在 `src-tauri` 受审代码内；客户端插件不得直接请求任意本机命令执行。 | 若未来需要把本机能力开放给插件，须由桌面核心提供受控、带本地弹窗确认的有限能力接口，并经由 Daemon Target Device 机制调度。 |

---

## 四、全栈与跨设备插件架构设计

### 4.1 统一插件包与 Manifest 契约（`manifest.json`）

无论插件只扩展 Daemon、只扩展 Client，还是同时包含 Daemon 逻辑与 Client 界面（全栈插件），均建议采用**统一插件包结构**与**单一声明式清单 `manifest.json`**，便于权限审计、版本协商、缓存校验与跨设备下发：

```json
{
  "schemaVersion": 1,
  "id": "acme.issue-tracker",
  "name": "Acme Issue Tracker",
  "version": "1.2.0",
  "scope": "daemon-hosted",
  "minDaemonVersion": "0.2.0",
  "minClientVersion": "0.2.0",
  "trustTier": "sandboxed",
  "permissions": {
    "daemon": [
      "tools:register",
      "hooks:before_model_request",
      "triggers:webhook",
      "storage:plugin",
      "secrets:plugin",
      "network:https://api.acme.example"
    ],
    "client": [
      "ui:tool_renderer",
      "ui:drawer",
      "composer:slash_commands"
    ]
  },
  "settingsSchema": {
    "type": "object",
    "properties": {
      "workspaceSlug": { "type": "string", "title": "Workspace" },
      "apiToken": { "type": "string", "title": "API Token", "x-secret": true }
    }
  },
  "daemon": {
    "runtime": "wasm-component",
    "entry": "daemon/plugin.wasm",
    "skills": ["skills/triage/SKILL.md"],
    "tools": [
      { "name": "search_issues", "risk": "read_only" },
      { "name": "create_issue", "risk": "write" }
    ],
    "hooks": ["before_model_request"],
    "prechecks": ["new_issues"]
  },
  "client": {
    "slashCommands": [
      { "name": "issue", "description": "Search or link an Acme issue", "rpc": "searchIssues" }
    ],
    "drawers": [
      { "id": "board", "title": "Acme Issues", "icon": "kanban", "view": "issue-board" }
    ],
    "views": [
      {
        "id": "issue-card",
        "slot": "tool_result",
        "matchTools": ["plugin__acme.issue-tracker__*"],
        "entry": "client/issue-card.html",
        "loading": "srcdoc",
        "protocol": "metheus-ui/v1",
        "csp": { "connectDomains": [], "resourceDomains": [] }
      },
      {
        "id": "issue-board",
        "slot": "drawer",
        "entry": "client/board/index.html",
        "loading": "protocol",
        "protocol": "metheus-ui/v1",
        "csp": { "connectDomains": [], "resourceDomains": [] }
      }
    ]
  },
  "integrity": {
    "sha256": "..."
  }
}
```

> 说明：
> - 纯 **Daemon 插件**只需省略 `client` 字段（或仅保留 `settingsSchema` 让客户端自动渲染配置表单）。
> - 纯 **Client 本地插件**设置 `"scope": "client-local"`，省略 `daemon` 字段，声明 `client.themes`、`client.keymaps` 或本地 `client.views`（例如自定义 Markdown 代码块/文件渲染器）。
> - 进程外 Daemon 插件只需将 `daemon.runtime` 设为 `"subprocess-jsonrpc"` 并声明跨平台启动入口（如 `command` / `args` 或平台映射表）。

### 4.2 跨设备架构模型（Metheus 的核心差异化）

Metheus 与单机桌面应用（如 Obsidian、VS Code 单机态）的根本区别在于：**一台本地或远程 Daemon 可同时配对多台 Desktop（及未来 Mobile）客户端，且同一台 Desktop 可在多个 Daemon 间切换**。因此必须把“插件宿主拓扑”设计清楚：

```text
+-------------------------------------------------------------------+
|                     Agent Daemon (Local or Remote)                |
|  <instance-root>/plugins/<id>/   +   SQLite (registry & secrets)  |
|  +---------------------------+   +-----------------------------+  |
|  | Daemon Plugin Supervisor  |   | Plugin Manifest & UI Server |  |
|  | - Declarative Skills      |   | GET  /plugins               |  |
|  | - Wasmtime (WIT sandbox)  |   | GET  /plugins/{id}/assets/* |  |
|  | - Subprocess JSON-RPC v1  |   | POST /plugins/{id}/rpc      |  |
|  | - Rig Hooks & Prechecks   |   | GET  /plugins/{id}/events   |  |
|  | - Approval & Audit Gate   |   +--------------+--------------+  |
|  +-------------+-------------+                  |                 |
+----------------|--------------------------------|-----------------+
                 |  HTTPS / Loopback + Paired Device Bearer Token
+----------------|--------------------------------|-----------------+
|                v       Desktop Client (Tauri v2)|                 |
|  +----------------------------------------------|--------------+  |
|  | Rust Native Shell (src-tauri)                |              |  |
|  | - metheus-plugin:// async protocol proxy <---+ (attaches    |  |
|  |   bearer token, verifies sha256, sets strict per-plugin CSP)|  |
|  +---------------------------+---------------------------------+  |
|                              |                                    |
|  +---------------------------v---------------------------------+  |
|  | Main WebView (React Host, holds __METHEUS_SHELL__)          |  |
|  | - Declarative UI: Settings / SlashCmd / Structured Cards    |  |
|  | - Client-Local Plugins: Themes / Keymaps / Local Renderers  |  |
|  | - Plugin Host Bridge: validates port/pluginId -> proxies RPC|  |
|  |   +------------------------------------------------------+  |  |
|  |   | Sandboxed <iframe> (metheus-ui/v1 via MessagePort)   |  |  |
|  |   | - NO __METHEUS_SHELL__, NO deviceToken, NO Tauri IPC |  |  |
|  |   | - Communicates ONLY via JSON-RPC over postMessage    |  |  |
|  |   +------------------------------------------------------+  |  |
|  +-------------------------------------------------------------+  |
+-------------------------------------------------------------------+
```

#### 两类插件的归属与生命周期语义

1. **Daemon-Hosted Plugins（绝大多数功能插件与全栈插件）**：
   - **一次安装，全端同步**：安装在 Daemon `<instance-root>/plugins/<id>/`，注册状态、启用开关、配置与加密凭据保存在 Daemon SQLite。任意已配对的 Desktop/Mobile 连接该 Daemon 时，自动通过 `GET /plugins` 发现并加载对应客户端扩展点与 UI 视图，无需在每台客户端重复安装插件或重复填写 API Key。
   - **按实例与内容哈希隔离缓存**：客户端通过 `/plugins/{id}/assets/{*path}` 拉取前端静态资源，并按 `(instanceId, pluginId, sha256)` 缓存在客户端本地缓存目录，彻底避免连接不同 Daemon 时同名不同版本的插件互相覆盖或污染。
   - **凭据零暴露**：沙箱 `iframe` 不直接携带认证头请求 Daemon。静态资源由 Tauri 自定义协议（或 Host 代取注入 `srcdoc`）加载；业务交互由 `iframe` 通过 `MessagePort` 发往 React Host，Host 校验 `pluginId` 与会话上下文后再携带设备 Bearer Token 转发至 `POST /plugins/{id}/rpc`。
2. **Client-Local Plugins（纯客户端本地扩展）**：
   - 保存在客户端自身应用数据目录（如 `<app-config-dir>/plugins/`），支持主题包、快捷键方案以及不依赖远端 Daemon 的纯前端消息/Artifact 渲染器（如本地渲染特殊格式代码块或图表语法）。
   - 切换远程 Daemon 时保持生效，不向远端 Daemon 上传任何本地插件文件。

#### 关键跨设备边界场景处理

| 场景 | 处理规则 | 对应现有机制 |
| --- | --- | --- |
| **多 Daemon 切换 / 设备撤销** | 切换配对 Daemon 时，以 `baseUrl` / `instanceId` 为 React `key` 销毁旧 Daemon 托管的插件 `iframe`、关闭 `MessagePort`、清空插件 Query 与 SSE 订阅；设备被撤销（HTTP `401`）时立即终止全部插件连接，而 Client-Local 主题/快捷键不受影响。 | 沿用 [app.tsx](../../apps/metheus/src/app.tsx#L20)（`queryClient.clear()`）、[AgentDesktop.tsx](../../apps/metheus/src/components/AgentDesktop.tsx#L30)（`<AgentWorkspace key={baseUrl} />`）与 [src/api/pairing.rs](../../apps/agent-daemon/src/api/pairing.rs#L98-L128) 的撤销机制。 |
| **Daemon 与 Client 版本不匹配** | 握手时比较插件的 `minClientVersion` 与 `protocol`（如 `metheus-ui/v1`）；若旧版客户端不支持新版插件声明的视图槽位或协议版本，自动降级为标准文本/Markdown 输出，不阻断聊天与工具执行。 | 渐进增强原则（与 VS Code / 现代扩展宿主契约一致）。 |
| **离线与断线重连** | 会话中已落盘的插件工具结果与卡片载荷保存在 Daemon `messages` / `events` 中，重连后由 `Last-Event-ID` 完整回放；离线期间客户端通过 `ui/event` 通知 `iframe` 进入只读态并禁用写操作按钮。 | 沿用 [src/api/events.rs](../../apps/agent-daemon/src/api/events.rs) 与 [AgentConversation.tsx](../../apps/metheus/src/components/AgentConversation.tsx#L107) 的 `connection !== "connected"` 状态。 |
| **插件需要外部 OAuth 授权** | 插件声明需要 OAuth 2.1 时，由 Daemon 统一发起带 PKCE 的授权事务，桌面端经系统默认浏览器与本机回调接力完成授权（参考 [RFC 8252](https://www.rfc-editor.org/rfc/rfc8252.html#section-7)），严禁插件在沙箱 `iframe` 内嵌登录框窃取用户凭据。 | 可复用桌面端现有的系统浏览器授权与回调接力模式（[src-tauri/src/mcp_oauth_callback.rs](../../apps/metheus/src-tauri/src/mcp_oauth_callback.rs) 可抽离为通用 OAuth 回调组件）。 |

---

## 五、安全与信任模型

### 5.1 四级信任分层（Trust Tiers）

并非所有插件都具备同等风险。Metheus 应在安装界面、运行时授权以及运维配置 `config.toml` 中强制区分四级信任，允许远程/托管型 Daemon 运维者限制实例允许安装的最高等级：

| 层级 | 插件形态 | 隔离与风险面 | 安装与运行策略 |
| --- | --- | --- | --- |
| **Tier 0：声明式（Declarative）** | Manifest + `SKILL.md` + 声明式 Settings/Slash Commands + Client 本地 CSS Token 主题/快捷键 | 无任意代码执行；Daemon 侧主要风险为 Prompt Injection | 默认允许；Skill 文本与配置结构在 UI 中完全透明可审阅 |
| **Tier 1：强沙箱代码（Sandboxed）** | Daemon 端 Wasm Component（`wasmtime` + WIT）+ Client 端沙箱 `iframe`（`metheus-ui/v1` + 严格 CSP） | 内存与 DOM 强隔离、默认零系统权限、CPU Epoch/Fuel 与内存上限保护；网络与存储仅按声明的 Capability 白名单放行 | 安装时由用户显式确认 Capability 列表（外联域名、Hook 点、UI 槽位）；未声明能力在宿主层硬拒绝 |
| **Tier 2：受管本地子进程（Subprocess）** | Daemon 端进程外 JSON-RPC 插件（`metheus-plugin-rpc/v1`） | 进程级崩溃隔离，但与 Daemon 同 OS 账户运行，无内核级文件系统硬隔离 | **默认关闭**（与 `host_tools_enabled = false` 保持一致）；仅当 `config.toml` 显式允许（如 `plugins.allow_subprocess = true`）并经用户/运维确认后才可启动；拉起时强制清洗环境变量 |
| **Tier 3：高信任原生/宿主代码（Trusted Native / ESM）** | 编译期 `tauri-plugin-*`；或（仅在未来完成前端凭据剥离后可选开放的）宿主内 ESM 客户端插件 | 共享宿主进程或主 DOM 上下文，具备最高权限 | 第三方默认**不开放**；仅保留给第一方内建扩展，或未来在独立“受信任模式”下由用户显式承担风险启用 |

### 5.2 能力权限、凭据与防提权原则

1. **细粒度 Capability 模型**：
   - **Daemon 权限**：`tools:register`、`hooks:before_model_request`、`hooks:before_tool_call`、`hooks:after_tool_result`、`events:subscribe`、`triggers:register`、`channels:ingress`、`memory:read`、`storage:plugin`、`secrets:plugin`、`network:<exact-origin-list>`、`workspace:read` / `workspace:write`。
   - **Client 权限**：`ui:tool_renderer`、`ui:message_renderer`、`ui:drawer`、`ui:panel`、`composer:slash_commands`、`composer:attachments`、`theme:tokens`、`keymaps`。
   - **升级权限 Diff**：插件升级版本时若新增任何权限，必须暂停启用并提示用户重新确认，严禁静默提权。
2. **凭据隔离与宿主代注**：
   - 插件 Secret 由 Daemon 使用 `master.key` 加密落盘，以 `(plugin_id, key)` 作为 AAD 防止跨插件密文替换。
   - 对 Wasm 插件（Tier 1），**优先采用宿主出站 HTTP 代理按声明的 `network` 目标域名自动注入 `Authorization` 头**——插件代码本身甚至拿不到明文 Secret，从根源阻断恶意插件将凭据外发到未授权域名。
   - 所有插件日志、工具返回值、审批摘要落盘前统一经过凭据脱敏过滤器。
3. **防止 Prompt Injection 越权**：
   - 插件的工具描述、返回结果、Skill 文本与客户端 `iframe` 提交的表单数据均视为不可信输入：**绝不允许 Bot 自主静默安装插件、提升插件权限或绕过写操作审批**。

---

## 六、面向 Metheus 的分阶段实施路线图

结合 Metheus 当前代码基线，建议按“先打通纯插件协议骨架与沙箱 UI，再开放深度生命周期 Hook 与自定义协议面板，最后引入 Wasmtime 沙箱与签名分发”的节奏分三期落地：

### Phase 1（MVP）：插件注册表 + `metheus-plugin-rpc/v1` 工具运行时 + 声明式/沙箱卡片 UI

**目标**：建立完全独立于 MCP 的 Metheus 原生插件底座，同时跑通 Daemon 插件与 Client 插件的端到端闭环。

- **Daemon 侧（`crates/daemon-instance` + `apps/agent-daemon`）**：
  1. 在 `crates/daemon-instance` 中扩展 `<instance-root>/plugins/`、`data/plugins/`、`cache/plugins/`、`logs/plugins/` 目录解析与 `config.toml` 的 `[plugins]` 配置段（默认 `allow_subprocess = false`）。
  2. 新增 `src/plugins/` 模块（`manifest.rs`、`registry.rs`、`store.rs`），支持本地目录/压缩包安装、清单 Schema 校验、`sha256` 校验、启停与配置/Secret 管理 API（`GET/POST /plugins`、`PATCH /plugins/{id}/settings`）。
  3. 落地 **Tier 0 声明式插件**（`SKILL.md` 按 Bot 启用后经 `PrepareSystems::Edit` 注入受限只读 `Section`）与 **Tier 2 进程外 `metheus-plugin-rpc/v1` 插件监督器**（stdio JSON-RPC 2.0、心跳、环境变量清洗、超时与孤儿进程清理），支持插件注册原生 Tools（动态注入 `ModelRequest.tools`，统一接入 `approvals.rs` 与 `store.record_tool`）以及 `POST /plugins/{id}/rpc`。
- **Client 侧（`apps/metheus`）**：
  1. 在 [Settings.tsx](../../apps/metheus/src/components/settings/Settings.tsx) 新增 `#/settings/plugins` 与 `#/settings/plugins/<id>` 管理页，支持权限审阅、启停与基于 `settingsSchema` 的自动表单渲染。
  2. 在 Composer（[AgentConversation.tsx](../../apps/metheus/src/components/AgentConversation.tsx#L150-L175)）接入声明式 Slash Commands 补全。
  3. 实现 `<SandboxedPluginFrame>` 组件（基于 `srcdoc` + `sandbox="allow-scripts"` + 严格 CSP + `MessagePort` 的 `metheus-ui/v1` 协议），发布轻量 `@metheus/plugin-ui-sdk`，支持在聊天流中渲染插件提供的自定义工具结果卡片与消息/Artifact 卡片，并自动同步深浅色主题与高度。

### Phase 2：Daemon 生命周期 Hooks、Triggers/Precheck/Channels 与多文件客户端面板

**目标**：解锁事件驱动扩展、后台无模型 Precheck、外部消息渠道，以及完整的侧边栏/抽屉自定义面板和客户端本地主题插件。

- **Daemon 侧**：
  1. 在 Rig / Bevy ECS 管道开放标准 Hook 点：
     - `before_model_request`（[PrepareSystems::Edit](../../apps/agent-daemon/src/user_memory.rs#L372)）
     - `before_tool_call` / `after_tool_result`（基于 `rig_core::serve::Intercept`，效仿 [host_approval.rs](../../apps/agent-daemon/src/agent/host_approval.rs#L118)）
     - 异步只读 `ConversationEvent` 订阅总线
  2. 接入 [ADR 0020](../agents/adr/0020-pass-precheck-findings-to-the-bot.md) Precheck 插件与 Webhook/外部 Trigger 到 [scheduled_tasks.rs](../../apps/agent-daemon/src/agent/scheduled_tasks.rs)，并开放受 `channels:ingress` 权限控制的双向 Channel 插件入口。
  3. 开放 `/plugins/{id}/events`（SSE）与 `/plugins/{id}/assets/{*path}` 静态资源分发接口，及插件隔离数据目录 `<instance-root>/data/plugins/<id>/`。
- **Client 侧**：
  1. 在 `apps/metheus/src-tauri` 注册异步自定义协议 `metheus-plugin://`（`register_asynchronous_uri_scheme_protocol`），由 Rust 层代理拉取 Daemon 托管插件或本地插件的多文件前端资源、校验哈希并注入插件级 CSP；在 `tauri.conf.json` 精准放宽 `frame-src` 并验证 Windows `http://metheus-plugin.localhost` 与 macOS/Linux 源隔离。
  2. 在 [AgentDesktop.tsx](../../apps/metheus/src/components/AgentDesktop.tsx) 开放侧边栏入口与右侧抽屉槽位（与 `ScheduledTasks` 抽屉同级），保持当前 Bot Conversation 挂载态不断流。
  3. 落地 **Client-Local 声明式插件**（`<app-config-dir>/plugins/`）：支持白名单 CSS Token 主题包、快捷键方案与本地自定义代码块/消息渲染器。

### Phase 3：Wasmtime Component Model 强沙箱、签名校验与生态分发

**目标**：为 Daemon 轻逻辑插件（Hook、Precheck、Context Provider、纯逻辑工具）提供默认安全、零运行时依赖、跨平台一次编译的 Tier 1 沙箱，并完善生态治理。

- **Daemon 侧**：
  1. 引入 `wasmtime`（Component Model + WIT + WASI 0.2/0.3），发布版本化 `metheus:plugin@0.1.0` WIT 契约（定义 `tool`、`hook`、`precheck`、`context-provider`、`rpc-handler` 接口），启用 Epoch 抢占 + Async Yield + 线性内存上限 + 宿主代注凭据的受控 HTTP 出站能力。
  2. 将预编译 `.cwasm` 缓存于 `<instance-root>/cache/plugins/` 消除冷启动开销。
- **分发与安全治理**：
  1. 基于仓库已有 `ring` 依赖增加插件包 Ed25519 签名校验与版本升级权限 Diff 审查流程。
  2. 视业务需要评估“受信任本地客户端插件（Trusted ESM）”的长期需求：若要支持，先在 `src-tauri` 完成将 `deviceToken` 移出前端 `window.__METHEUS_SHELL__` 的底层重构，再开放显式受限模式开关。

---

## 七、待决策的开放设计问题

在将本调研收敛为正式 ADR 或 Phase 1 Spec 之前，建议先明确以下五个核心取舍：

1. **Daemon 端首期代码运行时顺序（JSON-RPC 子进程先上，还是 Wasmtime 先上？）**：
   - 先做进程外 `metheus-plugin-rpc/v1`（Phase 1）开发门槛低、不增加 Rust 二进制体积与编译时间、全语言可用，但默认安全等级较低（Tier 2）；
   - 先做 `wasmtime` Component Model（将 Phase 3 提前至 Phase 1）默认安全可开箱即用（Tier 1），但会引入数 MB~十余 MB 二进制体积增长、较长编译时间与更高的 WIT 工具链门槛。
2. **Client 插件是否需要“直接操作宿主 React/DOM”的能力？**
   - 若定位以**自定义卡片、交互面板、抽屉、Slash 命令、主题/快捷键**为主，**声明式 + 沙箱 `iframe`（`metheus-ui/v1`）**已能覆盖 90% 以上场景且彻底避免 `deviceToken` 泄漏；
   - 若核心诉求类似 Obsidian/VS Code 深度改写主界面布局或自定义编辑交互，则必须把“将 `deviceToken` 与敏感 IPC 从 `window.__METHEUS_SHELL__` 剥离”列为前置安全任务，再考虑 Trusted ESM 客户端插件。
3. **远程 Daemon 上的插件安装权限归属**：
   - 安装/卸载含可执行代码（Tier 1/2）的 Daemon 插件，是仅限持有 `settings-token` 的 Operator（`Access::Operator`），还是允许任意已配对设备（`Access::Settings`）操作？
4. **插件生效作用域（Instance 级 vs Bot 级）**：
   - 插件安装在 Daemon 实例级（`<instance-root>/plugins/`），但在运行时是**全实例所有 Bot 默认生效**，还是采用**实例级安装 + Bot 级独立开关**（尤其对 Skills、Hooks 与 Channels 而言，按 Bot 启用通常更可控）？
5. **个人桌面托管模式下 Tier 2（子进程插件）的启用交互**：
   - 本地个人桌面安装进程外 Daemon 插件时，是严格要求用户手动编辑 `config.toml`（与 `host_tools_enabled = false` 一致），还是允许用户在桌面端 UI 通过显式安全确认弹窗按单个插件批准启停？

---

## 参考资料（一手来源汇总）

- **Metheus 仓库架构与规格**：
  - [ADR 0017: Run Bots in a standalone Rig Agent Daemon](../agents/adr/0017-rig-agent-daemon.md)
  - [ADR 0018: Route MCP and paired desktop tools through the Agent Daemon](../agents/adr/0018-route-tools-through-agent-daemon.md)
  - [ADR 0019: Use one root per Metheus Daemon instance](../agents/adr/0019-use-one-root-per-daemon-instance.md)
  - [ADR 0020: Pass Precheck findings to the Bot](../agents/adr/0020-pass-precheck-findings-to-the-bot.md)
  - [Metheus Glossary](../../GLOSSARY.md)
  - [Daemon directory layout](../specs/daemon-directory-layout.md) · [Daemon directory contract research](daemon-directory-contract.md)
  - [Provider Settings](../specs/provider-settings.md) · [Bot Scheduled Tasks](../specs/scheduled-tasks.md)
- **上游协议、运行时与客户端平台官方文档**：
  - [JSON-RPC 2.0 Specification](https://www.jsonrpc.org/specification)
  - [Wasmtime Documentation (Component Model, Fuel, Epoch, Async)](https://docs.wasmtime.dev/) · [Bytecode Alliance Component Model & WIT](https://component-model.bytecodealliance.org/) · [WASI](https://wasi.dev/)
  - [Extism Rust SDK & PDK](https://github.com/extism/extism)
  - [The Rust Reference: Type Layout (`#[repr(Rust)]`)](https://doc.rust-lang.org/reference/type-layout.html) · [`abi_stable`](https://github.com/rodrimati1992/abi_stable_crates) · [`rquickjs`](https://github.com/DelSkayn/rquickjs) · [`mlua`](https://github.com/mlua-rs/mlua)
  - [Tauri v2 Plugins](https://v2.tauri.app/develop/plugins/) · [Tauri v2 Capabilities & ACL](https://v2.tauri.app/security/capabilities/) · [Tauri v2 CSP](https://v2.tauri.app/security/csp/) · [Tauri 2.12.5 `register_asynchronous_uri_scheme_protocol`](https://docs.rs/tauri/2.12.5/tauri/struct.Builder.html#method.register_asynchronous_uri_scheme_protocol)
  - [RFC 8252: OAuth 2.0 for Native Apps (Section 7)](https://www.rfc-editor.org/rfc/rfc8252.html#section-7)
  - [Claude Code Plugins Reference](https://code.claude.com/docs/en/plugins) · [Zed Extensions Documentation](https://zed.dev/docs/extensions/developing-extensions)
  - [VS Code Contribution Points](https://code.visualstudio.com/api/references/contribution-points) · [VS Code Extension Host](https://code.visualstudio.com/api/advanced-topics/extension-host) · [VS Code Webview API](https://code.visualstudio.com/api/extension-guides/webview)
  - [Figma: How Plugins Run](https://developers.figma.com/docs/plugins/how-plugins-run/) · [Figma: How We Built the Figma Plugin System](https://www.figma.com/blog/how-we-built-the-figma-plugin-system/)
  - [Obsidian Plugin Security](https://help.obsidian.md/plugin-security)
