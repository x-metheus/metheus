# B3 Execution Targets and Lifecycle

本规范定义 Agent Daemon、Bot Computer、Target Device、Agent Workspace 和统一执行恢复。它是 [B3 BoxLite 执行架构总览](boxlite-b3-execution-architecture.md)的一部分。

## Problem Statement

Bot 需要在共享的持久化 Linux 环境中安装软件、运行 Shell 和使用浏览器，也需要在用户指定的真实设备上原地读取和写回文件。旧 `host` 目标把 Daemon Host、Bot Computer 和真实设备混在一起，设备配对还可能为同一台机器创建多个身份或互相替换执行会话。

Box 停机后，Daemon 仍应继续聊天、调度、审批、Workspace 和设备管理。Box 重启、设备断线、清理失败和回执丢失时，系统必须保留原操作状态，不自动改投其他目标。

## Solution

Agent Daemon 在 Box 外运行并管理一个共享的持久化 Bot Computer。多个 Bot 在同一个 Bot Computer 中工作，共享 Linux 用户、软件、命令行登录状态和资源配额。Bot Computer 和 Target Device 是仅有的 Execution Target。没有设备特定意图时使用 Bot Computer，明确指定真实设备时在该设备原地处理。

Bot Computer 的文件工具由 Daemon 直接访问 Agent Workspace，不启动 Box。Bot Computer 的 Shell 和浏览器操作在 Box 内执行，并同时拉起当前 Bot 的 Bot Screen。Box 通过 virtio-fs 只挂载 Agent Workspace，不挂载 Daemon Home、Credential Vault、数据库或真实设备目录。

## User Stories

1. 作为用户，我希望普通工作默认在 Bot Computer 执行，以便不必重复说明环境。
2. 作为用户，我希望每个操作显示明确 Execution Target，以便知道文件和命令在哪里执行。
3. 作为用户，我希望目标缺失、未知、关闭或不可用时操作失败，以便系统不会自动换目标。
4. 作为用户，我希望 `host` 执行目标和宿主 Shell 被删除，以便 Daemon Host 不再成为第三类目标。
5. 作为用户，我希望一个 Daemon 至多管理一个 Bot Computer，以便电脑身份稳定。
6. 作为用户，我希望首次获准的 Linux 操作或显式唤醒时才创建 Bot Computer，以便纯聊天不依赖 Box。
7. 作为用户，我希望 Bot Computer 停机后保留系统盘、软件、配置、浏览器 Profile 和登录状态，以便恢复同一环境。
8. 作为用户，我希望 Box 停机时聊天、审批、调度、Workspace 和 Target Device 继续可用。
9. 作为用户，我希望即使只执行一条 Shell 命令，当前 Bot 的 Bot Screen 也会一起就绪，以便桌面状态和命令状态一致。
10. 作为用户，我希望被动预览、能力探测和缩略图刷新不唤醒或保活 Box，以便观察不会改变生命周期。
11. 作为用户，我希望不同 Bot 拥有独立 Bot Screen 和 Chromium Profile，以便接管一个 Bot 不影响其他 Bot。
12. 作为用户，我希望本机设备随 Daemon 启动直接可用，以便无头 Daemon 也能执行本机工作。
13. 作为用户，我希望远程设备配对后默认可用，并且每台设备只有一个稳定身份和一个有效执行入口。
14. 作为用户，我希望同机 Desktop 复用本机设备身份，但不能抢占 Daemon 的执行会话。
15. 作为用户，我希望用户指定设备后文件默认留在该设备，只有明确要求时才跨设备传输。
16. 作为用户，我希望普通任务由独立的 Guest Task Scope 管理，并在结束或取消后收到派生进程清理回执，清理无法确认时保持未决。
17. 作为用户，我希望明确要求的后台服务可以持续运行，但 Box 停机或 Daemon 重启后不会被伪报为仍在运行。
18. 作为用户，我希望 BoxLite 断线或回执丢失时系统核查原操作，不自动重放命令或传输。

## Implementation Decisions

### Target Contract

- wire contract 只接受 `bot_computer` 和稳定设备 ID。用户界面可以显示 `bot-computer`，两者必须在协议边界归一化。`host`、`bot-computer` 和 `bot_computer` 都是保留名称，设备配对不能使用这些名称。
- `read`、`edit`、`write` 和 `shell` 都携带明确目标。目标不明确时先询问用户，系统不得根据上下文猜测，也不得把失败的目标自动替换成另一目标。
- Bot Computer 的 `read`、`edit` 和 `write` 使用 Agent Workspace 相对路径，由 Daemon 直接处理，不启动 Box。访问 Box 系统目录使用 Bot Computer Shell，并受同一目标和授权边界约束。
- 真实设备的文件操作默认在目标设备原地完成。跨设备传输是独立的高影响步骤，必须由用户明确要求。
- Scheduled Task 的权限由 Unified Approval 规范统一定义。执行目标层只执行已经通过权限检查的结果。设备 Shell 继续禁止，只读 Scheduled Task 只允许 Agent Workspace 的只读操作，不得读取真实设备。

