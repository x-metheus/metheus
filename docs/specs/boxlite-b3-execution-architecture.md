# B3 BoxLite 执行架构总览

本总览把 B3 拆成三份相互关联但可以分别实施的规范。

- [Execution Targets and Lifecycle](boxlite-b3-execution-targets-and-lifecycle.md) 定义 Bot Computer、Target Device、Agent Workspace、BoxLite 生命周期、设备身份和执行恢复。
- [Unified Approval](boxlite-b3-unified-approval.md) 定义 Bot Approval Rule、明确用户意图、高影响操作和 Scheduled Task 的审批边界。
- [Credential Delivery](boxlite-b3-credential-delivery.md) 定义 Credential Vault、Shell 凭据、浏览器登录、Target Device 凭据和 Ephemeral Secret。

三份规范共享同一个 clean-break 版本政策。实现工单可以根据接口依赖安排顺序，不把审批、Box 生命周期和凭据交付写成一个不可拆分的实现任务。

## Problem Statement

Metheus 需要同时支持两类工作环境。Bot 可以在一个持久化的 Linux Bot Computer 中使用软件、Shell 和浏览器，也可以在用户明确指定的 Target Device 上原地处理文件。当前 Daemon Host、Bot Computer 和真实设备仍存在旧的执行入口重叠，导致目标选择、设备身份、审批、凭据、传输和恢复规则难以保持一致。

用户还需要在 Bot Computer 停机时继续聊天、调度、审批和使用 Agent Workspace。执行失败、断线、回执丢失或清理无法确认时，系统必须保留原操作的状态，不能自动换设备、换通道、扩大权限、降低任务要求或重放可能已经生效的操作。

## Solution

一个 Agent Daemon 负责聊天、模型、记忆、调度、审批、Credential Vault、Bot Library 和 Agent Workspace。它可以按需管理一个共享的持久化 Bot Computer。多个 Bot 在同一个 Bot Computer 中工作，共享 Linux 用户、已安装软件、命令行登录状态和系统资源。Bot Computer 和 Target Device 是仅有的两类 Execution Target。Daemon Host 只是部署位置，不提供第三类宿主执行目标。

普通工作在没有设备特定意图时选择 Bot Computer。用户明确指定真实设备时，文件操作默认在该设备原地完成。每个 `read`、`edit`、`write` 和 `shell` 操作都携带明确目标。所有目标都使用统一的操作 ID、授权、执行、清理和回执模型。

## User Stories

1. 作为用户，我希望普通工作默认在 Bot Computer 执行，指定真实设备后在该设备原地处理，以便目标和文件位置符合我的指令。
2. 作为用户，我希望每次操作都绑定明确目标，目标不可用时看到失败，以便系统不会自动换设备或降级任务。
3. 作为用户，我希望一个 Daemon 至多管理一个共享的持久化 Bot Computer，以便多个 Bot 共享软件和环境，同时保留稳定的电脑身份。
4. 作为用户，我希望 Bot Computer 停机时聊天、调度、审批、Workspace 和设备管理继续可用，以便电脑生命周期不阻塞 Daemon。
5. 作为用户，我希望本机和远程设备拥有稳定身份和单一执行入口，以便 Desktop 不会互相抢占执行会话。
6. 作为用户，我希望每个任务有独立的 Guest Task Scope，并在清理完成后收到结构化回执，以便任务级派生进程不会被错误地当成已结束。
7. 作为用户，我希望凭据交付和审批遵守统一边界，以便秘密、目标和用户意图不会被不同执行路径分别解释。
8. 作为维护者，我希望旧 `host`、旧版本兼容和旧迁移路径全部删除，以便 B3 只有一个可维护的运行模型。

## Shared Implementation Decisions

- Execution Target 只有 Bot Computer 和 Target Device。wire contract 只接受 `bot_computer` 和稳定设备 ID。旧 `host` 目标、宿主 Shell、宿主文件入口和自动映射逻辑全部删除。
- `bot-computer` 是保留的目标名称，设备配对不能登记同名设备。MCP 和其他 Daemon 侧工具不能因为操作与 Bot Computer 相关就获得来宾 Shell 或宿主路径。
- 每个操作绑定 Bot、Conversation 或 Scheduled Task Run、目标、授权、操作 ID、执行尝试、清理状态和回执。结果未知时核查原操作，不自动重放。
- 新实现不兼容旧 Daemon、旧 Desktop、旧协议、旧数据库、旧配置、旧设备记录、旧审批设置、旧 Docker 部署和旧 Box 状态。不提供迁移、配置转换、协议降级、双读双写、旧字段回退或兼容别名。
- 新数据库、协议和 Box 状态必须有可拒绝的版本标识和格式校验。Daemon 在接受连接和业务操作前拒绝旧格式，保留旧文件原样，不迁移、删除或猜测转换含义。`card_responses` 及其关联的 Card authorization schema 使用新的 clean-break 版本。缺少版本化 `authorization_scope` 或不可变 `AuthorizationContext` 的旧 Card response 被拒绝，原数据库和 WAL 保持不变，不添加临时字段、内存状态或兼容迁移。
- B3 只支持发布物明确声明的 Daemon、Desktop、协议、数据库、配置和 BoxLite runtime 组合。B3 之前的版本、不同兼容族和未声明的组合不互操作。后续 B3 发布物是否兼容由新的 ADR 和版本契约单独声明，不默认形成兼容承诺。
- 一个 Daemon 至多管理一个共享的持久化 Bot Computer。多个 Bot 使用各自的 Bot Screen 和 Chromium Profile，但共享 Bot Computer 的 Linux 用户、已安装软件、命令行登录状态、端口空间和资源配额。Bot 之间的信任边界由 Daemon 的授权、Workspace 路径和凭据交付边界维护，不宣称系统级 Linux 隔离。
- 每个普通 Shell、浏览器或复合工具任务都必须由 Bot Computer 内的 Guest Task Scope 接收。Task Scope 是正式的受控来宾组件，不是 shell wrapper。它负责任务范围内的启动、取消、派生进程收敛、等待和结构化清理回执。`Execution::kill()`、宿主信号和执行列表不能替代 Task Scope 回执。
- Task Scope 的清理回执是普通任务完成的必要条件。回执缺失、scope 失联、无法等待后代或发现超出 scope 保证范围的进程时，任务进入 `cleanup_unconfirmed` 和 `OutcomeUnknown`，不得自动重放、换目标、扩大授权或让共享 Box 进入空闲停机。
- 共享 Box 的停机由 Daemon 维护统一活动引用。任意 Bot 的任务、下载、传输、Screen 观看、Takeover、求助、明确授权的后台服务、未决操作或 `cleanup_unconfirmed` 都阻止 Box 停机。只有所有引用清零且 Box 达到 15 分钟空闲后，Daemon 才可调用 `stop()`。

