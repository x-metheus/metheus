# BoxLite exec 派生进程清理能力调研

日期：2026-12-20

## 结论

基于 BoxLite v0.17.1、v0.17.2 的官方 Rust SDK、官方源码和上游 exec 清理讨论，当前 BoxLite 不能为“单次 `exec` 结束后，该 exec 派生的全部 guest 进程已经终止”提供跨平台、可验证的原生保证。

Metheus 当前实测还观察到父 exec 结束或被 `kill()` 后，派生进程继续写盘。这个观察与上游正在讨论的 exec timeout/descendant bug 一致。

因此，B3 #654 的严格要求仍然无法由当前 BoxLite API 独立满足。继续实现需要改变方案边界，不能用 `ps`、`pkill`、shell wrapper 或未经证明的进程组调用伪造清理确认。

## 一手证据

### 1. Rust SDK 的 `signal` 固定只发给执行 leader

BoxLite v0.17.1 的 Rust SDK 源码位于官方仓库的 `src/boxlite/src/portal/interfaces/exec.rs`。`ExecutionInterface::signal` 构造 `KillRequest` 时固定设置：

```rust
process_group: false
```

源码链接：

- https://github.com/boxlite-ai/boxlite/blob/v0.17.1/src/boxlite/src/portal/interfaces/exec.rs#L322-L329

SDK 对外提供 `Execution::kill()`、`Execution::signal()`、`wait()`、`list_executions()` 和 `attach()`，但没有公开按一次执行建立、枚举、终止和确认完整后代作用域的接口。

- https://docs.rs/boxlite/0.17.1/boxlite/struct.Execution.html
- https://docs.boxlite.ai/reference/rust

`KillRequest` 的底层结构确实有 `process_group` 字段，但 v0.17.1 Rust SDK 的公开执行路径没有把它作为可配置的执行清理契约暴露给调用方。

- https://docs.rs/boxlite-shared/latest/boxlite_shared/generated/struct.KillRequest.html

### 2. BoxLite 内部 cgroup 清理是 Box 级别

BoxLite v0.17.1 内部有 Linux cgroup v2 的 `cgroup.kill`。官方源码注释说明它清理的是一个 Box 的整个进程树，包括 jailer、shim 和 VM。该机制位于 Box 的停止和回收路径，不是一次 exec 的独立任务作用域 API。

- https://github.com/boxlite-ai/boxlite/blob/v0.17.1/src/boxlite/src/jailer/cgroup.rs#L146-L174

源码同时说明这是 best-effort 机制。在 Linux kernel < 5.14、cgroup v1 或没有 jailer 的情况下，`cgroup.kill` 不可用或不执行。它不能证明一个被保留运行的共享 Bot Computer 中，某次 exec 的后代已经全部终止。

### 3. 上游仍有未合并的 exec 派生进程清理修复

官方 BoxLite issue #2513 记录了 timed exec 只 signal leader，派生进程可以继续持有 stdout/stderr pipe 并导致 exec 调用阻塞的问题。该 issue 明确指出：

- timeout watcher 只 signal 直接进程
- `spawn_with_pipes` 没有建立独立 session
- descendant 可以继承输出 pipe 并继续存活
- 现有 process-group 机制没有被 timeout path 使用

- https://github.com/boxlite-ai/boxlite/issues/2513

相关 PR #2702 提出了 process-group/pidfd 清理和有界输出收集。但截至本调研时，PR 仍是 open，未合并，也不属于 v0.17.2 release。

- https://github.com/boxlite-ai/boxlite/pull/2702
- PR 状态通过 GitHub API 核实为 `state=open`、`merged=false`
- v0.17.2 release：https://github.com/boxlite-ai/boxlite/releases/tag/v0.17.2

即使 PR #2702 未来合并，它的说明也限定了能力边界。完整 group signaling 需要 Linux 6.9+，旧内核可能退化为只 signal leader。它解决的是 exec timeout 和输出收集路径，不能直接证明 Metheus 所需的跨平台、共享持久 Box 任务作用域契约。

### 4. REST execution kill 也只是 execution 级操作

官方 OpenAPI 将 execution DELETE 描述为终止 execution、从 session map 移除并关闭 attach。它没有承诺枚举、终止和确认所有由该 execution 派生的 guest 进程。

- https://github.com/boxlite-ai/boxlite/blob/main/openapi/box.openapi.yaml

## 能力分级

### A. 当前 BoxLite 原生可证明

- 创建、启动、停止和恢复 Box
- `Execution` 的 leader 级 `kill`、`signal`、`wait` 和 attach
- Box 级 cgroup v2 回收路径在支持的 Linux jailer 环境中终止 Box 进程树
- BoxLite 可以报告 execution 结束和 Box 停止结果

这些能力不足以证明共享持久 Box 中单次任务的完整派生进程清理。

