# 方案 B3 · 由 Agent Daemon 统一调度 Bot 电脑与真实设备

**设计方向已确认，尚未实现。** [ADR 0045](../agents/adr/0045-run-the-bot-computer-on-demand.md) 记录已确认的架构选择。原调研基于 Metheus `96f8d8a7`，本轮按 `f86e7463` 补充设备身份、附件和 Bot Library 约束。原始图形调研基于 BoxLite v0.17.0，镜像分发、启停与执行按 [v0.17.1 本地实验](boxlite-local-bundle.md)和[运行时源码](boxlite-idle-lifecycle.md)复核。[A/B 对比和来宾图形实测](boxlite-bot-computer.md)另见原调研。**不做旧版本或 Docker 部署兼容。** 下文的现有实现仅用于定位改动。具体目标名、附件交付流程、镜像打包和升级办法仍是提案。

**阅读索引**　[执行目标与 Shell 示例](#21-目标与执行位置) · [工具与设备](#31-目标工具与设备) · [工作区与传输](#32-工作区附件与跨设备协作) · [桌面与接管](#33-浏览器桌面和人工协作) · [审批与任务](#34-审批任务凭据与客户端) · [软件与网络](#软件安装与联网) · [Box 内使用 Vault](boxlite-vault.md) · [持久化与重启](#数据归属与持久化) · [回归验收](#6-实施顺序与回归验收)

## 1. 一个 daemon，一台 Bot 电脑，多台真实设备

**用户指明设备上的文件时，默认在该设备原地处理。用户没有指定设备、也没有设备相关上下文时，Bot 默认在自己的电脑上工作。** 一个 Agent Daemon 至多提供一台内置 Bot 电脑。安装时带上镜像，第一次需要 Linux 或用户点击唤醒时自动创建持久 Box，同时启动当前 Bot 的桌面。没有虚拟化能力时，聊天、调度、知识库与已授权的设备操作仍可用。

**B3 已确认。** Daemon 启动后本机设备直接可用，无需运行同机 Desktop。远程设备配对连接后默认可用。用户可以逐台关闭设备操作。所有工具统一遵循[默认允许、命中规则才询问](#34-审批任务凭据与客户端)的审批模型。Bot 始终只选择 Bot 电脑或一台真实设备。运行 daemon 的机器没有额外的 `host` 名称。详见[设备身份与去重](#设备身份与去重)。

### Bot 的工作边界

`read`、`edit`、`write`、`shell` 只有两类执行目标。每次调用显式选一个。以下约定适用于本地和远程部署，审批、执行、回执与恢复必须指向同一目标。

| 对象 | 可以做什么 | 不会因此获得什么权限 |
| --- | --- | --- |
| Bot 电脑（默认目标） | 文件工具访问 Agent Workspace。Shell、浏览器和桌面使用 Box 内的 Linux 环境 | 不能因为 Box 在某台机器上运行就访问那台机器的其余文件、程序或桌面 |
| 真实设备（用户指定的目标） | 按设备 ID、系统账户和授权执行本地文件操作或 Shell。本机走 daemon 的本机执行器，远程走配对会话 | 点名读取文件不授权在设备上运行脚本、传出文件或继续操作其他目录 |
| Daemon 宿主机（部署位置） | 承载 daemon、工作区和 BoxLite。获授权后以普通设备身份执行本机操作 | 本机默认可用不代表所有命令已获批，也不增加第三类执行目标 |
| Agent Workspace（存储位置） | 同一份工作文件由 daemon 管理，Box 运行时挂载到 `/workspace` | 不是第三个目标。读写工作区不开放宿主 Shell，也不把设备目录挂进 Box |

**执行位置与操作权限分别判断。** “分析 MacBook 下载目录里的报表”已选定 MacBook。读取、必要计算和生成的文件都留在 MacBook，结果摘要可以回复到会话。设备 Shell 仍受目标、任务范围和审批规则限制。指定文件不等于批准任意命令、安装依赖、覆盖原件或把原始文件复制到工作区。若用户另行指定计算或输出位置，按指定步骤核对传输授权。

**缺少能力就停在原目标。** 指定设备缺软件、设备离线、授权撤销或 Box 启动失败时，说明已完成步骤和缺少的条件。不得改用另一台机器、另一条设备通道或权限更宽的工具重试，也不静默交付缩水结果。Bot 可以建议使用另一台设备上的软件，待用户选择并授权后，按新目标发起新的操作。不得把发现某个应用当成使用该设备的许可。

**一条指令可以包含多步操作。** “从我的 Mac 读取订单，在你的电脑上汇总，再把结果放回 Mac”分成设备读取、授权交付选定内容、Box 计算、授权写回四步。每一步核对来源、目标、路径和允许的操作。最后一步若 Mac 离线，明确报告工作区中已有结果、尚未写回。不得在同名设备、宿主或另一个路径代写，也不重新计算已完成的步骤。

**目标随指令确定。** “这台电脑”指发出该条消息的设备。切换窗口、从别处批准、设备改名或重连都不能改变原目标。名称只用于选择，派发时核对设备 ID、账户和本次执行授权。无法核实发送设备时先询问。后续指令只继承明确且仍适用的上下文。

| 用户请求或情况 | 方案 B 的选择 |
| --- | --- |
| 「用 Python 汇总工作区里的订单」 | Bot 选择内置电脑。经授权后连同当前 Bot 的桌面一起唤醒，在 Box 内执行 Python |
| 从 MacBook 对远程 daemon 说「看看这台电脑上的下载目录」 | 目标是发送消息的 MacBook。服务器不会代查 |
| 从同一台 MacBook 说「检查 Linux Server 的磁盘空间」 | 如果 Linux Server 是 daemon 所在设备，按设备操作规则获准后由本机执行器直接查询。无需服务器 Desktop，也不启动 Box |
| 「分析 MacBook 下载目录中的报表」 | 只在 MacBook 处理，输出文件留在该设备。缺少可用工具时说明原因，不唤醒 Box 或复制原件 |
| 「处理这张图」，只有办公室电脑装了合适的软件 | 先尝试 Bot 电脑已有能力。需要借用办公室电脑时先征得同意，没有授权不调用该设备 |
| 「在办公室电脑上运行脚本」 | 只向用户指定且已授权的设备派发。设备离线时报告不可用 |
| 「找一下昨天保存的文件」，上下文中有多台可能的电脑 | 先确认文件在哪台电脑。默认工作位置不能消除来源歧义 |
| 内置电脑不可用或启动失败 | 说明缺少的能力。不得自动改到真实电脑或服务器执行 |

首期让 daemon 和 BoxLite 运行在**同一台机器**上。本地安装时这台机器是用户电脑，远程部署时是常开的服务器。两个场景共用相同的调度和挂载逻辑。首期保留一台逻辑 Bot 电脑，虚拟机关机只暂停需要 Linux 的能力。暂不做多虚拟机管理、跨服务器共享目录、双向同步和计算资源池。

```mermaid
flowchart TB
  U[Metheus Desktop · 本机回环或远程 HTTPS]
  subgraph H[用户电脑或云服务器]
    subgraph D[原生 Agent Daemon]
      A[对话、模型、记忆、调度与 MCP]
      T[统一执行入口 · 解析目标、审批、分发、回执]
      F[受限工作区文件操作]
      M[Bot 电脑管理 · 按需启停和连接]
      Dev[设备 · 同一身份与授权规则]
      Local[本机设备执行器]
      T -->|指定真实设备| Dev
      Dev <-->|已授权的本机账户| Local
      A --> T
      T -->|Bot 电脑的文件| F
      T -->|Bot 电脑的命令和屏幕| M
    end
    P[(私有数据库、配置与独立 Vault 密钥)]
    W[(一份 Agent Workspace)]
    R[BoxLite Runtime]
    subgraph V[一台 Linux 微型虚拟机]
      G[屏幕通道 · 按需适配]
      S[Shell、Python、uv 和已安装软件]
      E[Bot Screen Executor]
      B1[Bot A 桌面与 Chromium]
      B2[Bot B 桌面与 Chromium]
      R -->|SDK exec| S
      G <-->|执行器协议和私有 RFB| E
      E --> B1
      E --> B2
    end
    A <--> P
    F <--> W
    M --> R
    R -.->|启动、停止、恢复| V
    R <-->|受控会话| G
    W <-->|virtio-fs 挂载到 /workspace| V
  end
  U <-->|客户端认证与消息来源| A
  Dev <-->|设备 ID 与远程会话| X[远程设备执行器 · MacBook]
  Dev <-->|设备 ID 与远程会话| Y[远程设备执行器 · Windows]
```

### 共享范围与责任

共享来自同一份目录或同一个 Linux 环境。每种数据都有明确归属，无需为每个 Bot 复制环境、同步文件或合并登录状态。

| 范围 | 由谁管理 | 边界与验收场景 |
| --- | --- | --- |
| 工作文件 | daemon 管理一份 Agent Workspace，来宾挂载它 | A 生成的报表，B 可按工作区权限继续处理。来宾关机后 daemon 仍可读取同一文件 |
| 软件、系统设置、命令行登录 | 一个 Linux 用户环境 | A 安装在该环境中的工具，B 可直接使用。冲突的项目依赖使用项目自身的依赖管理方式 |
| 屏幕与浏览器会话 | 每个 Bot 独立桌面与 Chromium 配置 | 接管 A 时 B 可继续操作自己的桌面。共用 Linux 账户的 Shell 仍可能读取其他配置，不能承诺 Bot 间的系统级隔离 |
| 对话、按 Bot 保存的记忆、Bot Library | daemon 依现有权限管理 | 不挂载私有目录。共享工作区不会自动把文件收进其他 Bot 的资料库。已有 UserMemory 的共享范围保持不变 |
| 凭据与控制数据 | daemon 管理 Vault、数据库、配对及审批记录 | 来宾只获得获准使用的数据。不得挂载整个 Daemon Home |

### 软件安装与联网

**已确认。** 桌面、浏览器和日常命令共用来宾普通 Linux 用户。Bot 可以在 Box 内管理系统、安装系统软件、使用项目包管理器和修改配置。采用 Linux 原生权限与软件包管理，不增设软件商店、安装白名单或专用审批流程。沿用任务本身的操作规则。来宾管理权限止于 Box，真实设备、跨设备传输、用户接管和 [Vault 字段交付](boxlite-vault.md)各自的边界不变。

**来宾内允许免密 `sudo`。** Bot 日常以普通用户运行，按需管理来宾系统。免密提权不增加单独弹窗，也不能代替命令本身的审批。新镜像提供系统包管理器、Python、uv 和 Chromium，不受[旧镜像](../../deploy/agent-daemon/Dockerfile)移除 `apt` 的限制。[BoxLite 命令用户参数](https://github.com/boxlite-ai/boxlite/blob/v0.17.1/src/boxlite/src/litebox/exec.rs#L162-L170)可指定普通运行用户。具体镜像的提权、持久化和图形会话行为仍需实测。拥有管理员权限的 Bot 可能影响其他 Bot、已安装软件和共享工作区，不能承诺来宾内的进程或凭据相互隔离。

**默认联网。** 使用 BoxLite 自带的出站网络、NAT 和 DNS，允许访问公网。无需逐域名配置或额外代理。出站联网不发布入站端口。宿主管理服务仍须独立认证，不能把回环地址当作来宾无法访问的证明，详见[部署验证](#5-部署存储与升级)。

### 设备身份与去重

**为什么选择 B3。** 如果所有真实设备都依赖 Desktop，无界面服务器和 Desktop 退出后的本机无法工作。恢复独立 `host`（B2）又会让同一账户出现两条执行路径。B3 允许 daemon 直接执行获准的本机操作，本机与远程共用设备身份、授权、审批和回执规则。Local 与 Remote 只描述内部执行方式。

| 要区分的对象 | 身份与生命周期 |
| --- | --- |
| 客户端连接 | Desktop 独立认证，用于对话、审批、观看和标明消息来自哪里。新连接或凭据轮换不产生新的执行目标 |
| 目标设备 | 同一个 daemon 下，同一设备只登记一次。重启、升级、改名和断线重连不改变 ID。首版每台设备只提供一个执行账户 |
| 执行入口 | 每个设备 ID 同时最多一个有效入口。本机由 daemon 直接执行，同机 Desktop 不启动第二个执行器。远程设备绑定已认证的执行会话。入口不可用时不切换 |

**默认可用，按设备关闭。** 本机随 daemon 启动，无需向导或自配对。远程 Desktop 首次配对后随连接提供设备操作。每台设备只有一个“允许 Bot 操作此设备”开关，默认开启。关闭后拒绝该设备的新操作和待派发请求，保留客户端聊天、审批、观看和管理功能。重启、重连不重置选择。关闭本机操作不会关闭 daemon、Bot 电脑或受限工作区工具。关闭操作与撤销客户端配对是两个动作。

**首版账户取舍。** 本机只用 daemon 的运行账户，远端只用已配对 Desktop 的运行账户。没有账户选择器、用户切换或第二套授权。若服务器以 `metheus` 运行 daemon，同机以 `colin` 登录的 Desktop 可以聊天，但不能注册 `colin` 执行器。明确指定服务器上的 `/srv/reports` 可按 `metheus` 的权限处理。要求读取“我的下载目录”时若账户不同，说明限制，不能把 `metheus` 的家目录当成 `colin` 的目录。

**建议的注册与执行流程。**

1. Daemon 启动时创建或复用本机设备 ID，独占本机执行入口。已验证的同机 Desktop 直接关联此 ID。重复或并发连接不新增目标。名称、IP、回环地址和同名账户不能单独证明身份。身份不明时不自动合并或新增副本。
2. Desktop 独立认证，发送者与执行目标分别校验。退出客户端结束对应连接。只要 daemon 仍运行且本机操作未关闭，就能继续执行已获准的本机工作。远程设备失去原执行会话后不可用。
3. 派发前固定设备 ID、系统账户、授权和当前执行入口。本机核验本次 daemon 启动及本机授权，远程核验对应设备会话。审批模块只判断具体操作的授权，本机和远程执行器负责各自的交付与回执。当前[设备操作](../../apps/metheus/src-tauri/src/desktop_tools/executor.rs)和[本地工具](../../crates/local-tools/src/lib.rs)用于核对行为。同一请求只派发一次。入口失效后拒绝旧批准，已发出但缺少回执的操作标为结果未知。
4. 需要交互确认而无确认通道时，报告该操作不可用。首版沿用[定时任务权限](../../crates/daemon-core/src/execution_scope.rs)，本机和远程设备均不提供定时 Shell。指定设备的定时命令直接说明不支持，不改到 Box 执行。

**与现状的差距。** [本机 Desktop](../../apps/metheus/src-tauri/src/agent_daemon.rs) 已支持自动配对，但[配对码兑换](../../crates/daemon-core/src/store/devices.rs)每次成功都会生成新 UUID。[设备会话](../../crates/daemon-core/src/desktop_tools.rs)按 UUID 管理连接，无法合并两个不同 UUID。即使共用 UUID，后一次 `connect` 仍会替换前一条会话，两个执行器反复重连会相互挤掉。必须在注册时复用身份，并让[Desktop 执行器](../../apps/metheus/src-tauri/src/desktop_tools.rs)尊重本机唯一入口。只在界面按名称隐藏重复项仍可能重复派发。

**本机 Shell 的实际权限。** [现有本地命令工具](../../crates/local-tools/src/lib.rs)用进程的系统权限执行命令。`cwd` 只规定起始目录。以 daemon 账户运行的命令也可能读取该账户可读的 Daemon Home 文件。Box 的挂载边界只保护来宾路径。本机 Shell 审批必须说明实际账户和访问范围，不能承诺工作区隔离，也不能替用户切换到桌面登录账户。

**待验证。** [当前客户端](../../apps/metheus/src/components/AgentDesktop.tsx)根据连接是否就绪启用设备工具。需要验证已关闭的设备重连后不会被重新开启，以及如何跨平台确认同机身份、识别运行账户变化和处理凭据丢失。账户变化不得继承原操作批准。

## 2. 一套工具如何分发

### 2.1 目标与执行位置

| `target` | `read`、`edit`、`write` | `shell` | 是否启动 Box |
| --- | --- | --- | --- |
| `bot-computer`（拟新增） | daemon 以受限文件工具访问共享 Workspace，仅接受工作区相对路径 | 在指定 Linux 来宾中执行，默认目录 `/workspace/bots/<bot-id>/`，显式 `cwd` 限于工作区 | 文件操作不启动。获准的 Linux 命令一并唤醒 Box 和当前 Bot 的桌面 |
| 完整设备名 | 解析为唯一设备 ID，在该账户的本机执行器或已绑定的远程会话中操作 | 设备的原生 Shell，必须指定 `cwd`。Windows 用 PowerShell，macOS 和 Linux 用 POSIX Shell | 不启动，离线即报告设备不可用 |

**工作区是存储位置，BoxLite 是执行环境，二者都不增加用户要管理的电脑数。** `bot-computer` 文件工具即使由 daemon 在宿主上处理，也不获得任意宿主路径或宿主 Shell 权限。访问来宾系统目录和运行程序需要经过来宾操作授权。真实设备不因此获得 Bot 电脑专属的 Chromium、窗口查看或接管能力。

[ADR 0036](../agents/adr/0036-name-the-execution-target-in-every-operation.md) 描述现有部署。方案 B 依 [ADR 0045](../agents/adr/0045-run-the-bot-computer-on-demand.md) 将 [Bot 电脑](../../GLOSSARY.md#language)的身份与 daemon 所在机器分开。拒绝 `host`，不将其作为别名，也不把旧指令、审批或定时计划改写为任何新目标。

### 2.2 同一个 `shell` 的三次独立调用

以下仅展示路由相关参数。假设 daemon 在已授权的 MacBook 上运行，Office PC 已配对且在线，用户选定相应目标。实际调用沿用工具的用途、审批与超时字段。

| 用户意图 | `target` | `cwd` | `command` | 应观察到的结果 |
| --- | --- | --- | --- | --- |
| 在 Bot 自己的电脑分析工作区报告 | `bot-computer` | 省略 | `python3 analyze.py` | 确保 Box 与当前 Bot 桌面就绪，在 `/workspace/bots/<bot-id>/` 执行。宿主不启动 Python |
| 查看我的 MacBook 项目 | `Colin MacBook` | `~/Projects` | `ls` | Mac 本机执行器执行一次，无需启动同机 Desktop 或 Box |
| 查看办公室 Windows 电脑项目 | `Office PC` | `C:\Projects` | `Get-ChildItem` | 仅该 Windows 设备收到请求，在本机 PowerShell 执行 |

### 2.3 从一次调用到一份回执

```mermaid
sequenceDiagram
  participant A as Bot
  participant D as Agent Daemon
  participant W as 共享工作区
  participant B as BoxLite 本地 SDK
  participant L as 本机设备执行器
  participant P as 远程配对客户端
  A->>D: 同一套工具，携带明确目标
  D->>D: 校验参数和任务范围，解析并绑定目标
  D->>D: 核查来源、跨环境传输和操作审批
  alt Bot 电脑文件
    D->>W: 重新检查工作区身份和相对路径
    W-->>D: 文件结果
  else Bot 电脑 Shell
    D->>B: 首次创建或找回原电脑，核实身份并启动当前 Bot 的桌面
    D->>D: 复核权限、暂停状态和授权有效期
    D->>B: 派发一次命令
    B-->>D: 输出、退出状态或未决结果
  else 真实设备 · 本机
    D->>L: 核验本机设备 ID、账户和授权后直接执行一次
    L-->>D: 设备操作结果
  else 真实设备 · 远程
    D->>P: 仅发给审批时绑定的设备和会话
    P-->>D: 设备操作结果
  end
  D-->>A: 记录实际目标、执行结果和恢复依据
```

1. **先校验，再产生副作用。** 目标缺失、重名、未知、撤销、无权限或参数非法时不派发。定时任务禁止的设备操作在设备查询前拒绝。普通发现和模型探测不触发启动。明确的用户开屏动作可直接请求启动。
2. **区分电脑身份与启动实例。** 关机时仍有持久电脑 ID、工作区身份和配置版本，可据此审查冷启动请求。就绪后再绑定本次启动 ID。启动期间若发生电脑身份变化、授权变化或目录替换，拒绝旧调用。已发往某次启动的操作不得跨重启重放。真实设备核对稳定 ID 和原执行入口。本机 Desktop 登录或退出不改变本机入口。
3. **区分未派发与结果未知。** 前者能明确说明失败步骤，后者须核对回执或询问用户。命令、写入、点击、上传不能因收不到响应就再次派发。只读重试也要核实仍为同一目标和有效版本。

## 3. 现有功能逐项改动清单

**设计约束。** 对照现有实现与测试核实产品行为。首版不做旧接口兼容，不以复用既有代码为目标。按职责分开目标解析、审批、Vault 和实际执行，允许替换耦合的实现。下表的 **沿用** 仅表示产品行为不变，**调整** 表示改变职责或行为，**新增** 表示补齐能力，**暂缓** 表示首期不提供。最后一列是拟验收行为，现有测试只证明原路径。

### 3.1 目标、工具与设备

| 功能 | 当前支持与入口 | 方案 B 的改动 | 验收点 |
| --- | --- | --- | --- |
| 目标解析 | [Place / PlaceKind](../../crates/daemon-core/src/execution_target.rs) 只有 Host 和 Device | **调整** 仅保留 BotComputer 与 Device。`bot-computer` 是候选保留名 | 拒绝 `host`、空值、歧义、未知和已撤销目标。配对时拒绝保留名，防止旧目标误投同名设备 |
| 设备配对与在线状态 | [配对入口](../../apps/agent-daemon/src/api/pairing.rs)和[设备存储](../../crates/daemon-core/src/store/devices.rs)已保留 `host` | **调整** 分开客户端认证、设备登记和执行入口。已核实的同机同账户复用设备 ID，远程配对也要核实是否已登记 | 并发登录、重连、改名和升级均不重复注册。不同账户不自动合并。名称冲突时拒绝猜测 |
| 目标提示与工具发现 | [设备目录](../../crates/agent/src/agent/desktop_tools.rs)列出可用 `host` 和在线设备，[工具发现](../../crates/agent/src/agent/tool_discovery.rs)按能力过滤 | **调整** 移除 `host`，列出可按需创建或唤醒的 Bot 电脑与获授权的本机、远程设备，分别标明文件、命令、浏览器能力。更新工具描述和 `target` 参数说明 | 关机可发现，不误报在线。设备离线、电脑未配置、电脑已暂停能区分 |
| 统一分发 | [execution::run](../../crates/agent/src/agent/execution.rs)校验原目标后进入 `HostCall` 或 `run_device` | **调整** 统一描述[四类操作](../../crates/protocol/src/operation.rs)，根据已确认的目标和操作选择工作区、Box 或设备执行路径。移除 `HostCall` 对目标和审批的假设 | 两类目标共用审批、活动记录和结果处理，单次请求只到一处 |
| `read` | [文件工具](../../crates/agent/src/agent/host_tools/files.rs)支持工作区及设备读取 | **调整** 按工作区权限读取，支持行偏移、长度限制和读取记录 | Box 关闭仍能读。拒绝绝对宿主路径、越界和目录替换 |
| `edit` | 已支持按顺序匹配并替换文本 | **调整** 验证编辑内容并核对文件是否已变化 | 来宾或用户并发修改后，过期编辑不得覆盖新内容 |
| `write` | 已支持写入完整文本 | **调整** 新目标写入同一工作区，保留路径限制、审批和回执 | 结果在来宾 `/workspace` 可见。拒绝改投宿主其他目录 |
| `shell` | [Shell 工具](../../crates/agent/src/agent/host_tools/shell.rs)已支持宿主与设备 | **新增执行路径** 仅 Bot 电脑命令进入来宾。保留 `cwd`、超时、取消、输出裁剪、退出状态和错误归类 | 即使仅执行一条 Linux 命令也启动当前 Bot 的桌面。设备 Shell 不唤醒 Box。超时后确认命令是否停止，未确认则保留未决状态 |
| 真实设备四类操作 | [设备执行器](../../apps/metheus/src-tauri/src/desktop_tools/executor.rs)负责实际执行 | **调整** 共用操作与审核逻辑，本机直接执行，远程使用已认证会话。入口在派发前固定 | 没有 Desktop 的服务器经授权可执行。本机 Desktop 连接不能抢占本机执行器。任一入口失败不得改投另一入口或 Box |
| 旧宿主开关 | [`--host-tools`](../../apps/agent-daemon/README.md)控制宿主文件和 Shell，[工具注册](../../crates/agent/src/agent/host_tools.rs)依赖工作区 | **移除** 宿主执行入口及其开关。工作区读写独立于 Linux 启停 | 不能用配置恢复特殊的 `host` 权限。通过本机设备获得的 Shell 权限独立于 Box 启停 |

### 3.2 工作区、附件与跨设备协作

| 功能 | 当前支持与入口 | 方案 B 的改动 | 验收点 |
| --- | --- | --- | --- |
| Agent Workspace | [工作区路径](../../crates/daemon-core/src/workspace_path.rs)由 daemon 解析，容器内执行器使用同一目录 | **调整** 以宿主工作区为唯一文件来源，通过 [virtio-fs](https://github.com/boxlite-ai/boxlite/blob/v0.17.0/docs/guides/volumes.md) 仅挂载该目录到 `/workspace` | 双向可见，重启后保留。挂载失败拒绝相关来宾操作，不能悄悄创建第二份工作区 |
| 文件变更触发 | [文件监测](../../crates/daemon-core/src/file_changes.rs)观察工作区文件 | **调整** 继续监测宿主一侧，验证来宾写入、替换和删除能被识别 | 来宾修改能触发原计划，不能因反复挂载重复执行 |
| 任务预检 | [Precheck](../../crates/daemon-core/src/precheck.rs)当前使用 `Host + Read` 和工作区审批 | **调整** 绑定计划保存的工作区身份，独立检查工作区读权限。保留原文件与受限表达式检查 | VM 关机仍可预检；不因此开放宿主 Shell 或越权读取设备 |
| 对话输入附件 | [附件处理](../../crates/agent/src/agent/attachments.rs)由 daemon 管理，附件进入相应 Bot Library | **沿用** 接收、检索与展示。**调整** 需交给 Linux 处理时才按授权把选定文件复制到工作区，提示其他 Bot 可见 | 上传或检索不写工作区。拒绝交付不留下副本。编辑副本不改变原附件，来宾看不到 Library 私有目录 |
| 回复附件 `attach_images` | [当前实现](../../crates/agent/src/agent/reply_files.rs)从工作区暂存，批准并发布后形成 Library Snapshot | **调整** 按批核对发布范围和审批规则，保留格式、大小、数量限制 | 关机仍能附上合规 CSV、PDF、XLSX 或图片。修改工作区原件不会改变已发布的快照 |
| Workspace Link | [链接检查](../../crates/daemon-core/src/store/knowledge/links.rs)绑定工作区根身份及相对路径，[关联测试](../../apps/agent-daemon/tests/conversation/library_tools.rs)覆盖持续授权 | **沿用** daemon 按 [ADR 0043](../agents/adr/0043-share-local-embedding-and-isolate-knowledge-rag.md) 追踪明确授权的文件。挂载和开关机不改变链接身份 | 关机后编辑已关联的订单表仍能更新索引，不唤醒 VM。替换宿主工作区根、删除文件或撤销授权时断开链接，不自动改绑同名文件 |
| 跨环境传输同意 | [传输检查](../../crates/agent/src/agent/desktop_tools/transfer.rs)已有 Workspace、Computer 和具体设备三类来源 | **调整** 按操作和目标显式分类。工作区文件归 Workspace，屏幕、浏览器和来宾 Shell 归 Computer，设备按 ID 区分。保留已观察来源和失败记录 | 不能用「非设备即工作区」推断来源。设备读失败后禁止向其他目标写入，传输和操作分别检查适用范围与询问规则，不重复询问同一次操作 |
| Bot 默认目录 | 工作区由所有 Bot 共享 | **新增** 每个 Bot 使用 `bots/<bot-id>/` 作为默认工作目录。只挂载整个 Workspace 一次 | 两个 Bot 默认生成同名文件互不覆盖。改名后目录不变。双方仍可依权限使用同一项目文件 |
| 设备上的其他目录 | 设备工具按请求处理本地文件 | **沿用** 通过指定设备读写。取消额外目录挂载和挂载管理界面 | 同机与远程设备遵守同一规则。设备离线时，Linux 无法借挂载继续访问其文件 |
| 跨机器持续共享 | 现有跨环境审批和工具操作不提供透明同步 | **暂缓** 双向目录同步、网络文件系统和通用二进制复制。首期只组合当前工具能读写的内容 | 不承诺离线同步，也不把设备路径当作服务器路径 |

**路径约定（建议）。** 文件工具和回执统一使用工作区根相对路径，例如 `bots/<bot-id>/report.csv`。工具提示提供当前 Bot 的默认目录。省略 `cwd` 时 Shell 在该目录运行，显式 `cwd` 使用工作区根相对路径，例如 `projects/demo`。下载保留 `Downloads/<bot-id>/`。所有路径共用一个根，目录名只用于组织文件，不提供隐私隔离。

**工作区的授权边界。** 读写挂载让来宾命令能够修改工作区内的文件。批准一条 Shell 命令不会使内部每次文件写入都经过 `write` 审批。启用电脑时必须说明这一点。默认 Workspace 即使位于 `~/.metheus/workspace`，也只共享这个子目录。工作区里的文件可由来宾修改，宿主读取时重新校验路径、链接、内容与版本，不直接执行其中的脚本。

**跨目标示例。** 用户明确要求“从 Mac 把 CSV 交给你的电脑计算，再把结果保存到办公室的 Windows 电脑”。从已配对 Mac 的项目目录读取获准的小型 CSV，经传输同意写入共享工作区，随后在 Bot 电脑运行 Python，再经授权把结果文本写到已配对 Windows 设备。每一步独立绑定目标和回执。任一来源读取失败都应中止依赖该来源的后续传输。已共享文件只省去物理复制，审批依据仍包括内容来源和用途。

### 3.3 浏览器、桌面和人工协作

**右侧抽屉只区分使用中与休眠。** Bot 使用 Box 时，桌面随之启动。即使只执行 Shell，抽屉也预览该 Bot 的桌面，不增加「后台运行」状态。缩略图显示实际桌面，命令的文本输出仍由任务记录呈现。

- 当前 Bot 正在使用电脑或用户主动唤醒时，显示其缩略图，可进入观看。被动预览不触发开机、观看、接管或保活。
- 当前 Bot 未使用电脑时，清空预览，显示「休眠」和「唤醒」。A 正在工作时 B 仍可休眠。B 唤醒时复用同一台 Box，只打开 B 自己的桌面。

切换 Bot、连接或屏幕版本时丢弃旧帧。休眠只描述当前 Bot，不能据此推断虚拟机已停机或内存已保存。加载、失败、禁用和接管提示沿用原有处理，不额外维护一套运行状态。

[BotDetails](../../apps/metheus/src/components/BotDetails.tsx) 已挂载 [BotScreen](../../apps/metheus/src/components/BotScreen.tsx)。现有预览循环要求 `open && active`，被动探测到 `active` 仍不会取图。改为根据当前 Bot 的电脑使用情况取图，包括在 Box 内执行命令，空闲、切换或抽屉隐藏时停止。只读探测和取图不能隐式走 `open`。保留[执行器](../../apps/bot-screen-executor/src/linux/session.rs)对缩略图不更新 `last_used` 的行为。

现有 [Bot 电脑工具](../../crates/agent/src/agent/bot_computer.rs)绑定当前 Bot 的屏幕。[浏览器工具](../../crates/agent/src/agent/bot_computer/browser.rs)下表省略公共前缀 `bot_computer_browser_`。这些工具仍专属于当前 Bot，首期不扩展到本机或远程设备。

| 功能 | 当前行为 | 方案 B 的改动 | 验收点 |
| --- | --- | --- | --- |
| 能力探测与缩略图 | [发现逻辑](../../crates/agent/src/agent/bot_computer/discovery.rs)依赖在线执行器，截图还要求视觉模型 | **调整** 关机时只报告配置和可唤醒状态，启动后重新探测。区分休眠、故障、权限关闭和接管暂停 | 打开侧栏、查询能力、后台刷新均不开机。旧缩略图不能作为实时观察 |
| 用户打开屏幕 | [屏幕 API](../../apps/agent-daemon/src/api/computer.rs)为当前 Bot 开屏 | **调整** 明确开屏时先唤醒电脑，再为该 Bot 启动桌面。保留多 Bot 并发和独立 Chromium 配置 | 同时打开三屏只启动一台 VM，关闭一屏不影响其余两屏 |
| `bot_computer_windows`、`bot_computer_screenshot` | 经审批查看窗口标题或截屏 | **调整** 经执行器会话传递，按电脑实例、Bot 和屏幕版本复核，沿用模型输入限制 | 普通探测不创建屏幕，迟到的观察结果不得进入后续上下文 |
| `pages`、`read` | 列举页面、读取结构化内容 | **沿用** 页面和账户校验。**调整** 只对现有会话执行读操作 | 页面已丢失时报告状态，不能因只读检查自动导航或重放登录 |
| `open` | 打开或导航到指定页面 | **调整** 首次获准导航可唤醒电脑和浏览器。就绪后复核目标与权限 | 导航已派发但结果未知时先检查，不自动重复 |
| `click`、`fill` | 使用已观察的页面控件，检查会话和账户 | **调整** 单次控件绑定来宾启动实例，按统一规则判断是否询问 | 重启或交还后重新观察，旧控件无效 |
| 浏览器使用 Vault 登录 | [普通网页读取](../../apps/bot-screen-executor/src/linux/browser/read.js)遇到密码页会转人工，普通 `fill` 禁止凭据 | **新增** 专用[浏览器登录操作](boxlite-vault.md#浏览器登录)。绑定真实站点、Bot、账户与当前表单。允许浏览器持久保存登录态 | 密码不进入模型和普通文本工具。换页、接管、网站不符时阻止旧操作。多因素验证交给用户，提交结果未知不重放 |
| `download` | 文件进入工作区 `Downloads/<bot-id>/` | **调整** 写入来宾 `/workspace/Downloads/<bot-id>/`，回传工作区相对路径 | daemon 可直接读取已完成文件。下载期间不回收，未完成文件不能当作结果 |
| `upload` | 从工作区选取经检查的文件 | **调整** 对同一工作区对象复核路径、版本、大小、账户和传输授权 | 拒绝目录外路径及审批后被替换的文件 |
| 观看与输入 | [viewer](../../crates/daemon-core/src/bot_computer/viewer.rs)直连私有 RFB Unix 套接字，daemon [过滤输入](../../crates/daemon-core/src/bot_computer/rfb.rs) | **新增传输** 在来宾打开套接字并按租约转发，daemon 保留鉴权和过滤。沿用客户端 [noVNC 通道](../../apps/metheus/src/lib/screenChannel.ts) | 只看不暂停，只有接管者能输入。无公开 VNC 端口，客户端不连接 BoxLite |
| 接管与交还 | [控制权管理](../../crates/daemon-core/src/bot_computer/control.rs)要求确认停止，断线保持暂停 | **调整** 覆盖同一 Bot 的电脑操作、来宾命令与父子任务。未确认停止前禁止交付输入，交还后重新观察 | 不影响其他 Bot。旧连接、旧帧、旧控制授权均不能跨重连生效 |
| `bot_computer_request_help` | [求助流程](../../crates/agent/src/agent/bot_computer/help.rs)在会话中等待人工协作 | **沿用** 会话时间线、接受、取消、交还。**调整** 求助绑定电脑与屏幕版本 | 求助未结束时保留电脑，屏幕换代后旧求助无权控制新屏幕 |

### 3.4 审批、任务、凭据与客户端

**已确认采用黑名单模式。** [ADR 0046](../agents/adr/0046-ask-only-when-an-approval-rule-matches.md) 规定所有工具使用同一份“以下自主操作需要我的批准”规则。明确的用户意图及完成目标所必需的普通子步骤优先于规则命中。删除、对外发送、发布、生产变更、跨设备传输、支付、订阅和高风险凭据使用等高影响操作，必须由用户单独明确说明。删除白名单、“全部运行”、`Automatic Review`、`Allow Without Asking` 和 `Always Ask` 的旧实现方案，不做旧设置转换。新安装为空。新工具自动适用同一模型。

1. **检查能否执行。** 目标不明确先澄清。用户已撤回指令、设备已关闭、任务权限不足、凭据绑定不符或正在接管时，停止或等待相应条件恢复。结果未知的操作不得自动重放。规则为空也不能绕过这些条件。
2. **判断是否询问。** 先判断操作是否属于当前用户的明确意图，或是否是完成该意图所必需的普通子步骤。高影响操作不因必要性自动进入意图范围，必须在用户指令中单独出现。用户明确说明的高影响操作与普通意图步骤一样直接进入派发前复核。其他超出明确意图的操作才进入规则匹配。无法判断某个步骤是否高影响时，先询问用户，可以继续执行不依赖该步骤的普通工作。规则列表为空时跳过审核模型并执行自主扩展。列表非空时，审核模型只根据操作、目标、用途和必要上下文判断匹配，不接触凭据密值。明确未命中自动执行。命中规则、模型无法判断、调用失败或结果无法解析时请求用户确认。一次决定覆盖本次操作，执行器不得自设另一套审批模式。
3. **派发前复核。** 目标、操作内容、规则版本、授权和后续指令仍须有效。修改规则后旧决定失效。审批以 daemon 能看见的工具操作为单位。允许 Shell 运行脚本后无法逐条拦截它在 Box 内的文件或网络操作，免密 `sudo` 也不提供这种保证。

例如，只有“删除真实设备上的文件前询问”一条规则时，读取 Mac 上的报表无需询问，删除 Mac 上的原件需要询问。用户明确要求删除该原件时，删除属于明确高影响意图，直接进入执行条件检查。用户只要求清理项目时，Bot 自行选择并删除文件属于自主扩展，命中规则后询问。Mac 已关闭设备操作时两者都不可执行。该规则不直接覆盖 Box 内删除临时文件。

**对照现状。** [设置界面](../../apps/metheus/src/components/settings/BotPermissions.tsx)有两种模式及两类规则。[存储](../../crates/daemon-core/src/store/approvals.rs#L170-L192)在同一 daemon 下使用一份带版本的设置。B3 使用同一份需要询问的规则列表，界面只编辑这些条件。原有[浏览器强制确认](../../crates/daemon-core/src/bot_computer/approval.rs)、[附件、链接和传输审批](../../crates/daemon-core/src/approvals.rs)需要按新模型重写操作资格和询问时机，不能把旧的强制询问机制保留下来。

规则列表不预填默认项目。[Vault](boxlite-vault.md#一次操作只作一次审批决定)使用同一列表，不再拥有独立的“每次使用审批”开关。明确的用户意图及完成目标所必需的普通子步骤优先于命中规则。规则列表为空和审核模型无法判断是两种不同情况，前者直接执行自主扩展，后者询问用户。

| 功能 | 当前支持与入口 | 方案 B 的改动 | 验收点 |
| --- | --- | --- | --- |
| Bot 审批规则 | [审批决策](../../crates/daemon-core/src/approvals.rs)及[审核输入](../../crates/agent/src/agent/approvals.rs)当前区分模式和两类规则 | **调整** 删除旧模式、双向规则及兼容转换，只保存一份需要批准的规则列表。所有工具统一匹配 | 新安装为空。空列表不调用审核模型。明确用户意图及普通必要子步骤直接执行。自主扩展明确未命中自动执行，命中、模型失败或无法判断都询问一次。规则、工作区或目标变化使旧决定失效 |
| 正常定时任务 | [调度权限](../../crates/daemon-core/src/execution_scope.rs)禁止配对设备 Shell，设备文件有单独检查 | **调整** 定时 Shell 仅支持 Bot 电脑，沿用普通计划审批，获准后可唤醒 Box 执行无凭据命令。本机和远程设备继续禁止定时 Shell。保留[设备文件与传输审批](../../apps/agent-daemon/tests/conversation/scheduled_tasks/discovery.rs) | 不增加设备定时授权选项。指定真实设备的命令直接拒绝，计划不能改投别处或继承旧宿主授权 |
| 只读任务与子任务 | [权限继承](../../crates/agent/src/agent/execution_permissions.rs)约束四类操作并另行过滤浏览器工具 | **调整** 四类操作对新目标仅允许授权的工作区 `read`，原结构化页面只读规则保留，禁止通过子任务提升权限 | 不允许 Shell、写文件、导航或设备读写。没有现成页面时报告不可检查 |
| Bot 电脑使用 Vault | [现有 Shell 凭据](../../crates/agent/src/agent/host_tools/credentials.rs)使用句柄、字段并创建逐次人工审批 | **新增** 支持 Shell 与浏览器分别使用选定的 Vault 字段。审批模块按统一规则列表判断，传输细节由执行模块处理。见[交付方案](boxlite-vault.md) | 不挂载 Vault，不将密值放入工作区或 Box 持久配置。定时 Shell 不带凭据。交付结果未知不重放 |
| 真实设备使用凭据 | [设备凭据](../../apps/metheus/src-tauri/src/desktop_tools/credentials.rs)有设备端确认和传输条件 | **沿用** 远程下发须满足可信 HTTPS 与原设备端确认。本机同样不自动获准，缺少受支持的凭据交付或确认通道时拒绝。移除宿主 Shell 凭据入口 | 设备默认启用不免除凭据授权，不能借 Box 下发到设备 |
| 模型、对话、记忆、任务调度 | [原生 daemon](../../apps/agent-daemon/README.md)负责持久化和模型请求 | **沿用** 常驻 daemon 处理。VM 生命周期不能控制核心服务 | 未安装 BoxLite 或电脑故障时仍可聊天，电脑任务单独报告阻塞 |
| 搜索、网页抓取、HTTP 请求 | [搜索](../../crates/agent/src/agent/web_search.rs)、[抓取](../../crates/agent/src/agent/web_fetch.rs)、[HTTP](../../crates/agent/src/agent/http_request.rs)有各自的网络和授权路径 | **沿用** daemon 发起，按原生环境核验代理、地址可达性和凭据范围 | 不唤醒 Box，不借 HTTP 调用来宾或宿主管理端口 |
| MCP 注册、发现、调用和 OAuth | [MCP 客户端](../../crates/daemon-core/src/mcp/client/http.rs)使用 Streamable HTTP | **沿用** daemon 管理现有连接与权限。**暂缓** 新增来宾内自动托管的本地程序型 MCP | 按 daemon 实际运行位置解析 `localhost`。未配置来宾 MCP 时不能在宿主自动启动程序 |
| 活动记录、取消和恢复 | [运行恢复](../../crates/daemon-core/src/store/recovery/dispatch.rs)跟踪派发和副作用 | **调整** 记录目标类型、稳定身份、执行实例、调用与回执的关联，按调用取消 | 单次取消不终止其他 Bot。结果未知时不能盲目重跑，日志不得存放凭据 |
| 客户端配对、审批与屏幕入口 | [连接管理](../../apps/metheus/src-tauri/src/connection_ipc.rs)、[审批展示](../../apps/metheus/src/lib/approvalDisplay.ts)与[屏幕组件](../../apps/metheus/src/components/BotScreen.tsx) | **调整** 客户端认证与执行设备登记分离。显示执行位置、正在启动、可唤醒、已暂停和失败原因。**新增** 私有附件交付到共享工作区时提示可见范围 | 用户不必选择虚拟机实例，能分辨操作会修改哪台机器。目标未知时不能显示成宿主 |

## 4. 运行时与故障处理

### SDK 管理同一台持久电脑

本机和远程部署都由 daemon 调用**同机的本地 SDK**。客户端通过 HTTPS 连接云端 daemon，仍然走该服务器的本地 SDK。BoxLite REST 是另一种后端。[自动停机的后端差异](boxlite-idle-lifecycle.md#哪些服务会自动停机)解释了为什么选择本地 SDK 后仍需要 daemon 判断空闲。首次启动需要基础镜像，之后保留同一台电脑和可写盘。使用本地 OCI 目录时，重启也需要原镜像目录。

| 动作 | BoxLite v0.17.1 本地 Rust SDK 与 daemon 的职责 |
| --- | --- |
| 安装与创建 | 安装 daemon 时准备本地 OCI 镜像。首次需要 Linux 或用户首次唤醒时自动 `runtime.create`，固定运行时数据目录，保存完整 `litebox.id()`。设置 `auto_delete = Some(0)`、`detach = false`，不传 `auto_stop`。省略保留策略会回落到默认自动删除。[上游选项](https://github.com/boxlite-ai/boxlite/blob/v0.17.1/src/boxlite/src/runtime/options.rs#L424-L463) |
| 日常唤醒与关机 | 本地 SDK 不支持自动空闲停机。`stop()` 释放运行资源并使[原句柄失效](https://github.com/boxlite-ai/boxlite/blob/v0.17.1/src/boxlite/src/litebox/box_impl.rs#L383-L408)。下次 `runtime.get(box_id)`，核对完整 ID 后用新句柄 `start()`。磁盘保留，内存、未保存的编辑和运行中的程序不恢复 |
| daemon 重启 | 使用原 `home_dir`，通过 `runtime.get(box_id)` 找回实例并比对完整 ID。缺失或不一致时报告不可用，保留关联供排查。禁止用 `get_or_create` 在恢复时新建空白电脑。[恢复测试](https://github.com/boxlite-ai/boxlite/blob/v0.17.0/src/boxlite/tests/lifecycle.rs#L490-L537) · [查找接口](https://github.com/boxlite-ai/boxlite/blob/v0.17.0/src/boxlite/src/runtime/core.rs#L344-L368) |
| 更新 SDK 或 Metheus | 沿用原有电脑关联，不触发重建。新版本无法打开原盘时报告失败，保护原数据。更换基础镜像需要另行设计软件与配置保留策略 |
| 首版范围 | 支持创建、启动、停止、重启、恢复原实例和查看状态。暂缓重建系统、快照、克隆、导入导出及多台电脑管理。停机、更新或故障都不导致自动删除或重建 |

### 执行与恢复边界

**统一启动。** 所有获准的 Box 操作共用一次准备流程。首次创建持久 Box，以后只找回原实例。启动或复用 Box 后确保当前 Bot 的桌面就绪，再执行命令或图形操作。无需预先打开所有 Bot 的桌面。依赖旧屏幕版本的输入必须重新核验。聊天、工作区文件、资料库、本机与远程设备操作、能力探测和缩略图刷新都不触发开机。

**Box 内的命令统一使用 SDK。** 前台与后台任务共用 `exec`，daemon 持有执行对象，关联 Bot、任务、启动实例和执行 ID，持续消费输出并等待退出。后台任务须明确请求，用户可查看和停止，正常退出或确认终止才解除占用。取消后等待结果，失联标为未决。

**普通任务结束或取消时清理相关进程。** Box 内的普通任务要等必要工作完成，清理该任务启动的剩余进程后才能报告结束。生成报表的启动程序先退出时，应等待写报表的子进程完成。取消时停止该任务及其派生程序。不得影响共享桌面、其他 Bot 的工作或真实设备上的程序。只有用户明确要求持续运行的服务才作为可查看、可停止的后台任务保留。无法确认清理结果时标为未决，不宣告成功或释放空闲占用。

v0.17.1 的[宿主信号请求](https://github.com/boxlite-ai/boxlite/blob/v0.17.1/src/boxlite/src/portal/interfaces/exec.rs#L322-L329)明确设置 `process_group: false`，只发给主进程。[KVM 实测](boxlite-local-bundle.md#主进程退出后子进程仍能写盘)中，普通退出和 `kill()` 后执行 ID 均已消失，子进程仍在随后写盘。先验证来宾原生的进程组或任务作用域能否满足清理要求。未证实前不得承诺整棵进程树已停止，也不得因这次取消直接交付接管输入。

**恢复只核实原任务。** 使用 SDK 的 [executions.list/get](https://github.com/boxlite-ai/boxlite/blob/v0.17.1/src/boxlite/src/litebox/executions.rs#L10-L39) 查询仍在运行的会话、按 ID 找回控制句柄。查询不会启动 Box，恢复输出需单独 `attach`。列表包括主进程且不保存已结束的执行，不能用列表非空判断忙碌，也不能把任务消失当作成功。daemon 只需维护现有任务与 SDK 执行的对应及回执，不另建进程轮询服务。

**屏幕执行与传输分离。** 来宾负责桌面与浏览器操作，daemon 负责核实目标、接管与审批。对照[当前执行器](../../crates/daemon-core/src/bot_computer/executor.rs)、[屏幕协议](../../crates/bot-screen-protocol/src/lib.rs)与[浏览器策略](../../apps/bot-screen-executor/README.md)验证功能。先验证 SDK [执行对象的标准流](https://github.com/boxlite-ai/boxlite/blob/v0.17.1/src/boxlite/src/litebox/exec.rs#L303-L339)能否承载控制消息，不要求旧协议互通。单独核验[观看端依赖的 Unix 套接字](../../crates/daemon-core/src/bot_computer/viewer.rs)，该套接字路径只在来宾内有效。若私有 RFB 或执行器会话还需要来宾转发，只补这部分。来宾不再实现另一套命令调度、配对、审批或密钥管理。

| 情况 | 处理原则 |
| --- | --- |
| 首次启用与冷启动 | 核验已安装的本地镜像、磁盘、权限和挂载。按需启动后核对执行器、电脑实例和工作区。多个请求共用一次启动 |
| 空闲回收 | 共用一台 Box，所有 Bot 的最后一项实际工作结束后开始 15 分钟倒计时。执行、托管后台任务、下载、活动桌面、观看、求助、接管或未决操作仍在时不关机。普通系统服务和缩略图不算工作。停止前复核占用并确认数据落盘 |
| 屏幕与整机 | [屏幕执行器](../../apps/bot-screen-executor/src/linux/dispatch.rs)已有独立的 900 秒屏幕回收策略。空闲但尚未回收的桌面不延长整机倒计时。当前 Bot 的 Box 任务仍在执行时复用屏幕占用机制，不能在长命令期间单独回收其桌面。两个计时并行，避免先等屏幕回收再等 15 分钟。新工作取消待执行的停机，已进入停止阶段则等结束后取新句柄 |
| daemon 退出 | 电脑跟随 daemon 生命周期，禁用脱离运行。正常退出先停止接收新工作、核对在途任务并调用运行时关闭，保留磁盘。后台模式只关客户端时 daemon 仍运行。异常退出后重新核对原实例和未决任务，不把关机前的进程视为仍在运行 |
| 接管时命令还在运行 | 拦截同一 Bot 新操作，核对现有命令和派生进程能否停止。无法证明停止时不授予输入。不得通过切换目标绕过暂停 |
| 客户端断线 | 后台模式的 daemon 照常调度。撤销输入权限并保留暂停，重新接管需新授权，用户明确交还后才能恢复 |
| 来宾崩溃或失联 | daemon 保留对话和调度，电脑操作报告不可用或结果未知。恢复原电脑时丢弃旧启动实例的观察、输入和未决授权，不创建空白电脑冒充恢复 |
| daemon 重启 | 恢复持久电脑关联、任务和暂停记录，对照实际 Box 状态后重连。避免两个进程同时写盘或重复启动，旧控制权失效 |

**退出时限。** [daemon 的停机预算](../../crates/daemon-core/src/shutdown.rs)从首次退出请求起共 5 秒，[现有关闭路径](../../apps/agent-daemon/src/main.rs)让 HTTP 与执行器共享截止时间。上游 [runtime.shutdown(None)](https://github.com/boxlite-ai/boxlite/blob/v0.17.1/src/boxlite/src/runtime/core.rs#L419-L454)默认等待 10 秒。集成时必须传入剩余预算内的显式超时，并给核对和落盘留出时间。用[现有受控退出测试](../../apps/agent-daemon/tests/instance.rs)增加后台任务、阻塞退出和下次启动核对的用例。未确认停止时保留未决状态，禁止自动重放。

```mermaid
sequenceDiagram
  participant C as 已配对客户端
  participant D as 宿主 daemon
  participant G as 来宾内屏幕执行器
  C->>D: 请求接管 Bot A
  D->>D: 暂停该 Bot 新操作和观察
  D->>G: 停止该 Bot 的在途自动化
  alt 已确认停止且版本匹配
    G-->>D: 返回停止证据
    D-->>C: 授予本次连接的控制权
    C->>D: 键盘、指针、剪贴板
    D->>G: 校验控制权并过滤输入
    C->>D: 显式交还
    D->>G: 释放输入，刷新屏幕版本
    G-->>D: 返回新状态
    D->>D: 重新观察后核对未完成步骤
  else 超时、断线或实例已变更
    D-->>C: 不授予输入，维持暂停
  end
```

接管验收以 [ADR 0034](../agents/adr/0034-pause-bot-computer-automation-during-takeover.md)、[ADR 0035](../agents/adr/0035-record-computer-help-requests-in-the-conversation-timeline.md) 和 [ADR 0038](../agents/adr/0038-stream-bot-screens-over-vnc.md) 为准。共享同一 Linux 账户的多个 Bot 仍能接触共同文件和浏览器配置，多屏不提供租户隔离。

## 5. 部署、存储与升级

### 本地和远程使用同一个分发模块

**已确认的部署顺序。** 首先在具备 KVM 的 Linux 本机和远程服务器验证同机部署，再验证 Apple Silicon macOS。Windows 单独验证 WSL2 与虚拟化条件。统一交付原生 daemon 和匹配版本的客户端，不提供 Docker 部署、旧协议适配、旧数据导入或双版本回退。三端免装 Docker 是长期目标，无虚拟化能力时仍可独立运行 daemon 和使用已授权设备。

| 部署 | 安装和启动 | 可以直接挂载的目录 |
| --- | --- | --- |
| 本地桌面 | Desktop 管理原生 daemon，沿用[后台、随应用和手动模式](../agents/adr/0026-local-daemon-lifecycle-modes.md)。daemon 按需管理同机 Box | 仅本机 Agent Workspace。其他文件通过获授权的本机执行器访问，同机 Desktop 不注册第二个入口 |
| 远程单机 | 在一台具备 KVM 的 Linux 服务器以专用非特权账户运行 daemon，建议由 systemd 托管。客户端经 HTTPS 配对并连接 daemon | 仅服务器上的 Agent Workspace。服务器文件经获授权的本机执行器访问，家中电脑上的文件经远程设备会话访问 |

启用 Bot 电脑时使用 daemon 管理的工作区。没有额外的目录选择或共享设置。首次启用使用独立数据目录。遇到不支持的旧数据或协议时明确报错，不覆盖、删除或自动导入已有数据。

**镜像随 daemon 安装。** CI 构建匹配的 OCI 镜像，安装器校验后展开到按摘要区分的稳定目录，使用 BoxLite 的本地加载能力。安装不需要启动 VM。升级保留已绑定的原目录。当前更新器只接收 daemon 与记忆模型，并有 1 GiB 限制，归档形式需结合完整产物测量确定。见[分发约束与实测](boxlite-local-bundle.md)。用户无需安装 Docker。[BoxLite 平台要求](https://github.com/boxlite-ai/boxlite/blob/v0.17.0/docs/getting-started/README.md)支持 Apple Silicon macOS 12+ 和可访问 KVM 的 Linux x86_64、ARM64。Windows 官方路径依赖支持 KVM 的 WSL2，Intel Mac 缺少原生支持。原生 daemon 可以单独提供聊天；无法本地开机时可连接已部署的云端 daemon。三端本地免配置启动仍未实现。

云端先验证 KVM、DNS、沙箱、出站和资源限额，再为原生 daemon 配置 TLS、`pair-device` 和受限的远程监听。只提供配对入口，例如 HTTPS 8766。8765 管理口、BoxLite 管理、VNC 和浏览器调试接口保持私有。按[上游网络文档](https://github.com/boxlite-ai/boxlite/blob/v0.17.1/docs/guides/networking.md#L254-L275)，空 `allow_net` 允许来宾经 `host.boxlite.internal` 访问宿主回环服务。验证管理口仍要求独立认证，记录云元数据与内网实际可达范围。首版不承诺仅能访问公网。

### 数据归属与持久化

| 数据 | 方案 B 保存位置 | 普通关机和重启 |
| --- | --- | --- |
| 对话、记忆、任务、审批、配对和电脑 ID | 宿主 Daemon Home | 保留数据和目标身份，启动实例相关的授权重新核验 |
| Vault 密钥和控制凭据 | 宿主受限位置，密钥与数据库分别备份 | 不随镜像、工作区或来宾快照分发 |
| Bot Library 与 Workspace Link | daemon 管理每个 Bot 的私有资料、快照、索引和链接授权 | 保留私有资料与快照，工作区根身份已改变的链接须重新授权 |
| 工作文件与 `Downloads/<bot-id>/` | 宿主唯一 Workspace，挂载至 `/workspace` | 关机后仍能读取，工作文件独立于来宾系统盘 |
| 浏览器与命令行登录 | 来宾持久磁盘，Chromium 按 Bot 保存配置，命令行程序共享 Linux 账户 | 允许软件保存登录态。Vault 删除或轮换不保证既有会话退出，网站会话仍可能过期 |
| Linux、工具和手动安装的软件 | 版本化系统镜像和可写磁盘 | 原盘重启保留已安装软件和设置，不恢复运行中的进程 |

**持久化验收。** 在测试电脑安装一个镜像中没有的程序，保存命令行配置、浏览器配置和工作文件。分别执行空闲关机再唤醒、daemon 正常退出再启动，验证完整 Box ID、安装的软件和配置未变，关机期间工作区可读。再模拟原 Box 查找失败，确认没有创建新实例、覆盖关联或重放命令。

### 后续分离部署的限制

```mermaid
flowchart LR
  U[客户端] <-->|配对连接| D[原生 daemon]
  subgraph Node[独立 KVM 节点]
    R[BoxLite Server]
    P[私有转发程序候选]
    G[Box 内来宾代理]
    V[(节点工作卷)]
    R -.->|启停| G
    P <--> G
    G <--> V
  end
  D <-->|加密管理请求| R
  D <-->|经认证的双向流| P
```

v0.17.0 的[自托管路由表](https://github.com/boxlite-ai/boxlite/blob/v0.17.0/src/cli/src/commands/serve/mod.rs#L2010-L2246)有启停、命令、文件和卷接口，未发现 [REST 客户端请求](https://github.com/boxlite-ai/boxlite/blob/v0.17.0/src/boxlite/src/rest/client.rs#L750-L787)的 `/boxes/{id}/network/tunnel`。[SDK 隧道](https://github.com/boxlite-ai/boxlite/blob/v0.17.0/src/boxlite/src/rest/litebox.rs#L822-L859)面向来宾 IP 的服务端口，不能直接连接私有 RFB Unix 套接字。先验证选定后端能否建立可撤销的双向私有流，再决定是否需要节点转发程序。跨节点还需处理断线、回执、节点与磁盘绑定。多租户服务另需数据隔离、配额和调度，均不列入首期。

## 6. 实施顺序与回归验收

先在一台支持 KVM 的 Linux 机器用临时数据验证。本表按现有测试入口列出要补的行为，不能把当前通过的测试算作 B 已通过。

| 顺序 | 要扩展的现有入口 | 新的通过条件 |
| --- | --- | --- |
| 1. 目标与权限 | [目标解析](../../crates/daemon-core/src/execution_target.rs)、[设备调用](../../apps/agent-daemon/tests/conversation/desktop_tools.rs)、[宿主调用](../../apps/agent-daemon/tests/conversation/host_tools.rs) | 同一工具准确选择 Bot 电脑或指定真实设备。缺目标、重名、撤销、旧会话、传入 `host` 和非法 `cwd` 均无副作用。`host` 不出现在工具目录，也没有启用开关 |
| 1a. 原地处理与跨设备对照 | [设备操作测试](../../apps/agent-daemon/tests/conversation/desktop_tools.rs)、[跨环境审批](../../apps/agent-daemon/tests/conversation/graphical/routing.rs) | 指定 Mac 文件时，读取、计算、输出都指向同一设备，Box 不启动。明确要求交给 Bot 电脑才走传输。拒绝授权、缺软件、旧会话、同名设备或离线时不换目标、不降级，原任务不自动重放 |
| 1b. 设备登记与执行去重 | [登记与撤销](../../crates/daemon-core/src/store/devices.rs)、[设备会话与重连](../../apps/agent-daemon/tests/conversation/desktop_tools.rs)、[本机配对](../../apps/metheus/src-tauri/src/agent_daemon.rs) | 同机同账户并发配对、客户端重启、重复登录、改名后仍只有一个设备 ID、一个有效执行器。执行期间 Desktop 重连不抢占会话、不打断任务，一条写入只发生一次。本机 Desktop 退出后仍可按授权执行。关闭设备操作后重连不恢复，仍能聊天。其他账户登录不新增本机入口，不继承授权或替换用户目录。重名不合并 |
| 1c. 统一询问规则 | [普通操作](../../apps/agent-daemon/tests/conversation/host_tools.rs)、[浏览器](../../apps/agent-daemon/tests/conversation/graphical/browser.rs)、[跨目标](../../apps/agent-daemon/tests/conversation/graphical/routing.rs) | 对文件、Shell、浏览器、HTTP、MCP 和传输分别覆盖空列表、无匹配、多条匹配、拒绝、审核中修改规则和撤回指令。设备关闭、任务受限或暂停时不能因无规则而派发 |
| 1c. 用户意图与高影响操作 | [意图审核测试](../../apps/agent-daemon/tests/conversation/host_tools.rs)、[跨目标测试](../../apps/agent-daemon/tests/conversation/graphical/routing.rs) | 明确普通子步骤直接执行。删除、对外发送、发布、生产变更、跨设备传输、支付、订阅和高风险凭据使用必须在用户指令中单独出现。无法判断影响时先询问，独立普通工作可以继续 |
| 1d. 统一询问规则 | [普通操作](../../apps/agent-daemon/tests/conversation/host_tools.rs)、[浏览器](../../apps/agent-daemon/tests/conversation/graphical/browser.rs)、[跨目标](../../apps/agent-daemon/tests/conversation/graphical/routing.rs) | 对文件、Shell、浏览器、HTTP、MCP 和传输覆盖空列表、无匹配、多条匹配、模型失败、拒绝、规则修改和撤回指令。设备关闭、任务受限或暂停时不能因无规则而派发 |
| 2. 文件与命令 | [分发测试](../../crates/agent/src/agent/execution/tests.rs)、[跨环境审批](../../apps/agent-daemon/tests/conversation/graphical/routing.rs)、[设备凭据](../../apps/agent-daemon/tests/conversation/desktop_tools/credentials.rs)、[宿主凭据](../../apps/agent-daemon/tests/conversation/host_tools/credentials.rs) | 关机可读写共享文件。不同 Bot 默认目录不冲突，设备目录不挂载。仅来宾命令唤醒原 Box，设备命令不唤醒。覆盖传输拒绝、挂载替换、超时、凭据拒绝和未知结果 |
| 2a. 资料库与持续授权 | [资料库工具测试](../../apps/agent-daemon/tests/conversation/library_tools.rs) | 收到附件默认只入私有资料库，交付获准后仅复制选定文件。设备写回失败时不改投其他机器。关机后原件变化只更新获准的链接，已发布快照保持原样。重启来宾不重复收录。切换工作区根后旧链接断开 |
| 2b. 抽屉与空闲回收 | [抽屉测试](../../apps/metheus/tests/scheduled-tasks-language.test.tsx)、[屏幕回收测试](../../apps/bot-screen-executor/tests/graphical.rs) | A 只跑 Shell 也能看到 A 的桌面，B 休眠无图。切换 Bot 不串帧。点击唤醒只开当前屏，预览不保活。验证 15 分钟边界上的新任务和后台任务完成 |
| 2c. 软件与网络 | [镜像与启停实验](boxlite-local-bundle.md) | 普通用户启动桌面与 Shell，能在 Box 内安装系统软件及项目依赖。重启保留软件，另一 Bot 可使用共享软件。公网与 DNS 可用，安装不修改真实设备的系统环境 |
| 2d. Box 内使用 Vault | [凭据交付验收](boxlite-vault.md#验收建议) | 以合成值验证审批匹配、过期与轮换、交付中断、清理、脱敏和未知结果不重放。HTTP 主机绑定和设备身份校验不变 |
| 3. 屏幕与浏览器 | [能力发现](../../apps/agent-daemon/tests/conversation/bot_computer.rs)、[浏览器](../../apps/agent-daemon/tests/conversation/graphical/browser.rs)、[交还](../../apps/agent-daemon/tests/conversation/browser_control.rs)、[接管](../../apps/agent-daemon/tests/conversation/computer_control.rs)、[求助](../../apps/agent-daemon/tests/conversation/help.rs) | 无副作用探测、并发开屏、下载后同一文件可读、断线仍暂停、迟到输入失效、交还后不重复提交 |
| 4. 后台任务与恢复 | [任务发现](../../apps/agent-daemon/tests/conversation/scheduled_tasks/discovery.rs)、[预检](../../crates/daemon-core/src/precheck.rs)、[恢复回执](../../crates/daemon-core/src/store/recovery/tests.rs) | 只读预检不启动 Box。普通定时命令能按审批唤醒 Bot 电脑。指定本机或远端的定时 Shell 均被拒绝且不唤醒 Box。任务在途不误关机，重启不重放 |
| 4a. 任务结束与取消 | [派生进程实验](boxlite-local-bundle.md#主进程退出后子进程仍能写盘) | 覆盖主进程先退出、取消时子进程仍在写盘和执行失联。确认普通任务结束后不再写盘，其他 Bot 与明确保留的后台服务继续工作。清理未确认时阻止空闲关机和接管输入 |
| 5. 客户端与部署 | [客户端启动](../../apps/metheus/src-tauri/src/agent_daemon.rs)、原生 daemon 与 SDK 端到端验收 | 本机和云服务器分别验证安装、配对、原盘重启、实例缺失、拒绝不支持的版本以及缺少虚拟化时的行为。记录冷启动、空闲内存、输入延迟、回收后物理内存及后台唤醒，不以配置值推断实耗 |

**仍需验证。** [原实验](boxlite-bot-computer.md#实测记录)覆盖 Linux Box 内图形执行器和基础挂载、网络。三轮图形测试分别为 45/45、44/45、45/45，接管恢复有一次偶发失败。实验宿主在默认 DNS 下曾出现 Box 异常退出。外置 daemon 调度、共享工作区审批、完整接管和远程节点均未端到端验证。[v0.17.1 最小镜像实验](boxlite-local-bundle.md)已验证本地镜像路径、停机、重新获取句柄、异步命令和运行时重启。仍须验证完整镜像、进程树清理、抽屉自动预览和多 Bot 空闲判断。