### Bot Computer Lifecycle

- 使用 BoxLite Embedded Runtime 和随 Daemon 安装的 Local OCI Bundle。Box 以普通 Linux 用户运行，允许免密 `sudo`、软件安装、项目依赖、配置修改和默认出站网络。来宾管理权限止于 Box，不赋予 Target Device 额外权限。多个 Bot 共享 Linux 用户、软件、文件和命令行登录状态。
- 创建 Box 时显式启用本地持久化，等价于 `auto_delete = Some(0)`，不使用正数本地 `auto_stop`。
- `stop()` 是冷启动边界。磁盘保留，内存、未保存编辑和运行中进程不保留。恢复使用原始 Box ID 和原始 Box 数据目录，不使用 `get_or_create` 创建空白替代实例。
- Daemon 持久化 Box ID 和所引用的 OCI 镜像目录。更新发布物时不能删除仍被持久 Box 引用的镜像目录。
- 一个 Daemon 只维护一个共享 Bot Computer Box。不同 Bot 使用独立 Bot Screen 和 Chromium Profile，但共享该 Box 的 Linux 用户、软件、端口空间、命令行登录状态和 CPU/内存配额。这个共享环境不是系统级 Bot 隔离，Bot 之间的权限边界由 Daemon 授权和凭据交付契约维护。
- Daemon 自己管理 15 分钟 Box 空闲停机。任意 Bot 的任务、下载、上传、文件传输、Screen 观看、Takeover、求助、明确授权的后台服务、未决审批、结果未核实操作或 `cleanup_unconfirmed` 都阻止停机。被动预览、能力探测和缩略图刷新不唤醒或保活 Box。只有共享活动引用全部清零且空闲时间达到阈值，Daemon 才能调用 `stop()`。
- Embedded Runtime 不执行正数 `auto_stop` 的 server sweeper。Daemon 必须持有活动引用和空闲计时，不能把 BoxLite 配置中的 `auto_stop` 当成本地停机保证。
- Daemon 退出与 BoxLite 停止共享一个截止时间。超过 Daemon 退出预算时进入未决清理状态。
- Bot Screen 的跨 VM 控制和 RFB 中继由 Daemon 持有。接管前暂停同 Bot 自动化并获得执行器确认。客户端断线撤销输入权并保持暂停，显式交还后重新观察。旧屏幕帧和旧输入被拒绝。

### Device Identity

- 客户端配对身份、Target Device 身份和 Active Executor 租约是三个概念。多个 Desktop 可以认证和观看同一设备，但同一时间只有一个执行入口。
- Daemon 启动时直接提供本机 Target Device，使用 Daemon 运行账户。远程设备使用已配对 Desktop 的账户。首版不提供账户切换和多账户执行器。
- 同机 Desktop 关联已有本机设备身份，不生成第二个 UUID，不注册第二个执行器。重连、改名、升级和重启不改变设备身份。
- “这台电脑”绑定发送消息的 Desktop 所在设备。Daemon 账户 A 与 Desktop 账户 B 不自动合并。请求账户 B 的专属目录时报告限制，不能把账户 A 的家目录当成账户 B 的目录。
- 设备操作开关逐台持久化。关闭只阻止该设备的新操作，不关闭聊天、审批、观看和设备管理。重启和重连不能重新开启。
- 本机 Target Device Shell 以 Daemon 运行账户执行，`cwd` 不提供目录隔离。界面和审批必须披露实际账户及其可访问范围。

### Workspace and Transfer

- Agent Daemon 管理唯一 Agent Workspace。每个 Bot 使用 `/workspace/bots/<bot-id>/`，下载使用 `Downloads/<bot-id>/`。
- Workspace Link 继续锚定 Daemon 的 Workspace 根和授权相对路径。根替换、文件身份变化、不安全符号链接或撤销授权时立即断开。
- Precheck 绑定 Workspace 身份，Box 关闭时仍可执行。virtio-fs 写入、替换和删除不能重复触发文件变更事件。
- 附件默认进入 Bot Library。只有用户授权 Bot Computer 处理时才复制到 Workspace。获准复制时提示副本对其他 Bot 可见，拒绝时不得残留副本。
- 回复附件形成不可变 Library Snapshot。Workspace 中的临时文件不会自动进入 Library。

### Guest Task Scope