### B. 需要 BoxLite 上游新增或合并能力

需要一个正式的 execution scope contract，至少包括：

- exec 创建时建立独立、可追踪的 process group 或 cgroup scope
- leader 退出后仍能通过稳定句柄定位原 scope
- scope 内的 descendants 可被终止
- 能确认 scope 为空或所有成员已结束
- 跨 Embedded Runtime 和 REST Runtime 具有一致语义
- 明确 Linux kernel 和 macOS/Windows guest 的能力差异

当前 v0.17.2 没有这个公开契约。PR #2702 仍未合并，且其描述只覆盖部分 Linux group signaling 语义。

### C. Metheus 自己增加的 guest supervisor / agent

可以在 Box 内交付一个由 Metheus 管理的 guest supervisor，由它为每个任务建立任务作用域、记录派生进程、执行清理并返回确认。这个方案不是 BoxLite 的原生保证，需要单独的 ADR、镜像内容、通信协议、凭据边界、崩溃恢复和平台验收。

它只有在以下条件成立时才可作为正式架构：

- supervisor 是受控的产品组件，不是 shell wrapper
- Daemon 只接受带 task scope 和清理确认的结构化回执
- supervisor 自身失联或确认失败时进入 `OutcomeUnknown`
- 不把 `pkill`、`ps` 或进程组猜测结果当作确认
- 设计明确 guest kernel、权限、重启和 supervisor 自身派生进程的边界

## 对 #654 的影响

当前严格 spec 仍然阻塞。BoxLite `kill()` 不能作为“全部后代已清理”的证明。Box 级 `stop()` 虽然可能回收整个 Box cgroup，但会停止共享 Bot Computer，不能作为普通任务结束时的单任务清理机制。它也会丢失内存状态、未保存编辑和运行中进程，无法满足共享持久 Bot Computer 的普通执行语义。

## 可实施的重新指定方案

### 方案 1：等待 BoxLite 原生 execution scope

保持当前严格 spec，等待上游提供并发布可验证的 execution scope API。实现前需要锁定支持版本、Linux kernel 要求、REST/Embedded 差异和 macOS/Windows 行为。#654 继续阻塞。

### 方案 2：批准正式的 guest supervisor

新增 ADR 和实现 spec，把 supervisor 作为 Bot Computer 镜像的一部分。由 supervisor 负责每个任务的作用域和清理确认，Daemon 负责授权、超时、回执和 `OutcomeUnknown`。这会增加一个正式产品组件，但不会把不可靠 shell 命令伪装成清理保证。

### 方案 3：收窄首版验收

首版只保证 leader 级 exec 控制。只要派生进程清理无法确认，任务就进入 `OutcomeUnknown` 并阻止 Box 空闲停机，不宣称主动终止所有 descendants。这个方案保留安全失败语义，但不满足当前“普通任务结束后清理派生进程”的完整产品承诺，必须修改 #654 和相关 spec。

### 方案 4：每个任务使用独立 Box

每个任务拥有独立 Box，任务结束时停止整个 Box 以回收其所有进程。这可以利用 Box 级回收，但改变了 B3 的“一台持久 Bot Computer、共享软件和环境”模型，并引入任务 Box 创建、磁盘、浏览器状态和跨任务软件持久化问题。它不应作为无说明的实现细节采用。

## 已采用的 B3 方向

B3 已选择保留一个共享持久化 Bot Computer，因为多个 Bot 共享软件、命令行登录状态和同一台 Bot Computer 更符合产品目标。这个选择不把 BoxLite 的 execution API 误认为任务级清理能力。

当前架构采用：

```text
Daemon
└── 一个共享持久化 Bot Computer Box
    ├── Bot A Screen / Browser Profile
    ├── Bot B Screen / Browser Profile
    └── Guest Task Scope per ordinary task
```

- BoxLite `stop()` 只作为整个共享 Bot Computer 的冷停机边界
- 任意 Bot 的任务、Screen、Takeover、传输、后台服务、未决操作或清理未确认都会阻止 Box 停机
- 普通任务的清理由 Guest Task Scope 负责，不使用 `ps`、`pkill`、shell wrapper 或宿主 PID 猜测
- Task Scope 回执缺失或无法确认时进入 `cleanup_unconfirmed` 和 `OutcomeUnknown`
- 该状态阻止共享 Box 空闲停机，禁止自动重放、换目标、换 Box 或扩大授权
- Embedded Runtime 的空闲停机由 Daemon 活动引用和计时器管理，不能依赖正数 `auto_stop`

因此，#654 不再等待 BoxLite 提供单次 execution 的 descendant API，而是新增正式的 Guest Task Scope 契约。Task Scope 的保证范围、结构化回执、凭据接收边界和越界进程处理必须由独立实现 ticket 维护。Box 级 stop 的平台行为仍需按目标平台验收，不能描述成跨平台绝对清理证明。
