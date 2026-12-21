# B3 Credential Delivery

本规范定义 B3 的 Credential Vault、Shell 凭据交付、浏览器登录、Target Device 凭据和 Ephemeral Secret。它是 [B3 BoxLite 执行架构总览](boxlite-b3-execution-architecture.md)的一部分，与统一审批共享操作契约。

## Problem Statement

Bot 需要在 Bot Computer 内使用命令行登录和浏览器登录状态。Vault 必须留在 Agent Daemon，不能把数据库、解密密钥或整套凭据挂载给 Box。凭据交付还必须避免进入命令文本、普通环境变量、Workspace、持久配置、模型上下文、日志和回执。

当前 Shell 凭据审批与宿主目标绑定，浏览器普通填充不能安全处理密码、验证码和多因素认证。B3 需要一个统一的交付边界，同时允许应用在 Box 内保留已经建立的登录状态。

## Solution

Credential Vault 继续由 Agent Daemon 管理。Vault 负责条目、字段、版本、主机绑定和交付资格。统一审批模块决定是否询问，执行器负责把选定字段交给一次绑定的 Shell、浏览器或 Target Device 操作。

Shell 使用专用内存交付路径。浏览器使用专用登录操作，密码不经过普通页面填充。验证码、多因素认证和人机验证交给用户 Takeover。应用可以保存登录状态，但 Vault 删除或轮换不能承诺已经保存的会话和副本立即失效。

## User Stories

1. 作为用户，我希望 Vault 数据库和解密密钥始终留在 Daemon，以便 Box 不能整体读取凭据。
2. 作为用户，我希望 Shell 凭据只交给指定的一次操作，以便秘密不会被其他目标或任务复用。
3. 作为用户，我希望凭据不出现在命令文本、参数、普通环境变量、Workspace、持久配置、模型上下文、日志和回执中。
4. 作为用户，我希望凭据交付绑定 Bot、目标、字段、版本和接收方，以便字段范围明确。
5. 作为用户，我希望命令输出在展示和记录前脱敏，以便秘密不会通过回执泄露。
6. 作为用户，我希望浏览器登录使用专用操作，以便密码不经过普通 `fill`、剪贴板或页面摘要。
7. 作为用户，我希望验证码、多因素认证和人机验证通过 Takeover 由我完成。
8. 作为用户，我希望浏览器和命令行程序可以保存登录状态，以便之后的工作不必重复登录。
9. 作为用户，我希望 Vault 条目轮换后新操作使用新版本，以便旧字段不会继续被交付。
10. 作为用户，我希望一次性秘密只驻内存并自动过期，以便它不会变成持久凭据。
11. 作为用户，我希望 Target Device 凭据使用统一审批和设备受信通道，以便本机和远程路径不会拥有隐藏的独立审批。
12. 作为用户，我希望 Scheduled Shell 不能主动申请新的 Vault 凭据，以便无人值守任务不会扩大秘密范围。
13. 作为用户，我希望定时浏览器会话过期时收到通知，以便系统不会自动重新登录。
14. 作为用户，我希望登录失败时不会自动切换到其他凭据，以便账户选择保持明确。

## Implementation Decisions

### Vault Boundary

- Credential Vault、数据库和解密密钥始终留在 Daemon。Box 不挂载 Vault，也不获取 Vault 的整体读取能力。
- Bot 通过不透明的 Credential Request 引用条目，不能从句柄直接取得密码。Vault 负责保存条目、字段、版本、主机绑定和交付资格。Vault 不拥有独立的“每次使用审批”开关。
- 统一审批模块根据操作、目标、Bot、用户意图和 Bot Approval Rule 决定是否询问。Vault 只判断字段和版本是否符合交付资格。
- Vault 删除或轮换只阻止后续交付。已经保存的命令行副本、浏览器 Profile 和网站会话可能继续存在。

### Shell Delivery

- Shell 凭据交付绑定操作 ID、Bot、目标、字段集合、凭据版本和受信接收方。Guest Task Scope 是 Bot Computer Shell 任务的受信接收方，Daemon 不把秘密直接交给普通 execution 或命令进程。
- 凭据值通过专用内存路径交付给 Task Scope，再由 Task Scope 在受控的任务范围内提供给获准接收程序。禁止通过命令文本、命令参数、普通环境变量、BoxLite `secrets`、持久化 SDK 配置、Workspace、持久 Shell 配置、普通模型上下文、日志或回执传递。交付通道必须支持无参数、无普通环境变量、无共享 Workspace 落盘和退出清理。不满足这些能力时报告凭据交付不可用。
- 交付输出先脱敏，再裁剪、展示和记录。接收程序可能复制秘密，这是共享 Linux 用户环境的已披露边界。
- 交付开始后失去回执时标记可能已交付。Task Scope 清理未确认前不再次交付，也不自动重放。
- Scheduled Shell 不得主动申请新的 Vault 凭据。已有登录状态可以继续由程序使用，但不能由定时任务请求新字段。