### Operation Dispatch Contract

- Bot 先把自然语言意图转换为 `OperationProposal` 和受来源约束的 `AuthorizationContext`。Daemon 不解释自然语言，也不接受只有 `authorized: true` 的宽泛授权。
- `AuthorizationContext` 至少绑定 Conversation 或 Scheduled Task Run、Bot、来源消息或 Card Response、目标、允许的操作、允许的资源或路径、凭据范围、授权修订、过期或撤回状态，以及明确用户确认的来源。Card Response 还必须保留 Card ID、Response ID、原始范围、已执行和未执行的操作及当前审批状态。
- 需要授权后续操作的 Card 必须携带版本化的 `authorization_scope`。该 scope 明确允许的操作、资源或路径、目标和凭据范围。Card 文本、选项标签和用户回答不自动形成授权范围。没有 `authorization_scope` 的 Card 只保存用户回答，不授权任何后续工具操作。
- 提交 Card Response 时生成不可变的 `AuthorizationContext`。持久记录必须包含 Card ID、Response ID、来源消息、Bot、Conversation 或 Scheduled Task Run、scope、目标、授权修订、凭据范围、过期或撤回状态、明确确认来源以及已执行和未执行的操作。排队恢复、Daemon 重启和 retry 复用同一上下文，不扩大或重算授权。
- Daemon 在接受一次操作后，先检查结构化的目标可用性、授权范围、来源和撤回或冲突、Takeover 状态和 Scheduled Task 限制。失败时不进入凭据交付或执行。Card Response 只能授权 Card 定义的操作和资源范围，不能授权任意写入、发布、对外发送、购买、生产变更或高风险凭据使用。
- 操作超出 Card 或其他 `AuthorizationContext` 时，Daemon 返回结构化的范围错误或 `needs_user_intent`。Bot 负责向用户询问新的明确意图，新的高影响确认必须形成新的授权记录。Daemon 不把范围错误实现成第二套 Card 黑名单。
- Vault 随后检查凭据字段、主机绑定、版本和接收方资格。Vault 只返回资格结果和非秘密元数据，不返回秘密值给审批模型。
- Approval 根据用户意图和 Bot Approval Rule 判断是否需要询问。规则为空时跳过审核模型。高影响用户意图门禁由 Bot 在规划和调用前处理，Daemon 只执行可结构化验证的硬门禁，例如跨设备传输、目标限制、Scheduled Task、Takeover、凭据资格和结果未知恢复。
- Execution 在所有前置条件满足且必要批准完成后派发一次，负责清理、回执、取消和结果未知恢复。排队恢复、Daemon 重启和 retry 必须保留原始来源和授权范围，不能把 Card Response 扩大成新的全局授权。任何模块都不能在失败后替换目标或扩大授权。

## Testing Decisions

- 三份规范共享一个最高层测试边界。测试从 Daemon 的统一操作派发入口开始，验证目标、授权、执行、清理、回执和恢复。
- 测试只断言用户可观察行为，不锁定 BoxLite 句柄或内部 channel。
- 使用 `mise run test-execution-targets`、协议生成检查、静态仓库检查、Markdown 链接检查和受影响的对话、设备、BoxLite、Vault 与图形测试作为实现门禁。
- 无 KVM 或无虚拟化时，聊天、调度、Workspace 和 Target Device 必须继续可用。BoxLite、凭据、接管和设备失败都必须显式报告。

## Out of Scope

- 旧版本兼容、数据库迁移、配置迁移、Docker 兼容和跨 Daemon 发现。
- 一个 Daemon 管理多个 Bot Computer、资源池、跨节点虚拟机和持续 Box 同步。
- Bot 之间的系统级 Linux 用户、软件、文件和命令行状态隔离。
- 自动换设备、自动换通道、自动扩大权限、自动降级任务、静默重试和结果未知时自动重放。
- Bot Computer 系统盘重置、重装、快照、克隆、导入导出和来宾内自动托管本地程序型 MCP。

## Further Notes

三份规范之间的实现顺序由 tickets 管理。目标和协议接口通常先于共享 Box 生命周期、Guest Task Scope 和设备身份，审批和凭据交付可以在统一操作契约确定后分别实现。Scheduled Task 的操作权限由 Unified Approval 规范拥有唯一决策归属，Execution Targets 只描述目标执行能力，Credential Delivery 只描述凭据对 Scheduled Task 的限制。共享 Box、Task Scope 和清理回执的契约由 Execution Targets 规范及其 owner ticket 统一维护，其他规范不得复制或发明清理状态。规范拆分不改变 B3 已确认的产品边界。