- 每个普通 Shell、浏览器或复合工具任务都必须由 Bot Computer 内的 Guest Task Scope 接收。Task Scope 是随受控 Bot Computer 镜像交付的正式组件，不是 shell wrapper，不使用 `ps`、`pkill`、宿主 PID 猜测或未经证明的负 PID 进程组方案。
- Daemon 向 Task Scope 发送带有 operation ID、task scope ID、Bot、目标、授权修订、资源范围、凭据接收资格和截止时间的结构化任务请求。Task Scope 返回启动、主进程结束、清理开始、清理完成或清理未确认的结构化事件。
- Task Scope 在其保证范围内启动任务、接管普通派生和 double-fork 后重新归属的进程、处理取消或超时、终止任务范围内的进程并等待它们结束。Task Scope 必须明确记录不属于保证范围的进程来源，例如已经存在的系统服务、通过未受控特权边界创建的进程或外部 IPC 创建的进程。
- 统一执行器负责派发、取消、清理、回执和恢复。普通任务只有在 Task Scope 返回完整且有效的清理回执后才可结束。`Execution::kill()`、宿主信号和 BoxLite execution list 不能替代 Task Scope 回执。

### Execution and Recovery

- Task Scope 回执缺失、scope 失联、无法等待后代或发现超出保证范围的进程时，任务进入 `cleanup_unconfirmed` 和 `OutcomeUnknown`。该状态阻止共享 Box 空闲停机，禁止自动重放命令、凭据或传输，禁止自动换目标、换 Box、扩大授权或降低任务要求。
- 明确要求的后台服务可以超出普通任务生命周期，但必须由结构化操作状态记录为活动引用。普通任务遗留的后台进程不自动获得服务资格。Box 停机和 Daemon 重启后，服务必须报告为未运行或状态未知。
- 共享 Box 的 `stop()` 只在所有 Bot 的活动引用清零后使用，作为整个 Bot Computer 的冷停机边界。它不能用于清理某一个仍有其他 Bot 活动的任务。`stop()` 失败或回执未知时，Box 进入 quarantine，禁止自动复用或替换。
- 回执缺失、Box 重启、设备重连或清理未确认时不自动重发命令、凭据或传输。只允许原目标、原预算和原授权内的安全基础设施重试。

## Testing Decisions

- 使用统一 Daemon 操作派发入口验证目标、授权、执行、清理和回执。
- 覆盖 `bot_computer`、稳定设备 ID、保留配对名称、旧 `host` 拒绝、目标关闭、同机 Desktop 身份复用、Active Executor 抢占拒绝、同机异账户、Scheduled Task 设备 Shell 拒绝和只读任务设备读取拒绝。
- 覆盖 Local OCI Bundle、首次创建、原 Box ID 恢复、持久系统盘、镜像目录保留、软件和浏览器 Profile 保留、共享活动引用、15 分钟空闲停机、任意 Bot 活动阻止停机、无显示 Shell 和多 Bot Screen 并行。
- 覆盖 Guest Task Scope 的结构化派发、普通子进程、double-fork、`setsid`、`nohup`、取消、超时、scope 失联、超出保证范围的进程、清理回执、`cleanup_unconfirmed`、接管暂停、断线保持暂停、旧帧和旧输入拒绝、后台服务、回执丢失和结果未知。
- 覆盖 Workspace Link 在 Box 关闭时仍锚定原 Workspace、Precheck 在 Box 关闭时继续运行、virtio-fs 写入不重复触发变更事件、附件复制的其他 Bot 可见性、拒绝复制不残留副本、Library Snapshot 不可变，以及旧数据库、旧设备记录和旧 Box 状态被拒绝且原文件保持不变。
- 覆盖无 KVM 或无虚拟化时聊天、调度、Workspace 和 Target Device 继续可用。DNS、共享内存和具体平台虚拟化按平台验收处理。

## Out of Scope

- 旧版本兼容、数据库迁移、Docker 兼容、多个 Bot Computer、每 Bot 独立 Box、每任务独立 Box、资源池、跨节点同步和系统级 Bot 隔离。
- 自动换目标、自动重放、账户切换、第二执行账户和额外软件或网络策略。
- Bot Computer 系统盘重置、重装、快照、克隆、导入导出和来宾内自动托管本地程序型 MCP。

## Further Notes

BoxLite 的本地持久化、原始 Box ID、Local OCI Bundle、Embedded Runtime 的 AutoStop 限制和 execution 派生进程限制来自现有研究文档。Guest Task Scope 是 Metheus 的正式来宾组件，不是 BoxLite execution API 的能力扩展。平台验证没有完成前，不能宣称 macOS、Linux 和 Windows 三端支持完成。