### Browser Login

- 首版只支持来源可核实、同源 HTTPS 的标准登录表单。
- 页面文本不能产生授权。填写和提交属于同一次登录操作，不能顺带授权购买、第三方应用或账户修改。
- 填写前和提交前复核页面来源、目标字段、凭据版本、Bot、Box 启动实例和 Takeover 状态。
- 密码不经过普通 `fill`、模型参数、剪贴板、页面摘要、日志或回执。验证码、多因素认证、硬件密钥和人机验证交给 Takeover。
- 提交后重新观察登录状态和实际账户。凭据被拒绝时不自动改用其他条目。
- 浏览器可以保存登录状态。密码、验证码和敏感页面内容不能通过缩略图、截屏、页面摘要或回执泄露。登录期间若无法保证预览或截屏遮罩，暂停相关画面更新并显式报告限制。
- Scheduled Browser 会话过期时只通知用户，不自动发起新的凭据交付。

### Target Device and Ephemeral Secret

- Target Device 凭据使用同一 Vault 资格、统一审批判断和设备已有的受信执行通道。不恢复宿主专属审批，也不增加独立本地确认模型。
- 执行通道不满足凭据交付条件时报告不可用并停止操作，不改投 Bot Computer 或其他设备。
- 用户一次性提供但不保存到 Vault 的 Ephemeral Secret 只驻内存，绑定来源 Conversation 轮次或 Scheduled Task Run，硬 TTL 为 10 分钟。它不能写入 Box、Workspace、日志或持久化配置。

### Scheduled HTTP

- 已授权的定时 HTTP 规则使用统一 Bot Approval Rule、目标绑定、允许主机校验和 SSRF 防护。
- 只读 Scheduled Task 的 HTTP 只允许 `GET` 和 `HEAD`。
- 删除旧的 Vault `require_approval_on_use` 语义。定时 HTTP 的授权不能通过旧字段绕过统一审批和目标条件。

### Clean Break

- 新版本不兼容旧 Vault schema、旧凭据审批字段、旧宿主交付协议和旧凭据环境变量接口。
- 不迁移旧 Vault 配置，不提供旧字段回退，不把 Vault 数据库或解密密钥复制到 Box。
- 旧格式被拒绝时保留原文件，不能静默删除、重写或把旧字段猜测成新字段。

## Testing Decisions

- 使用合成秘密验证字段和版本绑定、主机绑定、目标绑定、Task Scope 受信接收方、过期、轮换、取消、断线和结果未知。
- 检查秘密不会出现在命令参数、普通环境变量、BoxLite 配置、Workspace、日志、模型输入、回执和普通测试快照。
- 验证输出先脱敏再裁剪和展示，覆盖跨块输出、截断、启动失败、超时、取消、Task Scope 失联和清理回执缺失。
- 验证浏览器标准表单、网站不匹配、页面替换、账户切换、提交失败、验证码、多因素认证、Takeover、登录状态保存、会话过期通知，以及登录期间缩略图和截屏暂停或遮罩。
- 验证 Target Device 通过统一 Vault 和审批路径交付，错误时不改投其他目标。
- 验证 Scheduled Shell 不得申请新凭据，Scheduled Browser 过期只通知，定时 HTTP 受主机、SSRF 和方法限制约束。
- 验证 Ephemeral Secret 的 10 分钟 TTL、来源绑定、取消、Daemon 重启和 Box 重启。秘密不得落盘。
- 验证旧 Vault schema、旧审批字段和旧传输协议被拒绝且原文件保持不变。

## Out of Scope

- Vault 删除或轮换后撤回应用已经保存的会话和副本。
- 自动处理验证码、多因素认证、人机验证和硬件密钥。
- Scheduled Task 主动申请新 Vault 凭据或自动重新登录浏览器。
- 把完整 Vault、Provider、MCP 或搜索基础设施密钥挂载到 Box。
- 旧凭据协议、旧环境变量接口、旧审批设置和旧 Vault schema 迁移。

## Further Notes

BoxLite `secrets` 面向指定 HTTPS 请求头替换，不能作为一次性 Shell 或浏览器凭据交付协议。共享 Linux 用户和免密 `sudo` 意味着接收秘密的程序可能保存、复制或发送秘密。Metheus 只能保证交付边界和自身日志、配置及回执不主动保存秘密。