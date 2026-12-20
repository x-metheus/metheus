# B3 Unified Approval

本规范定义 B3 的 Bot Approval Rule 和用户意图门禁。它是 [B3 BoxLite 执行架构总览](boxlite-b3-execution-architecture.md)的一部分，与 BoxLite 生命周期和 Credential Vault 解耦。

## Problem Statement

当前审批同时存在多种模式、双向规则、宿主专属凭据确认和独立操作例外。用户希望普通工作默认继续执行，只在 Bot 自主扩展并命中用户设置的黑名单规则时询问。新安装不应预填复杂规则，也不应通过旧配置迁移产生隐含权限。

一些操作始终需要确定性的执行条件，例如目标不可用、凭据不符合范围、Scheduled Task 禁止设备 Shell、接管暂停和结果未知。这些条件属于执行资格，不应被 Bot Approval Rule 或用户批准绕过。

## Solution

采用单一的 Bot Approval Rule 列表。规则描述 Bot 在用户明确指令之外自主扩展时需要询问的操作。规则为空时跳过审核模型，普通操作默认执行。明确用户意图覆盖普通子步骤，不因命中规则逐步重复询问。

删除、对外发送、发布、生产变更、跨设备传输、支付、购买、订阅和高风险凭据使用必须在用户指令中单独明确说明。这个用户意图门禁不新增隐藏黑名单，也不依赖规则列表是否为空。缺少明确说明或无法判断时先询问用户。

## User Stories

1. 作为用户，我希望新安装的 Bot Approval Rule 列表为空，以便系统不会预设复杂审批。
2. 作为用户，我希望普通工作默认允许，以便对话不会被重复确认打断。
3. 作为用户，我希望只有 Bot 自主扩展并命中规则时才触发规则审批，以便黑名单设置简单。
4. 作为用户，我希望规则为空时不调用审核模型，以便没有额外失败点和模型成本。
5. 作为用户，我希望规则存在但审核模型失败、超时或无法解析时看到确认请求，以便不确定结果不会被当成未命中。
6. 作为用户，我希望明确指令所需的普通子步骤属于同一意图，以便 Bot 可以连贯完成目标。
7. 作为用户，我希望高影响操作必须单独明确说明，以便系统不会从“完成目标需要”推断授权。
8. 作为用户，我希望无法判断某一步是否属于高影响操作时先被询问，以便边界不清时不会擅自继续。
9. 作为用户，我希望拒绝一个自主扩展只停止该扩展，以便无关的普通工作可以继续。
10. 作为用户，我希望批准不会授权切换目标、扩大文件范围、提高权限或降低任务要求。
11. 作为用户，我希望撤回指令可以使尚未派发的原操作失去依据，以便后续输入优先生效。
12. 作为用户，我希望结果未知的操作不会因为规则未命中而自动重放。
13. 作为用户，我希望跨设备传输、Workspace Link 和附件交付使用同一授权编排，以便不会出现隐含的审批例外。
14. 作为用户，我希望 Scheduled Task 继续遵守设备 Shell 和只读任务限制，以便定时任务不会获得交互式权限。
15. 作为维护者，我希望删除旧审批模式和字段，以便只维护一个审批模型。

## Implementation Decisions

### Rule Model

- Bot Approval Rule 是黑名单规则，表示 Bot 自主扩展时需要用户批准的操作。
- 新安装规则列表为空。删除 `Automatic Review`、`Run All`、`Allow Without Asking`、`Always Ask` 和旧双向规则，不转换旧设置。
- 规则为空时不调用审核模型，普通操作默认允许。规则存在时，明确未命中允许继续。命中、模型失败、超时、无法判断或响应无法解析都请求用户确认。
- 规则命中只覆盖展示给用户的操作范围、目标、字段和安全重试。批准不能授权换目标、扩大范围、提高权限、降低任务要求或启动新的任务链。

### User Intent and Deterministic Gates

- 明确用户意图优先于规则。完成该意图所需的普通子步骤不逐步重复审批。
- Bot 必须把自然语言意图和 Bot Card 回答转换为受来源约束的 `AuthorizationContext`。需要授权后续操作的 Card 必须提供版本化 `authorization_scope`，明确操作、资源或路径、目标和凭据范围。没有 scope 的 Card 只保存回答，不授权工具操作。Card Response 只能授权 Card 明确允许的操作和资源，不能扩大成全局授权。Daemon 验证来源、目标、资源、操作、凭据范围、修订和撤回状态，不解释自然语言。
- Card Response 的持久记录必须保留 Card ID、Response ID、来源消息、Bot、Conversation 或 Scheduled Task Run、原始 scope、目标、授权修订、凭据范围、过期或撤回状态、明确确认来源、已执行和未执行的操作及当前审批状态。提交回答时生成不可变 `AuthorizationContext`，恢复、重启和 retry 复用它，不重算或扩大授权。
- 操作超出 Card 或其他授权上下文时，Daemon 返回结构化范围错误或 `needs_user_intent`。Bot 负责向用户询问新的明确意图。这个结果不等同于 Bot Approval Rule 命中，也不调用审核模型。
- 高影响操作必须在用户指令中单独明确说明。它们属于 Bot 的用户意图处理门禁，不新增一套隐藏的可配置黑名单，也不在规则为空时调用审核模型。Bot 在规划和调用前负责询问，产品行为测试验证用户是否看到了询问。
- 缺少单独明确说明或无法判断是否明确说明时，Bot 先询问用户。不能以完成目标需要为理由执行。Daemon 只对结构化的跨设备传输、目标限制、Scheduled Task、Takeover、凭据资格和 `OutcomeUnknown` 执行硬门禁。
- 目标可用性、任务权限、Takeover 暂停、凭据资格、Scheduled Task 限制、撤回和冲突检查以及 `OutcomeUnknown` 人工确认独立于规则匹配。用户批准不能使禁止的操作变得可用。
- `WorkspaceAttach`、`WorkspaceLink`、跨设备传输和 MCP Tool Permission 通过统一授权编排。Scheduled Task Precheck 是独立的无模型变更检测和 Workspace 作用域检查，不属于 Bot Approval Rule 匹配。它们可以保留范围、目标和版本校验，但不保留旧的独立审批模式或凭据逐次审批开关。

### Scheduled Tasks

本节是 Scheduled Task 权限的唯一决策归属。Execution Targets 只负责执行已经通过本节检查的目标，Credential Delivery 只负责凭据交付限制。

- 普通 Scheduled Task 可以执行允许的文件操作，但设备 Shell 继续禁止。
- 只读 Scheduled Task 只能读取 Agent Workspace 和允许的只读服务，不得读取真实设备，也不得执行 Shell。
- Scheduled Shell 不得主动申请新的 Vault 凭据。Scheduled Browser 会话过期时只通知用户，不自动重新交付凭据。
- 已授权的定时 HTTP 规则仍受目标绑定、允许主机校验、SSRF 防护和统一规则编排约束。只读 Scheduled Task 的 HTTP 只允许 `GET` 和 `HEAD`。

### Persistence and Clean Break

- 审批设置使用新格式和新版本标识。旧审批配置、旧模式、旧字段和旧 problem/wire 类型不读取、不转换、不兼容。
- Card authorization 使用独立的新 clean-break schema 版本。旧 `card_responses`、缺少版本化 `authorization_scope` 或缺少不可变 `AuthorizationContext` 的记录被拒绝，不读取、不转换、不兼容。
- 发现旧审批或 Card authorization 状态时拒绝使用并保留原文件和 WAL，不静默删除或重写，不添加临时字段、内存状态或兼容迁移。
- 审批模块只判断是否询问。目标模块判断目标可用性，Vault 判断字段和版本资格，Execution 模块负责派发、清理和回执。

## Testing Decisions

- 测试从 Daemon 的统一审批入口验证规则为空、规则未命中、规则命中、审核模型失败、超时、无法判断、无法解析和拒绝。
- 验证明确用户意图覆盖普通子步骤，高影响操作缺少单独说明时由 Bot 询问，Card Response 的来源和授权范围在排队恢复、Daemon 重启和 retry 后保持不变。超出 Card 范围时返回结构化范围错误或 `needs_user_intent`，不把所有 Card 调用变成 hard gate。Daemon 测试只验证结构化硬门禁，产品行为测试验证语义询问。
- 验证目标关闭、Scheduled Task 设备 Shell、只读 Scheduled Task 设备读取、Takeover、凭据资格和 `OutcomeUnknown` 不受空规则影响。
- 验证 WorkspaceAttach、WorkspaceLink、跨设备传输和 MCP Tool Permission 进入统一授权编排，Scheduled Task Precheck 独立验证变更检测和 Workspace 作用域。
- 验证旧审批设置和旧 wire/problem 类型被拒绝，原状态保持不变。
- 验证无 `authorization_scope` 的 Card 不授权工具操作，版本化 scope 生成不可变 `AuthorizationContext`，Card/Response/来源/范围/目标/凭据/授权修订/过期撤回在恢复、重启和 retry 后保持不变。
- 验证超出 Card scope 返回 `needs_user_intent` 或结构化范围错误，不调用审核模型。验证高影响操作生成新的授权记录，不能继承 Card Response 的授权。验证旧 `card_responses` schema 被拒绝且数据库和 WAL 不变。

## Out of Scope

- 逐工具额外审批、软件商店、安装白名单、复杂网络策略、账户管理和新的定时任务例外。
- 让规则替代目标可用性、Vault 资格、Scheduled Task 限制或结果未知恢复。
- 旧审批模式兼容、旧设置迁移和旧配置转换。

## Further Notes

这个规范不决定具体审核模型实现。规则为空时不调用审核模型。高影响用户意图门禁和 Card 范围超限属于 Bot 的正常意图处理与结构化执行前检查，不应重新实现成第二套审批规则。Daemon 只验证 `AuthorizationContext`，不从自然语言猜测授权。该 Card 授权决策记录在 [ADR 0047](../agents/adr/0047-version-card-authorization-context.md)。