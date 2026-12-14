# Metheus 的 Bot 远程电脑与容器化部署调研

> **已被替代，仅作历史记录。** 这里描述的官方容器、共享浏览器登录、Python 执行器、屏幕上限和 JPEG 推流已由 [#420](https://github.com/x-metheus/metheus/issues/420) 以及 [ADR 0036](../agents/adr/0036-name-the-execution-target-in-every-operation.md)、[ADR 0037](../agents/adr/0037-allow-plain-http-on-private-networks.md)、[ADR 0038](../agents/adr/0038-stream-bot-screens-over-vnc.md) 取代。现行定义以 [GLOSSARY](../../GLOSSARY.md) 和上述 ADR 为准。下文的实验数据仍可参考。

调研于 2026-12-12，关联[产品规格 #392](https://github.com/x-metheus/metheus/issues/392)。仓库引用已按 `3eade6b4` 复核。以下产品范围包含已确认的服务运行、并发和接管规则。已在临时 Linux 容器实测共享浏览器双输出、独立桌面、Cua Driver 与 Linux 原生操作、沙箱和重建持久化。真人通过 Metheus 客户端的完整接管仍需验证。

**结论**　同一台 Bot 电脑上的软件、文件、用户配置和登录供所有 Bot 使用。每个 Bot 必须能同时操作自己的屏幕。建议同一官方容器内每个活跃 Bot 使用独立显示服务、会话总线和桌面执行进程。原生浏览器独立运行已通过双向接管，但登录各自维护。一个有界面的 Chromium 实例配两块显示输出会串焦点，拦住另一方的窗口也违反独立工作要求。后续实验把同一无头 Chromium 的页面分别呈现到独立桌面，同时通过共享登录和基本并发操作。此方案需要自建浏览器界面，未覆盖完整桌面浏览器功能。

## 已确认的产品范围

Metheus 提供一个由用户自行部署的官方容器，内含 Agent Daemon 和 [Bot 电脑（Bot Computer）](../../GLOSSARY.md)。把运行环境放进容器，macOS、Windows 和 Linux 上的客户端就能使用一致的图形环境，无需在各自的系统上配置自动化工具。

| 选择 | 范围 |
| --- | --- |
| 能力归属 | 只有官方容器提供 Bot 电脑。连接普通本地或远程 daemon 时，客户端保留置灰的桌面入口，Bot 不收到容器桌面提示词或工具。已配对设备能力继续按原有规则工作 |
| 默认环境 | 图形桌面、Chromium、命令行、mise、uv 和由 uv 管理的 Python。首版不预装供用户和 Bot 运行脚本的 Node.js 或 npm，额外工具按需安装 |
| 屏幕和数据 | 一个容器里有一台 Bot 电脑。每个 Bot 有独立屏幕（Bot Screen），可以并行工作。共享安装的软件、用户配置、工作文件、命令行工具登录和网站允许共享的浏览器登录。桌面交互彼此独立。分屏不提供账号隔离 |
| 并发与接管 | 同一 Bot 可同时操作多个窗口。观看不中断工作。用户明确接管后，该 Bot 在所有窗口和任务中的电脑操作和观察都要暂停，直到用户明确交还。见 [ADR 0034](../agents/adr/0034-pause-bot-computer-automation-during-takeover.md) |
| 用户入口 | 当前 Bot 的右侧抽屉（Drawer）提供桌面入口和预览，点击可在接近全屏的对话框（Dialog）中查看和接管。用户可随时进入已有 Bot 的屏幕，没有单独的用户桌面 |
| 可用范围 | 官方容器内所有 Bot 默认可用，无需逐个启用。定时任务也可以使用 Bot 电脑，仍受各自的执行权限和审批范围约束 |
| 自动化 | Bot 根据任务自动选用可用的 MCP、HTTP、脚本、浏览器自动化或通用图形操作。需要操作电脑且用户未指定执行位置时，优先使用 Bot 电脑。遇到需要人工处理的步骤，可主动请求接管 |
| 操作说明 | 容器随附操作说明，由 daemon 按环境和当前工作需要提供上下文。首版不引入独立的 Skill 产品概念、安装流程或管理界面 |
| 模型兼容 | 支持纯文本模型。支持工具调用的文本模型可以操作结构化网页、文件和命令行。依赖截图判断的 GUI 操作只提供给支持视觉输入的模型。用户观看与接管不受模型视觉能力限制 |
| 操作权限 | 用户和 Bot 均为普通用户，无 sudo 权限。可在用户目录内安装工具，系统级变更由部署者从容器外处理 |
| 客户端 | 当前使用 macOS、Windows、Linux 上的 Tauri 桌面客户端，后续支持手机端。Metheus 不提供 Web 客户端 |
| 运行服务 | 首版允许 Bot 通过命令行在容器内启动和运行服务，沿用现有命令审批规则。将应用接入 Metheus 客户端留待以后版本讨论，具体形式未定 |

### 三个执行位置

| 用户意图 | 执行位置 | 能力和授权 |
| --- | --- | --- |
| 「在我的 Mac mini 上找合同」「读取这台电脑的下载目录」 | 已配对的 **Target Device**，其中「这台电脑」指发送消息的设备 | 沿用 `desktop_read`、`desktop_edit`、`desktop_write`、`desktop_shell` 和目标设备上的本地确认。无论 daemon 在本机、远程服务器还是官方容器中，路由语义一致 |
| 「在 Agent Workspace 里处理这份文件」 | daemon 主机上的 **Agent Workspace** | 原有 `read`、`edit`、`write`、`shell` 受工作区配置及审批控制。保持原有启用条件 |
| 「在 Bot 电脑里打开浏览器」「在你的屏幕上演示」 | 官方容器中的 **Bot Computer** 及当前 **Bot Screen** | 使用容器内的浏览器、桌面和命令行。操作范围绑定当前 Bot，用户可以观看和接管 |

**先确定目标，再选工具。** 同一台物理机器可以既运行 daemon 又是已配对设备。用户从本机连接部署在本机的官方容器，也依然有两个不同的桌面。不要用 daemon 的地址、主机系统、工作区开关或是否已配对来推断容器能力。

- 指定了设备、目录或执行环境时，保持目标不变。设备离线、审批被拒、容器故障时报告原目标的状态，不能换到另一台电脑重试。
- 在官方容器中，「帮我打开浏览器查订单」默认使用 Bot 电脑。「在这台电脑上查订单」仍指发送消息的设备。涉及本机文件、已有账号或多个可能的目标且含义不清时，先澄清。已配对设备工具目前支持文件和命令操作，未提供通用的本机屏幕流和键鼠接口。
- 定时任务可在对应 Bot 的屏幕上操作。遇到验证码或人工确认时，在会话中发出接管请求，等待用户处理。不得因此转向已配对的用户设备，或绕过[只读任务的工具限制](../../crates/agent/src/agent/execution_permissions.rs#L20)。
- 混合请求要逐步区分来源和去向。例如「把这台电脑的合同上传到 Bot 电脑里的供应商网站」需要分别确认设备上的文件访问、跨环境传输和网站提交。设备文件不会自动出现在容器里。

### 客户端与后台执行

1. **默认后台工作**。Bot 操作电脑时不自动打开抽屉或对话框，不在聊天记录中插入实时截图。用户不观看时，客户端无需订阅桌面帧。Bot 仍可按任务需要观察页面或屏幕。
2. **右侧抽屉**。入口位于抽屉内。建议在抽屉内展示当前屏幕的状态和低频缩略图。打开抽屉查看其他内容时，不应仅为生成缩略图启动空闲桌面。连接普通 daemon 时，桌面区域可见但禁用，说明需要连接官方容器。这个状态不影响用户设备上的已有操作。
3. **近全屏对话框**。用户点开预览后查看同一块屏幕的实时画面，默认只读。显式接管后才发送键鼠输入。单纯关闭观看不会中断 Bot。切换 Bot、切换 daemon 或设备授权失效时，断开原画面和输入，清空旧帧。
4. **请求接管**。例如网站要求扫码时，Bot 暂停相关步骤并在会话中说明原因，用户选择「打开并接管」或「取消任务」。用户交还后重新观察并继续。等待接管时不用强制弹出桌面。

[现有桌面端](../../apps/metheus/src/components/AgentDesktop.tsx#L395)已在聊天右侧渲染[定时任务面板](../../apps/metheus/src/components/ScheduledTasks.tsx#L51)，[附件预览](../../apps/metheus/src/components/AgentAttachmentPreview.tsx#L88)已有 Dialog 用法。可以参考现有交互，电脑入口放在右侧抽屉内部。

### 屏幕生命周期和控制权

- **按需启动**。创建 Bot 时不启动桌面。Bot 首次需要图形操作或用户打开该 Bot 的屏幕时启动。纯命令行任务可以直接运行。
- **空闲回收**。没有占用屏幕的任务、观看者或接管者时开始计时。默认连续空闲 **15 分钟**后释放桌面资源，时长可配置。保留文件、浏览器资料和配置。观看、接管或运行图形任务期间不回收。
- **后台任务**。允许长期运行的后台程序。独立于图形桌面的进程随屏幕回收继续运行。持续依赖 GUI 的任务保持对应屏幕活跃。容器重启后不承诺自动恢复这些进程。
- **并发上限**。同时运行的屏幕数可配置。达到上限时优先回收空闲屏幕。没有可回收的屏幕时，新的屏幕请求排队，现有屏幕上的工作继续。默认并发数留待实测。
- **观看**不影响任务。切换到任一已有 Bot 后，可以从右侧抽屉打开它的屏幕。
- **并发**。同一个 Bot 可同时处理不同窗口，仅协调争用同一页面或焦点的步骤。不同 Bot 必须可以同时打字、移动鼠标、打开弹窗、使用剪贴板和接受接管。禁止抢走对方输入、串画面或为了保护一方而让另一方等待。
- **接管**。用户明确接管后，停止被接管 Bot 的所有电脑操作和观察，覆盖全部窗口、子任务和定时任务。即使后台操作无需焦点也要停。用户独占这块屏幕的键鼠。其他 Bot 继续独立工作，不能抢走用户的输入。
- **关闭与交还**。仅观看时关闭对话框，Bot 继续工作。接管后关闭对话框、切换 Bot 或意外断线，原 Bot 保持暂停，抽屉持续显示「等待交还」，可重新进入或明确交还控制权。关闭画面本身不会触发交还或开始空闲回收。交还后该 Bot 重新读取界面，核对账号和已完成的步骤，再继续操作。

例如，用户接管采购 Bot 并切换了供应商账号，报销 Bot 正在另一块屏幕下载账单。共享登录态可能导致后者的下次请求使用新账号。建议每个 Bot 在提交或下载前核对目标账号，发现不一致时只让受影响的操作等待确认。

### 软件安装和审批

用户与 Bot 具备相同的普通用户权限。审批决定 Bot 何时需要先问用户。批准操作不会给进程提权。

| Bot 发起的操作 | 审批规则 |
| --- | --- |
| 在项目虚拟环境安装 Python 依赖、安装项目本地 npm 依赖、为当前项目安装运行时 | 沿用现有命令审批机制 |
| 为整个桌面账号安装或切换默认运行时，例如 `mise use -g node@lts` | 先取得用户明确批准，在普通用户可写的目录内执行，可能影响其他 Bot |
| 安装系统应用、修改系统配置 | Bot 说明需求并请求确认。需要管理员权限的步骤由部署者从容器外完成，客户端不提供提权入口 |

项目本地的 npm 规则只在用户已安装对应工具链时适用。

### 共享应用和命令行登录

**产品约定**　在同一台 Bot 电脑上，用户安装一次工具、登录一次账号，其他 Bot 就可以使用。Pi、Codex 是普通命令行应用的例子，无需专用产品入口。此规则仅适用于用户在 Bot 电脑上配置的应用，不自动导入配对设备上的登录，也不授予读取 Daemon Home、Vault 密钥或控制接口的权限。

| 归属 | 行为 |
| --- | --- |
| 整台 Bot 电脑 | 系统和用户级软件、命令搜索路径、用户配置、工具登录、工作文件及可访问的后台服务共享。账号切换、退出、额度和全局配置变化会影响使用者。项目依赖跟随项目 |
| 每块屏幕 | 窗口、弹窗、焦点、键鼠、剪贴板和控制连接独立。B 启动工具不能激活 A 的窗口，A 被接管不能阻塞 B |
| 每次工作 | 各自启动终端和任务，保留自己的工作目录、环境和当前交互。避免自动恢复另一任务或关闭其进程。工具自身的历史和配置可能对其他 Bot 可见。Metheus 的对话、职责和任务归属不变 |

**实现方向**　优先在同一普通用户环境中运行命令行工具，持久化用户目录。每块屏幕单独分配显示服务、图形授权、桌面总线、运行目录和控制版本。若桌面进程按不同 UID 管理，命令可交给共用用户身份的执行服务，分别分配伪终端和任务归属。不要为每个 Bot 复制一份凭据或让各副本独立刷新。仅为需要独占锁、套接字或缓存的应用分开临时状态。图形应用若会把第二次启动转交给首个窗口，必须单独验证窗口路由。

**边界**　退出登录、撤销授权、换号及全局配置变更应提示影响范围。已启动的程序可能缓存旧状态，关键写操作前复核账号。登录过期时避免多个任务同时发起重新登录。操作归属不能仅凭 UID 判断。普通命令直接接触显示套接字或调试端口仍可能打断其他 Bot，图形控制应由各屏执行器管理。接管时还须能暂停本 Bot 启动的持续自动化，包括编程 Agent，同时保留独立服务。

#### Pi 与 Codex 的凭据复用实测

用 Pi 1.10.0、Codex CLI 0.177.3 在 ARM64 macOS 启动独立命令进程。A、B 使用不同临时 HOME、项目路径及相同工具配置目录，另有使用独立目录的对照。只使用虚构 API Key 和本地状态检查，不读取真实账号或调用模型。两个工具另在同一断网 Debian 12 容器、同一普通 UID 下复测，结果一致。容器使用 amd64 用户空间，Pi 通过 Node.js 24.14.0 运行，Codex 使用静态链接的 Linux ARM64 二进制。此实验只验证工具状态共享，不代表最终镜像需要预装 Node.js。

| 场景 | Pi | Codex |
| --- | --- | --- |
| A 保存前，B 查询 | 未配置 | 未配置 |
| A 保存后，B 启动新进程查询 | 已配置 | 已配置 |
| 两边并发查询，共 8 次 | 8/8 识别配置 | 8/8 识别配置 |
| 独立工具目录查询 | 未配置 | 未配置 |
| B 退出后，A 启动新进程查询 | 未配置 | 未配置 |

- **Pi**。共用 `PI_CODING_AGENT_DIR`，分别指定 `PI_CODING_AGENT_SESSION_DIR`。通过 `pi auth login openai --api-key` 写入，`pi auth check --provider openai --credentials --no-refresh` 核对。参见[环境变量](https://github.com/earendil-works/pi/blob/v1.10.0/packages/coding-agent/docs/environment-variables.md)、[凭据与文件锁](https://github.com/earendil-works/pi/blob/v1.10.0/packages/coding-agent/src/core/auth-storage.ts#L64-L168)。该目录还包含配置与扩展。
- **Codex**。共用 `CODEX_HOME`，在临时配置显式设置 `cli_auth_credentials_store = "file"`，用 `codex login --with-api-key`、`codex login status` 和 `codex logout` 核对。另有[系统凭据存储选项](https://developers.openai.com/codex/auth/)，跨桌面会话时未必共用钥匙串。文件模式的[写入锁](https://github.com/openai/codex/blob/rust-v0.177.3/codex-rs/login/src/auth/storage.rs#L180-L212)覆盖读改写，不能据此推断所有网络刷新只会执行一次。共享目录还可能共享历史和本地状态，不应自动恢复全局最近会话。

以上只证明新进程对本地凭据状态的识别。没有验证真实 OAuth 登录、过期并发刷新、正在运行的任务对注销的响应、多个任务写同一项目时的冲突或第三方服务的账号政策。

### 持久化约定

| 状态 | 重启同一容器 | 升级镜像并重建容器 |
| --- | --- | --- |
| Bot 工作文件和用户目录内的文件 | 保留 | 保留 |
| 浏览器登录态、Cookie、书签和配置 | 保留 | 保留 |
| 用户自行安装的软件 | 保留 | 尽可能保留 |
| 运行中的进程和打开的窗口 | 不保留 | 不保留 |

保留浏览器资料仍受网站的会话有效期限制。根据 [Docker 存储模型](https://docs.docker.com/engine/storage/)，新容器不会继承旧容器的可写层。建议将需保留的数据放在持久卷中，对自装软件区分用户目录内的安装和系统级安装，后者需要额外的恢复方式。

### 容器沙箱和生命周期实测

- **沙箱**。Docker 27.5.1、ARM64、Kiri 6.18、Debian 12 和 Chromium 156 下，容器默认 seccomp 拒绝浏览器创建用户命名空间。基于 [Moby 27.5.1 配置](https://github.com/moby/moby/blob/v27.5.1/profiles/seccomp/default.json)，在临时容器中对 `clone` 和 `unshare` 仅允许测试所需的特定参数组合，并允许 `chroot`。浏览器以非 root 用户运行，容器保留 `--cap-drop ALL`、`no-new-privileges`，未修改宿主机。无头与图形模式都启动成功。`chrome://sandbox` 报告 PID 和网络命名空间、Seccomp-BPF 与 TSYNC 生效，Yama 两项未开启。对照 [Chromium 的沙箱分层](https://chromium.googlesource.com/chromium/src/+/main/sandbox/linux/README.md) 和 [Docker seccomp](https://docs.docker.com/engine/security/seccomp/)，不应把该测试配置直接作为跨平台默认值。增加系统调用会扩大暴露面，尚未证明规则最小化。启动时应探测真实浏览器，失败时停用相关能力并说明原因，禁止自动降级为无沙箱或特权容器。
- **重启与重建**。用两个新卷保存测试用户目录和独占浏览器目录。重启容器、换不同镜像 ID 重建后，测试文件、用户安装的脚本、持久 Cookie 和 localStorage 均保留。可写层内的对照文件仅重启后保留。两版镜像只改了版本标记，未跨 Chromium 版本或密钥环迁移。升级前需正常关闭浏览器、备份一致状态并验证回滚。Daemon Home、Vault 密钥和桌面用户资料分开保存。
- **回收**。独立普通 UID 的 HTTP 服务在三轮 Xvfb 回收后继续响应，容器重启后旧服务停止。该 UID 无法读取测试用户的浏览器目录、Xauthority 和模拟 daemon 私有目录，连接目标显示失败。未实际等待 15 分钟或验证完整服务管理器。当前容器内 cgroup 目录只读，不能假设能创建和管理子树，参见 [cgroup v2 委托](https://docs.kernel.org/admin-guide/cgroup-v2.html)。普通服务不应继承图形或调试权限。不具备停止证明的任意脚本不能直接取得显示、浏览器控制或桌面总线权限。

## 一个典型任务

用户让 Bot 每周登录供应商网站，下载对账单并把文件交回会话。官方容器运行在常开的主机上，因此用户合上笔记本后任务仍按时启动。网站要求重新登录，用户从会话进入预览，接管同一个浏览器完成验证。交还后，Bot 核对当前账号，继续下载并发回文件。如果容器运行在这台笔记本上，任务能否继续取决于宿主机是否仍在运行。

| 用户说的「预览」 | 用户实际看到什么 | 需要的能力 |
| --- | --- | --- |
| 看 Bot 在做什么 | 当前 Bot 正在使用的容器屏幕，含浏览器弹窗、下载与文件窗口 | 按需打开右侧抽屉，展开后在近全屏对话框里实时看，默认只读 |
| 帮 Bot 登录 | 同一个窗口、同一份登录态，用户短时独占操作 | 暂停自动化和模型观察，接管，明确交还后重新观察 |
| 查看 Bot 启动的本地网页 | Bot 在容器浏览器中打开服务地址 | 用户可观看 Bot Screen，需要亲自操作时明确接管 |
| 看 Bot 做完了什么 | 下载的文件、截图、报告，或用户选留的演示 | 会话附件与明确的保留规则，通常不需要实时桌面 |

**Bot 电脑**位于官方容器内。[Target Device](../../GLOSSARY.md) 指用户在会话中指定的已配对设备。用户接管 Bot 电脑时，看到的是容器内的桌面。已有的设备工具继续按原有规则执行，连接容器不会自动授予 Bot 操作用户本机桌面或读取本机浏览器资料的权限。

## 竞品对照

Metheus 选择了与 Grok Bot 相近的分屏和登录共享方式。Hermes、ArkClaw 的接管流程值得参考。表中「未说明」只表示引用的官方资料没有承诺该能力。

### Grok Bot

[Grok Bot](https://docs.grok.com/grok-bot/how-grok-bot-works) 从会话进入云端电脑。它把电脑归属、屏幕并发和账号共享分开处理。

- **说明复用**　[技能与例程](https://docs.grok.com/grok-bot/skills-routines-and-automations)分别描述了按名称使用已有流程、明确要求保存流程，以及在 Connect apps 中安装打包技能。[指令与记忆](https://docs.grok.com/grok-bot/bots)也区分单次任务与长期规则。官方未说明临时引用外部操作说明时的内部存储方式。
- **运行与应用**　云端电脑有浏览器、命令行和文件系统，也能操作桌面工具。Gmail、Notion 等可通过连接器调用，连接器未覆盖的可视化流程可走浏览器。[电脑与应用](https://docs.grok.com/grok-bot/computer-and-apps)
- **实时预览**　点击会话右侧的电脑预览，可看点击、输入、页面导航和当前状态。离开预览、关闭客户端或合上笔记本，云端任务仍可继续。[观看电脑操作](https://docs.grok.com/grok-bot/computer-and-apps#watch-computer-work)
- **接管与交还**　遇到单点登录、通行密钥或验证码等需要人工介入的步骤，用户从请求中选 **Open computer → Take control**，完成该步后通知 Bot 继续。手机也能查看浏览器和桌面、接管，并点 **I'm done** 交还控制。[操作流程](https://docs.grok.com/grok-bot/how-grok-bot-works) · [移动端](https://docs.grok.com/grok-bot/mobile#review-the-computer)
- **并发与隔离**　同一账号的 Bot 各有屏幕，可并行操作，每块屏幕一次只执行一个电脑操作任务。它们共享文件、浏览器登录态和命令行凭据，分屏不提供安全隔离。团队文档明确每位成员独享一台运行 Debian 系 Linux 的 Firecracker microVM。[共享范围](https://docs.grok.com/grok-bot/computer-and-apps) · [团队电脑环境](https://docs.grok.com/grok-bot/security/bot-computers)
- **状态寿命**　文件、浏览器会话和登录信息保存在加密持久盘上。团队管理员执行 **Terminate** 会停止当前工作，下次发消息才在原盘上启动新电脑，手动安装的应用会丢失。[持久盘与镜像](https://docs.grok.com/grok-bot/security/bot-computers) · [管理电脑](https://docs.grok.com/grok-bot/computers)

**公开资料的边界**　上述[交互文档](https://docs.grok.com/grok-bot/computer-and-apps)和[环境说明](https://docs.grok.com/grok-bot/security/bot-computers)未说明画面传输协议、人工接管时如何互斥键鼠输入，或是否提供可供第三方嵌入的桌面流接口。仅凭实时预览无法判定采用 VNC、WebRTC 或其他方案。

### Meta Muse

此处按 Meta 的 Muse 理解。[官方隐私说明](https://www.meta.com/help/superintelligence/1047255454427887/)介绍按用户运行的云端虚拟机。[浏览器说明](https://www.meta.com/help/superintelligence/2124746764949121/)区分可接管的浏览器与使用用户现有登录的 Chrome 扩展。未找到多个独立 Agent 在同一台电脑分屏并共用命令行登录的明确承诺。

### Hermes Agent 和 OpenClaw

- **[Hermes Agent Screen](https://hermesagent.com/docs/user-guide/features/bot-screen)** 最接近自托管目标。无头 Linux 上用 Xfce 和 TigerVNC，每个 Agent 有自己的屏幕、浏览器配置和 Cookie，也可以把屏幕放在运行命令的沙箱里。侧栏低频刷新，展开才直播。接管期间拒绝 Agent 的浏览器和电脑工具调用，连截图也暂停。主动交还后重新观察，意外掉线时保留人工控制以免登录中途被打断。文档明确，同一系统账号下的其他进程仍可能直接接触屏幕和资料。
- **[Hermes 多 Agent 配置](https://hermesagent.com/docs/user-guide/profiles)**。同一宿主账号上的 Agent 默认复用用户级命令行工具状态，Hermes 自己的会话、记忆和配置按 Agent 储存。可选择 `terminal.home_mode: profile` 分开工具用户目录。浏览器配置另有独立的规则。
- **[OpenClaw](https://docs.openclaw.ai/gateway/sandboxing/docker-backend)** 提供按需启动的浏览器容器、独立网络和短效 noVNC 观察入口。默认禁止沙箱任务控制宿主浏览器。[浏览器工具](https://docs.openclaw.ai/tools/browser/agent-tools)支持结构化页面快照、截图和交互。适合研究仅给 Bot 一个浏览器的轻量模式。观察入口本身无法证明有人工独占接管。

**两种登录体验**　同一用户有采购 Bot 和旅行 Bot。按 Grok 的模式，采购 Bot 登录后，旅行 Bot 也能使用该会话。按 Hermes 的模式，后者默认需要另行登录。独立浏览器配置减少串号，却无法替代不同系统用户或虚拟机提供的隔离。

### 通用助手的云端和本机模式

| 产品 | 任务在哪里运行 | 用户如何参与，哪些状态会保留 |
| --- | --- | --- |
| [ChatGPT Work 云浏览器](https://help.openai.com/en/articles/20001280-using-cloud-browser-in-chatgpt) | 云端浏览器，本机关机后仍可工作 | 看截图，手机、电脑可接管登录。与个人浏览器资料分开，登录可复用或清除。另有[本机桌面操作](https://developers.openai.com/codex/app/computer-use/) |
| Manus [Cloud Browser](https://manus.im/docs/features/cloud-browser) 和 [Browser Operator](https://manus.im/docs/features/browser-operator) | 前者操作云浏览器，后者通过扩展操作在线的本机浏览器 | 云端支持实时观看、接管和清除会话。本机模式复用已有登录，用户可点进标签页接管或关掉标签页停止 |
| Manus [Cloud Computer](https://help.manus.im/en/articles/15392111-what-is-the-cloud-computer) 和 [Studio](https://manus.im/docs/features/desktop) | 前者提供能保留文件、软件和进程的 Ubuntu 虚拟机，通过[终端或 SSH](https://help.manus.im/en/articles/15392128-how-to-set-up-and-access-your-cloud-computer)访问。后者操作用户本机 | 持久云主机也可以没有桌面。Studio 允许已授权手机看屏和远控本机，资料未说明能否同步暂停所有自动化 |
| Perplexity [Cloud Desktop](https://www.perplexity.ai/help-center/en/articles/2026111201-using-the-cloud-desktop-in-computer) | 每个任务独立的云端桌面和浏览器，空闲暂停 | 网页或手机全屏接管，同一时间只一人控制，期间 Agent 不能操作该桌面。凭据可跨任务授权复用 |
| Perplexity [Personal Computer](https://www.perplexity.ai/help-center/en/articles/14659663-what-is-personal-computer) | 使用指定机器上的文件、浏览器等资源 | [远程访问](https://www.perplexity.ai/help-center/en/articles/19800009-use-remote-access)可跨端发起、监看和审批任务。资料未说明整屏键鼠接管。两项 Perplexity 资料依据官方帮助中心的搜索索引正文，直接抓取受限 |
| Claude Cowork [内置浏览器](https://support.claude.com/en/articles/16607400-use-the-built-in-browser-in-claude-cowork) | [云会话](https://support.claude.com/en/articles/15520349-use-claude-cowork-on-web-desktop-and-mobile)可以调用本机 Claude Desktop 的浏览器，依赖本机在线 | 侧栏观看、手动登录、停止任务，可在同机复用登录。官方提示敏感输入屏蔽可能漏检 |
| [Claude Cowork Computer Use](https://support.claude.com/en/articles/14128542-let-claude-use-your-computer-in-cowork) | 操作用户的 Mac 或 Windows 应用 | 按应用批准，用户可停止。截图可能包含屏幕上可见的敏感信息 |

**比较时的区别**　云端发起的任务仍可能依赖用户本机在线。手机能下指令、能看屏和能接管分别需要证据。

### 国内产品对照

| 产品与执行位置 | 能看什么、接管什么 | 持久性与隔离的证据边界 |
| --- | --- | --- |
| 火山引擎 ArkClaw · 云端实例 | [云电脑](https://docs.volcengine.com/docs/arkclaw/overview-cua)含浏览器和桌面应用，文档标为邀测。用户可主动分屏操作，扫码时 AI 可暂停并提示接管，[交还控制权后继续](https://docs.volcengine.com/docs/arkclaw/taking-over-cloud-pc)。[文件预览](https://docs.volcengine.com/docs/arkclaw/file-space-1)另有入口 | [备份可还原系统及数据](https://docs.volcengine.com/docs/arkclaw/backup-and-restore-arkclaw-data)，未承诺恢复进程。官方建议同一实例同时仅跑一个云电脑任务，多会话可能争用同一桌面 |
| QoderWork · 用户本机 | [IM 可绑定桌面任务](https://docs.qoder.com/zh/qoderwork/im-channels)并发送指令。[电脑操控](https://docs.qoder.com/zh/qoderwork/computer-use)使用本机截屏和键鼠，[浏览器连接器](https://docs.qoder.com/zh/qoderwork/connectors)允许用户手动验证后让 AI 继续 | 沿用本机浏览器登录态。IM 任务交互不能证明手机端能看到桌面或远程操作键鼠 |
| 百度智能云 DuClaw · 托管助手 | [使用手册](https://cloud.baidu.com/doc/DuClaw/s/ymn629g1u)支持在对话页打开浏览器弹窗操作，也能让助手打开指定网站，终端与文件传输有独立入口 | [产品说明](https://cloud.baidu.com/doc/DuClaw/s/Rmmst7301)声明多租户隔离和持久记忆。未说明浏览器登录态保留多久、能否接管整个桌面或人机如何互斥 |
| 阿里云无影 AgentBay · 开发套件 | [托管浏览器](https://help.aliyun.com/zh/agentbay/support/agentbay-sdk-browser-use)提供隔离会话、实时调试和回放。[一体化沙箱](https://help.aliyun.com/zh/agentbay/developer-reference/all-in-one-sandbox)在同一 Linux 环境运行桌面、浏览器和代码 | [BrowserContext](https://help.aliyun.com/zh/agentbay/developer-reference/browser-context)可跨会话复用 Cookie、缓存和本地存储。实时调试文档未说明接管时 AI 会自动暂停 |
| Kimi Websites · 网站产物 | [官网流程](https://www.kimi.com/features/websites-v2)支持预览生成网站在不同设备上的效果，确认后发布并分享链接 | 证据覆盖产物预览和发布，无法据此推断构建环境常驻或用户能操作生成时的浏览器 |

### 开发工具如何区分操作过程和交付结果

| 产品 | 已公开能力 | 对 Metheus 的启发 |
| --- | --- | --- |
| [Cursor Cloud Agents](https://cursor.com/blog/agent-computer-use) / [Grok Build](https://docs.grok.com/build/agents-window/cloud-agent/capabilities) | 每个云端 Agent 在虚拟机里操作桌面，用户能接管和交还，也能看截图、视频和日志。[自托管模式](https://docs.grok.com/build/agents-window/cloud-agent/self-hosted/computer-use)把 Agent 操作权限和用户观看、控制权限分开 | 用户查看结果时不必一直开着直播。区分「能操作」「能看」「能接管」三种权限 |
| [Replit 应用预览](https://docs.replit.com/build/code/run-your-first-preview) 和 [VNC](https://docs.replit.com/additional-resources/streaming-native-graphics-vnc) | 运行中的 Web 应用能独立打开，图形程序另有 VNC 面板 | 试用网页时无需向用户展示整台电脑，也不会和 Bot 抢鼠标 |
| [GitHub Codespaces](https://docs.github.com/en/codespaces/developing-in-a-codespace/forwarding-ports-in-your-codespace) | 转发端口可设个人、组织或公开可见性 | 启动服务和向外转发端口是两个独立决定。首版仅需支持启动服务 |
| [OpenHands SDK](https://docs.openhands.dev/sdk/guides/browser-session-recording) | 用 rrweb 记录 DOM 变更、滚动和鼠标等事件，事后重放 | 回放会额外持久化网页内容。敏感任务首版宜默认关闭录制 |

### E2B Desktop

- **远程桌面**　[官方桌面模板](https://docs.e2b.dev/template/examples/desktop)提供 Ubuntu、XFCE 和 LibreOffice，通过 x11vnc、websockify 和 noVNC 在浏览器中呈现桌面。[智能体示例](https://docs.e2b.dev/use-cases/computer-use)另用 SDK 截图、点击和输入，展示了模型观察屏幕与用户观看直播两条路径。
- **交互边界**　[Desktop SDK](https://github.com/e2b-dev/desktop#streaming-desktops-screen)可生成可交互或 `viewOnly` 只读的桌面链接。示例未说明用户开始操作时会自动暂停智能体，也未承诺独占控制。
- **状态寿命**　[E2B 沙箱暂停与恢复](https://docs.e2b.dev/sandbox/persistence)默认保存文件系统和内存，可恢复运行中的进程。只保存文件系统时，恢复会重新启动系统。

### 桌面和浏览器基础设施

| 平台 | 观看与人工操作 | 生命周期及部署边界 |
| --- | --- | --- |
| [Daytona Computer Use](https://www.daytona.io/docs/en/computer-use/) | [浏览器 VNC](https://www.daytona.io/docs/en/vnc-access/) 能看和操作同一桌面，未说明独立只读角色 | [Linux 容器和 VM](https://www.daytona.io/docs/en/linux-sandboxes/) 对保留内存的支持不同。停止普通非临时实例可保留磁盘。[BYOC](https://www.daytona.io/docs/en/bring-your-own-compute/) 自管 Runner，控制面由平台提供 |
| [Browserbase Live View](https://docs.browserbase.com/platform/browser/observability/session-live-view) | 可嵌入浏览器或单个标签页。只读示例使用 CSS 屏蔽指针，仅凭这个设置无法证明服务端拒绝输入 | [断线重连](https://docs.browserbase.com/platform/browser/long-sessions/keep-alive)受会话超时限制。[Context](https://docs.browserbase.com/platform/browser/core-features/contexts) 可跨会话保存站点数据 |
| [Kasm Workspaces](https://docs.kasm.com/docs/tutorials/install/single-server-install) | 可单机自建。[共享参与者](https://docs.kasm.com/docs/how-to/workspaces-sessions/sessions/session-sharing)默认只读，开启完全控制后可能多人同时输入 | [暂停](https://docs.kasm.com/docs/how-to/workspaces-sessions/sessions)可保留进程、内存和磁盘，停止只保留磁盘。另有[持久化用户配置](https://docs.kasm.com/docs/how-to/data-storage/persistent-profiles) |
| [Modal Sandboxes](https://modal.com/docs/examples/computer_use_linux_desktop) | Linux 桌面示例用 XFCE，另有通过隧道[嵌入 noVNC 的示例](https://modal.com/docs/examples/computer_use_vnc) | [内存快照](https://modal.com/docs/guide/sandbox-persistence)保留进程但会断开 TCP 连接，恢复时仍需重连和核对状态 |

这些接口能提供画面或输入通道。所引资料均未承诺在人工输入时自动暂停 Metheus 发出的外部命令。

## 官方容器的技术候选

### 可用于验证的开源组件

下列组件所带的额外应用仅用于比较，官方容器的预装范围以开头的产品范围为准。

| 选项 | 能快速验证什么 | 还缺什么 |
| --- | --- | --- |
| [AIO Sandbox](https://github.com/agent-infra/sandbox) | 一个工作容器里接通浏览器、VNC、CDP、MCP、文件、终端和 Jupyter。适合先演示「操作、观看、下载、分析」 | 入口还包含开发工具，示例放宽 seccomp。应另做最小权限配置，不能把整个管理入口直接发给客户端 |
| [OpenSandbox 桌面](https://open-sandbox.ai/examples/desktop)及 [Chromium 示例](https://open-sandbox.ai/examples/chrome) | 分别展示虚拟显示器、XFCE、VNC 和带调试接口的 Chromium | 两份示例需整合为同一桌面，并增加访问控制与暂停机制 |
| [LinuxServer Webtop](https://docs.linuxserver.io/images/docker-webtop/) | Selkies 把桌面或单个应用送到浏览器，适合作为交互流畅度的比较对象 | 官方提示默认无认证，界面含免密 sudo 终端。需限制权限，另接 Bot 工具 |
| [Playwright MCP](https://github.com/microsoft/playwright-mcp) + [noVNC](https://github.com/novnc/noVNC) | 用可访问性树驱动页面，用 VNC 看同一个有界面浏览器。可自行精简桌面镜像 | 官方 MCP Docker 方案仅支持无头 Chromium。要另配图形运行环境，同一持久化配置目录一次只能由一个浏览器实例使用 |

**建议验证顺序**　从精简桌面、可见的 Chromium 和终端开始，在同一个容器里验证操作、预览和交还。网页常规操作可用页面结构，系统弹窗和用户自行安装的应用需要单独的屏幕观察和键鼠执行能力，可参考 [Claude Computer Use](https://platform.claude.com/docs/en/agents-and-tools/tool-use/computer-use-tool)。用户观看的直播流和模型读取的观察结果应独立授权。

### 哪些电脑操作能力值得复用

| 开源实现 | 可以参考或复用的部分 | Metheus 需要自己负责的部分 |
| --- | --- | --- |
| Hermes Agent Screen / cua-driver | [使用说明](https://github.com/NousResearch/hermes-agent/blob/5654c0e67bb74b71efec76e48a95b251eda1eba9/skills/autonomous-ai-agents/computer-use/SKILL.md#L27-L58)解释操作方法，[执行器检查](https://github.com/NousResearch/hermes-agent/blob/5654c0e67bb74b71efec76e48a95b251eda1eba9/tools/computer_use/tool.py#L973-L980)查询后端是否可用。[沙箱模式](https://github.com/NousResearch/hermes-agent/blob/5654c0e67bb74b71efec76e48a95b251eda1eba9/apps/docs/content/en/user-guide/features/bot-screen.md#L241-L256)在选定环境按需启动，失败时保持原目标 | 优先验证 Linux 驱动对多屏、中文输入和接管的支持。沿用 Metheus 原有的已配对设备路径 |
| Microsoft Playwright | 复用浏览器控制，参考 MCP 的[页面结构快照](https://github.com/microsoft/playwright-mcp/blob/0b105c561e9838fb4532d98804ac7da85c4bf345/README.md#L1178-L1212)。[官方 MCP 镜像](https://github.com/microsoft/playwright-mcp/blob/0b105c561e9838fb4532d98804ac7da85c4bf345/Dockerfile#L104-L105)默认无头 | 为满足预览和接管，优先验证 Playwright Python 控制用户正在观看的同一个有界面 Chromium。浏览器工具不负责其他应用 |
| Anthropic computer-use-demo | [桌面启动脚本](https://github.com/anthropics/anthropic-quickstarts/blob/e8af19b80b483eb805b54e1559a3498a32006535/computer-use-demo/image/start_all.sh#L5-L9)和[执行器](https://github.com/anthropics/anthropic-quickstarts/blob/e8af19b80b483eb805b54e1559a3498a32006535/computer-use-demo/computer_use_demo/tools/computer.py#L116-L265)展示虚拟显示器、截图、键鼠输入的最小实现 | 适合作为验证基线。屏幕选择、审批、并发和接管仍由 daemon 管理 |
| OpenClaw | [浏览器启用检查](https://github.com/openclaw/openclaw/blob/0c5f2d1f3577c83df281261282734360af976619/src/agents/sandbox/browser.ts#L194-L203)同时检查配置和工具策略。[Skill 文档](https://github.com/openclaw/openclaw/blob/0c5f2d1f3577c83df281261282734360af976619/docs/tools/skills.md#L696-L702)区分宿主机和沙箱依赖 | 在实际操作所在的容器里核验能力。加载说明文件成功不能证明执行器可用 |

**建议先验证一条完整流程**。Bot 用页面结构定位上传控件，打开系统文件选择框，切换到桌面操作，遇到登录时请求人工接管，交还后继续处理。全程使用同一屏幕，用户能看见实际操作。再用两个 Bot 并行重复，并验证设备路由和接管互不干扰。通过这些验证后再决定是否直接依赖某个执行器。

### Cua Driver 与 Linux 原生实现实测

**选型建议**　优先验证未修改的 Rust SDK 和同一份 `cua-driver-core`，由 Metheus 控制接管、焦点和画面归属。网页内容优先走 Playwright 或 CDP。直接调用 Linux 原生接口作为对照和补充。最初仅测 CLI 与 SDK 动态库时倾向自建输入执行器，后续 Rust 实验找到了等待在途动作清理的接口，值得先复用现成控件树和文字输入。暂不确定正式依赖。

决定这项建议的是一项可复现的故障。取消 SDK 调用后，Bot 确实停止打字，但几百毫秒后焦点仍可能回到原窗口。用户的下一次输入会落到错误窗口。只检查调用已结束，无法满足 [Takeover 的约定](../agents/adr/0034-pause-bot-computer-automation-during-takeover.md)。

#### 实验条件与判定

2026-12-12 在 Debian 12 ARM64 临时容器中，以普通用户运行 Xvfb、Openbox、GTK 3.24.38 和 Chromium 156.0.8078.149。一个 X11 桌面上有两扇同进程 GTK 窗口和两扇同实例 Chromium 窗口。分别测试 Cua Driver 0.73.7 的 CLI 加常驻服务、同版嵌入式 SDK，以及直接使用 pyatspi 2.46、Python Xlib 0.33 和 XTEST 的小型原型。未挂载 `/dev/uinput`。外网已断开，只使用本地页面和临时浏览器资料。Chromium 沙箱启动时创建命名空间被拒，浏览器测试临时关闭了沙箱。正式镜像还需验证普通用户开启沙箱时的行为。

每轮激活另一窗口，再定位后台目标，读取控件并执行一次操作。GTK 通过应用自身的事件记录核实结果，Chromium 通过只读 DOM 回查核实。检查另一个窗口的文本、计数和操作前后焦点。三条路径各跑两个窗口、三轮、两类应用、两种操作，共 72 次。使用唯一标题作为测试夹具，核对 PID 和 XID。生产系统还要处理同名窗口和身份变化。

| 后台操作 | Cua CLI | Cua SDK | 原生 AT-SPI |
| --- | --- | --- | --- |
| GTK 点击计数按钮 | 6/6，708 ms | 6/6，408 ms | 6/6，14 ms |
| GTK 写入中文和编号 | 6/6，469 ms | 6/6，107 ms | 6/6，11 ms |
| Chromium 点击计数按钮 | 6/6，2,429 ms | 6/6，2,730 ms | 6/6，159 ms |
| Chromium 后台写入测试框 | 0/6 | 0/6 | 0/6 |

时间是从已知窗口出发，定位控件到操作调用返回的中位数，四舍五入至毫秒。没有计入后续统一等待和独立回查。CLI 包含进程调用开销，SDK 生成结构化快照，原生只筛选夹具控件，未实现通用快照、标识失效和结果验证。数据只描述这些路径，不能外推为同等功能下的速度倍数。72 次前后焦点和非目标窗口内容均一致。Cua 报告点击效果 `unverifiable` 时计数仍有变化，不能自动重试。Chromium 输入框没有可写的 AT-SPI `EditableText` 接口，Cua 返回 `set_value_unavailable`。此前 Playwright 能操作同类输入框。

#### 接管时何时可以开放用户输入

在 GTK A 输入 `abcdefghijklmnop`，每字符间隔设为 110 ms。应用记录到 `abc` 时请求停止。只在容器内注入固定测试文本。

| 停止方式 | 实测 | 对接管的意义 |
| --- | --- | --- |
| CLI 调用期间执行 `end_session` | 3/3 返回 `session_cleanup_pending`，随后全部打完 16 个字符 | 结束请求只表示正在清理 |
| 强制终止当前 CLI 调用进程 | 3/3 最终收到全部 16 个字符 | 调用端退出无法证明输入已停 |
| SDK 按操作取消并等回调 | 3/3 最终停在 `abc`，继续观察 2 秒 | 还需检查是否有延迟的焦点操作 |
| 原生 XTEST 每字符检查取消并等发送线程退出 | 3/3 最终停在 `abc` | 可控制未发出的事件，已发事件仍需核实 |

**交接复现**　另起实验，取消后收到回调或发送线程退出就立即激活 GTK B，模拟用户输入 `one`，在切换约 1.4 秒后再输入 `two`。SDK 组 5 次中有 2 次在约 243 和 254 ms 时焦点回到 A，最终 A 为 `abctwo`，B 为 `one`。原生组 5 次均为 A 收到 `abc`、B 收到 `onetwo`。这些都是小样本，不能据此保证原生方案不会串输入。

- SDK 取消后追加 `end_session` 的复验中，即使返回 `active: false` 仍复现错投。另做 5 次加入焦点检查的交接，2 次发现焦点回到 A 并拒绝第二段输入，3 次 B 完整收到两段。阻止误投时应提示用户重新确认目标，不应静默丢弃或重放按键。
- SDK 等在途操作自然结束后才切换窗口，3 次都完整交接。从第 3 个字符到完成等待 2,491 至 2,565 ms，剩余 13 个字符均已发出。若改为不可中断的小批次，每批 4 个字符，CLI 和原生对照各 3 次均停在第 4 个字符。动作粒度与执行器选型都会影响等待时间。
- 上游实现解释了这一风险。[会话结束会延迟清理](https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/cua-driver-core/src/session.rs#L2158-L2173)。[SDK 按操作取消](https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/cua-driver-sdk/src/abi.rs#L1147-L1153)与[阻塞输入线程清理](https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/platform-linux/src/input/action.rs#L167-L200)有不同的完成时机。[前台打字](https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/platform-linux/src/tools/type_text.rs#L939-L963)的[焦点恢复发生在操作之后](https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/platform-linux/src/interaction/mod.rs#L231-L268)。原生 [XSync](https://gitlab.freedesktop.org/xorg/lib/libx11/-/blob/1b169059efaf9d52f31bf5f25a3f9eece2c2e955/man/XFlush.man#L87-109)只能确认 X 服务器已处理此前请求，不能证明目标应用已消费事件。不能把固定延迟当成停止确认。

#### 中文、弹窗和截图

- **前台中文**。交替输入「测试输入中文」加编号，延迟参数均设为 50 ms。SDK 在 GTK 和 Chromium 各 6/6 正确，`xdotool type` 在 GTK 6/6、Chromium 2/6，后者出现漏字。另测 XTEST 触发粘贴，两种应用各 2/2 成功，但会覆盖共享剪贴板。该实验只测直接写入 Unicode，未测真实输入法组合、候选和客户端转发。原生实现不能直接把 `xdotool type` 作为通用文字输入方案。
- **模态窗口**。从后台 A 的按钮打开 GTK 对话框，两条路径都识别出其父窗口 A，系统焦点都从 B 转到对话框。使用同步嵌套事件循环时，控件树出现失效或无响应。改用非阻塞响应处理后，原生和 Cua CLI 都能定位并关闭。后台控件动作也可能激活弹窗。
- **窗口遮挡**。无遮挡时四扇窗口的 Cua CLI 与原生 XGetImage 截图像素一致。Chromium A 被 B 完全遮挡后，两种截图在 A 的已知背景色采样点都变黑。预先对 A 启用 XComposite 重定向后，Cua 截图、XGetImage 和合成像素图均显示 A 的颜色，后台按钮计数从 9 变为 10 时三者在同一位置出现变化。尚未验证最小化、独立桌面直播、输入法窗口或跨屏合成。

#### 实现取舍

1. **由 Metheus 持有输入控制权**。桌面执行器按实际共享键鼠的范围协调前台操作，发送、释放按键、撤销和焦点恢复都纳入同一控制版本。旧版本不得在交接后再恢复焦点。接管时先等输入线程和清理动作结束，再核对前台窗口、所属弹窗与画面。事件发送前继续检查目标，发生变化就暂停并提示。单次检查与发送之间仍有竞态，需要在图形环境层验证隔离。
2. **减少自建范围**。网页交给结构化浏览器工具。原生控件优先按 AT-SPI 角色、名称和动作处理。没有可靠控件时才用可控的前台键鼠。遮挡截图先验证 XComposite。自行承担的工作包括窗口与快照身份、控件失效、结果回查、中文输入及弹窗归属。若采用 Cua SDK，仍需核实接管后不会恢复旧焦点，避免引入两套同时可发输入的执行器。
3. **验收条件**。停止后检查旧窗口内是否有新增字符，还要在新窗口分两段输入，确认焦点、按键和画面一直属于用户。覆盖断线、按键未释放、拖动、弹窗、同名窗口和图形脚本。当前证据仅覆盖 ARM64 X11 的受控样例，不能代替 x86_64、真实远程客户端、多个 Bot 独立桌面和进程隔离验证。

#### Rust SDK、桌面操作完成与焦点恢复

在另一个 ARM64 容器用 GTK 双窗重复前面的接管试验。对照官方固定提交与一个仅修改 `focus_guard.rs` 的实验版本。补丁新增 16 行、删除 4 行，在前台操作首次恢复焦点和每次重试前检查取消或过期，正常完成仍按原策略恢复。[原版 X11 策略](https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/platform-linux/src/interaction/mod.rs#L60-L101)固定为 `RestorePrevious`，未找到公开关闭开关。

| 指标 | 原版 | 实验补丁 |
| --- | --- | --- |
| C ABI 取消后直接接管，用户第二段输入误投 | 6/10 | 0/10 |
| Rust SDK 取消后直接接管，第二段误投 | 4/8 | 0/8 |
| 取消并追加结束会话，第二段误投 | 2/4 | 0/4 |
| 正常完成后正确恢复原焦点 | 6/6 | 6/6 |
| 已开始恢复时取消，再次抢回焦点 | 8/8 | 0/8 |
| Rust 取消后先持有桌面操作权，再交接，两段均正确 | 5/5 | 5/5 |

**无需补丁的候选路径**　先封住该 Bot 新的操作和观察，撤回排队任务，取消当前调用并等外层任务返回。在 SDK 所在进程中调用同一份 core 的 [`DesktopCall::acquire()`](https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/cua-driver-core/src/tool.rs#L304-L356)。取得后再核实窗口、焦点和按键，用户控制期间持续持有。普通取消组原版等待 7–11 ms，补丁版 8–10 ms。另一组只发 `abc`，末字符到达后延迟 80 ms 才取消，原版 3 次等待 997–1,046 ms，取得时焦点已恢复。补丁版 3 次等待 844–857 ms，取得时仍在打字窗口。这组仅观察清理和焦点，未模拟第二段用户输入。等待耗时不能当作固定交接时限。

该接口只覆盖同一链接实例中通过桌面通道的操作。另行加载的动态库、[部分后台输入](https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/cua-driver-core/src/tool.rs#L3857-L3874)、浏览器、脚本和观察订阅须分别停止。[正常持有者可能长时间占用](https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/cua-driver-core/src/tool.rs#L240-L277)，申请失败或超时保持暂停。若要从请求取消时就禁止恢复，才考虑补丁。补丁影响其他共享恢复逻辑的动作，不能撤销已发出的 X11 请求，每次升级都要复测取消、正常完成和重试。

**构建与实例**　[SDK 清单](https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/cua-driver-sdk/Cargo.toml#L1-L47)禁止发布，crates.io 未找到包。固定 Git 提交获取两次超时，未验证该方式编译。独立 Rust 项目使用本地 `path`、固定源码和消费者锁文件构建成功，初次开发构建 5 分 58 秒，补丁重编 1 分 25 秒。默认 Linux 构建实际选中 6 个 Cua 包，含探针的普通依赖图有 342 个包版本。没有编译其他系统后端、CLI 或可选视觉模型，仍依赖 Wayland、QuickJS、Rego 和 UniFFI。直接删掉其他平台的工作区成员会导致解析失败。

同进程两个 SDK 实例可分别结束同名会话，但看到同一桌面。向同 PID 不同窗口重叠输入时第二实例 3/3 返回 `input_busy`。另测两个用户、进程、显示服务及会话总线，一侧交接时另一侧完整输入 16 字符。该对照同时改变多项条件，且没有共享浏览器。独立进程有助于管理生命周期，不能据此推断在同一 `DISPLAY` 可获得独立键鼠。

### Cua Driver 的商用和再分发条件

**核对版本**　[0.73.7 发布页](https://github.com/trycua/cua/releases/tag/cua-driver-rs-v0.73.7)，对应提交 `fb3fb6b9a05ac64c9a3775e226814aab2718a0c9`。以下判断针对该版本和用户自行部署的官方容器。升级或改变打包内容时重新核对。

| 内容 | 依据与结论 |
| --- | --- |
| Cua Driver 基础驱动 | [官方许可范围](https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/legal/LICENSING.md#L5-L17)明确列入 MIT，[发布物清单](https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/legal/LICENSING.md#L155-L164)也列出 Driver 发布版。[驱动清单](https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/cua-driver/Cargo.toml#L1-L7)继承[工作区许可](https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/Cargo.toml#L21-L25)。[MIT 原文](https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/LICENSE.md)允许使用、修改、分发和销售副本。可随收费产品发布，也可自行编译。仅因使用该驱动无需另购商业授权、支付版税或公开 Metheus 源码 |
| 随镜像分发 | 保留 `Copyright (c) 2025 Cua AI, Inc.` 和完整 MIT 文本。另收录适用的[第三方声明](https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/THIRD_PARTY_NOTICES.md)，核对实际交付的依赖、辅助程序与系统包各自的许可。Metheus 自身的 [MIT 文件](../../LICENSE)不能代替上游声明 |
| 随包的 `cua_driver_node_runtime.node` | [Node 专项声明](https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/scripts/node-runtime-NOTICE.md)确认此文件采用 MPL-2.0。[第 3 节](https://www.mozilla.org/MPL/2.0/#distribution-of-executable-form)要求分发时保留相关声明、提供所覆盖部分的对应源码（含修改），并说明获取方式。此要求不涉及独立的 Metheus 代码。仅使用 CLI 或原生 SDK 时建议不带该文件 |
| Rust SDK 的传递依赖 | 实测普通依赖图包含 [UniFFI 0.31.0](https://crates.io/crates/uniffi/0.31.0) 和 [option-ext 0.2.0](https://crates.io/crates/option-ext/0.2.0)，均为 MPL-2.0。省略 Node 绑定后仍应按实际交付部分履行上述源码和声明义务，复核最终构建产物与所有传递依赖 |
| 可选 `cua-perception` 扩展 | [基础驱动无需模型](https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/README.md#L8-L26)。[OmniParser 图标检测器](https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/cua-perception/models/THIRD_PARTY_NOTICES.md#L23-L33)采用 AGPL-3.0-only。收费本身不受禁止，分发或通过网络提供该检测器可能产生提供相应源码等义务。建议首版不打包、不自动下载该扩展 |
| Cua Spaces、Cua Driver Bench | 两者有单独的 [FSL-1.1-MIT 及商业条款](https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/legal/COMMERCIAL.md)。基础驱动无需这两项。不能将其限制套用到基础驱动，也不能将驱动的 MIT 许可推及它们 |

**发布包复核**　按 [SHA256SUMS](https://github.com/trycua/cua/releases/download/cua-driver-rs-v0.73.7/SHA256SUMS) 核验 Linux ARM64 完整包和 `-binary` 包，两个包的主程序逐字节一致。实验使用的 `-binary` 包 SHA-256 为 `78fb9aa5808d9957a5d2fa1f6d65bd490ca1a724806760a71d38c51afd26d680`。两包都带有 Node 绑定、SDK、光标工具和 Wayland 辅助文件，均未随附可选视觉模型。仅完整包带有 `LICENSE` 和 `THIRD_PARTY_NOTICES.md`。

**若采用**　Rust 直接集成时独立构建执行进程并保留锁文件、依赖源码获取方式和适用声明。若使用预编译包，建议在独立构建阶段只提取选用的 CLI 主程序或[原生 SDK](https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/cua-driver-sdk/Cargo.toml#L1-L7)及适用声明。CLI 主程序和 SDK 动态库已在临时容器中分别使用，未安装 Node 绑定。声明放入 `/usr/share/licenses/cua-driver/`。避免将整个归档留在镜像层中。按架构验证精简后的程序可运行并复核依赖，遵守[商标政策](https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/legal/TRADEMARKS.md)。本次未审计全部静态依赖或最终镜像。另建议在首次启动前设置 `CUA_DRIVER_RS_TELEMETRY_ENABLED=false`，关闭[默认启用的产品遥测](https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/cua-driver/src/telemetry.rs#L4-L15)。

### 远程预览如何选型

| 方式 | 适合什么 | 要验证什么 |
| --- | --- | --- |
| 抽屉内缩略图 | 仅在用户打开抽屉查看时低频刷新 | 仅授权会话可见，锁屏、切换任务和敏感接管时立即清空，避免落入聊天历史 |
| [noVNC / RFB over WebSocket](https://novnc.com/noVNC/docs/API.html) | 有文字、表单、弹窗的低动态桌面，建议先验证 | 通过私有 HTTPS 入口提供受控 WebSocket。实测中文输入、缩放后点位、滚动、断线重连，以及服务端只读限制 |
| [Selkies 视频流](https://docs.linuxserver.io/selkies/) | 网页动画、频繁滚动等动态内容。可经 WebSocket 传输，也可评估 WebRTC | 测量编码 CPU、客户端解码与弱网下的交互延迟。[WebRTC](https://webrtc.org/getting-started/peer-connections) 跨网络直连失败时还需考虑 [TURN 中继](https://webrtc.org/getting-started/turn-server) 的部署和带宽 |

**传输对照**　另在断外网的容器内，用 800 × 600 Xvfb、x11vnc 0.9.16、websockify 0.10、Firefox ESR 和 noVNC 1.3.0，经回环 WebSocket 读取画布。noVNC 使用 Tight 编码，首次读到标记色耗时 894 ms。局部和全屏交替纯色各 16 次，绘制到读回的中位数分别为 38.25 和 37.95 ms，静止约 1.5 秒未收到新增画面数据。相同分辨率下未压缩 RFB 全帧约 1.92 MB，10 次/秒约 154 Mbit/s。纯色极易压缩，不能把此处数据当成浏览网页、视频、跨网或 Tauri 的性能承诺。

**输入控制**　测试把 noVNC 客户端 `viewOnly` 设为 `false`，只读服务端仍拒绝按键。协议探针在可控连接下观察到点击、英文及中文 Unicode keysym 到达 X11，撤销时终止对应输入服务，再向旧连接发送按键和点击未产生新事件。五次临时入口退出后均无法重新连接。此实验没有重用同一入口，也未覆盖排队事件和生产鉴权。必须按服务端的连接、Bot 和控制版本校验输入。禁用剪贴板同步时测试文本未改动系统剪贴板。允许同步时即使常规剪贴板保持不变，数据仍可通过 [ClientCutText](https://www.rfc-editor.org/rfc/rfc6143.html#section-7.5.6) 进入 X11 的 `CUT_BUFFER0`，但不能据此认定中文已进入目标应用。建议默认隔离剪贴板。

**建议**　优先以每屏独立的受控 RFB 连接验证低动态交互。noVNC 是实验客户端。正式客户端遵守 Tauri 的 CSP 和凭据边界，不能把容器的 VNC 端口或凭据直接交给 WebView。优先验证随客户端打包 noVNC，由原生层连接受控 WSS，经 [Tauri Channel](https://v2.tauri.app/develop/calling-rust/#channels) 传递二进制数据。另用 [FFmpeg x11grab](https://ffmpeg.org/ffmpeg-devices.html#x11grab) 加 libx264 在 10 fps 下编码 30 帧，局部和全屏纯色切换分别约 13 和 128 kbit/s，仅证明软件编码可用。WebRTC、弱网、丢帧后的重同步、真实中文输入法和三端原生集成仍需验证。

### mise、uv 与 Python 的分工

已确认镜像预装 mise 和 uv，由 uv 管理 Python。**建议也让 mise 管理 uv 可执行文件的版本**，容器维护者可以统一升级工具，项目继续使用 uv 管理解释器和依赖。

| 层次 | 建议做法 |
| --- | --- |
| 镜像构建 | 固定 mise、uv 和 Python 版本。按 [mise 系统级安装说明](https://mise.jdx.dev/dev-tools/system-installs.html)在构建期安装指定版本的 uv，设置好默认版本和命令路径。运行时无需 sudo。容器版本清单独立于[仓库开发环境](../../mise.toml) |
| Python | 用 [`uv python install`](https://docs.astral.sh/uv/guides/install-python/) 预装指定版本。默认配置中只让 uv 选择 Python 解释器，避免 mise 与 uv 各自维护一套 Python。项目使用独立虚拟环境，单文件任务可以使用 [uv 脚本依赖声明](https://docs.astral.sh/uv/guides/scripts/) |
| 持久化 | 将镜像预装的 uv 和 Python 放在用户挂载目录之外，桌面终端、Bot 和定时任务应在离线时也能运行标准库脚本。用户按需安装的工具和项目文件另存到持久目录。参考 [mise 容器指南](https://mise.jdx.dev/mise-cookbook/docker.html)和 [uv 容器指南](https://docs.astral.sh/uv/guides/integration/docker/) |

系统级安装 uv 后还要选择默认版本并配置命令路径。构建账号和运行账号不同时，需验证普通用户能找到预装的 Python。可参考 [uv 存储目录](https://docs.astral.sh/uv/reference/storage/#python-versions)与[解释器查找规则](https://docs.astral.sh/uv/concepts/python-versions/#discovery-of-python-versions)。建议保持 [mise 的 Python 虚拟环境自动管理](https://mise.jdx.dev/lang/python.html#uv-projects)关闭。

本地验证仅覆盖 macOS 上已有的 mise 和 uv。离线通过 mise 启动 uv 0.13.13，再由 uv 运行其管理的 Python 3.13.12，执行成功。这里的版本是测试环境记录，镜像版本待选。

### 首版按需安装 Node.js

| 任务 | 是否要求用户环境提供 Node.js |
| --- | --- |
| 浏览网页、让网页执行 JavaScript、用 Python 处理下载文件 | 无需全局 `node` 或 `npm` |
| 通过 Playwright Python 控制浏览器 | 常见平台的官方预编译包带有驱动私用的 Node 可执行文件，见[驱动选择逻辑](https://github.com/microsoft/playwright-python/blob/main/playwright/_impl/_driver.py)。要核对目标架构对应的发行包 |
| 通过 `npx` 启动 [Playwright MCP](https://github.com/microsoft/playwright-mcp) | 该启动方式需要 Node.js 工具链。可单独打包服务依赖，具体方案随自动化实现选择 |
| 跑用户提供的 Node.js 脚本、npm 项目或前端开发服务器 | 需要相应运行时，可按需安装 |

如果某个项目需要 JavaScript 工具链，可以用预装的 mise 按需安装。浏览器自动化驱动内部使用的运行时独立于用户终端能否调用 `node` 和 `npm`。

### 共享浏览器登录态与窗口并发

**已确定使用 Chromium**。共享登录和独立操作仍是目标。具体的页面呈现方式待定，以下其他浏览器仅保留为对照。

**共享登录对照组，已排除作为独立桌面的实现**　让一个有界面的 Chromium 实例独占持久化用户数据目录。所有 Bot 使用同一个普通浏览器配置和默认 BrowserContext，每个 Bot 有自己的顶层窗口。用户接管时进入原窗口。[Chromium](https://chromium.googlesource.com/chromium/src/+/main/docs/user_data_dir.md) 和 [Playwright](https://playwright.dev/python/docs/api/class-browsertype#browser-type-launch-persistent-context) 都限制多个实例同时使用一个用户数据目录。一个 Chromium 实例也不能跨多个独立的 X11 `DISPLAY` 展示窗口。同一 `DISPLAY` 下可以有多个窗口和显示输出。

- **建立和追踪窗口**　用 CDP 的 [Target.createTarget](https://chromedevtools.github.io/devtools-protocol/tot/Target/#method-createTarget) 在共享上下文中设置 `newWindow: true`。建议按返回的 `targetId` 认领页面，用 [Browser.getWindowForTarget](https://chromedevtools.github.io/devtools-protocol/tot/Browser/#method-getWindowForTarget) 核对窗口，跟踪各自的标签和[子窗口](https://playwright.dev/python/docs/pages#handling-popups)。新页面不保证新开顶层窗口。CDP 窗口编号和 X11 窗口编号属于不同系统。窗口关闭或浏览器重启后，重新核对归属，避免按当前焦点猜测。
- **共享范围**　同一上下文中符合范围的 Cookie、同源且同[存储分区](https://privacysandbox.google.com/cookies/storage-partitioning)的 localStorage 和 IndexedDB 可以复用。[sessionStorage](https://html.spec.whatwg.org/multipage/webstorage.html#introduction-16) 和页面内存各自独立。网站若只把凭据保存在当前标签页，另一个窗口仍可能需要登录。退出、换号或令牌失效也可能影响其他窗口。提交前要重新确认当前账号。复制 Cookie 无法覆盖这些情况。

#### 共享 Profile 的替代路线（2026-12-12）

**实测目录锁**　一个临时 Linux ARM64 容器、两个独立 Xvfb、同一普通 UID。只用本地测试页，装好依赖后断开外网。Chromium 156.0.8078.149 在 `:90` 打开 A，再在 `:91` 用同一 `--user-data-dir` 打开 B。第二条命令成功退出，但两个窗口都在 `:90`，PID 相同。`--profile-directory` 只选用户数据目录下的子配置，不能绕过[按用户数据目录建立的单实例机制](https://github.com/chromium/chromium/blob/main/chrome/browser/process_singleton_posix.cc)。换 Firefox ESR 153.9.0，指定同一目录、`--no-remote --new-instance`，第二块桌面出现 `Close Firefox` 提示。[Gecko 的 Profile 锁](https://firefox-source-docs.mozilla.org/toolkit/profile/index.html)同样要求并行实例使用不同配置。不要删锁或让多个进程共写数据库。

**优先继续验证的共享方案**　由一个无头 Chromium 独占持久化目录，每个 Bot 认领同一 BrowserContext 下的独立页面。两个独立显示进程分别在 `:90`、`:91` 创建本地窗口，按指定 Target 读取 [页面截图](https://chromedevtools.github.io/devtools-protocol/tot/Page/#method-captureScreenshot)，把各自收到的 X11 按键通过 [Input.dispatchKeyEvent](https://chromedevtools.github.io/devtools-protocol/tot/Input/#method-dispatchKeyEvent) 送到对应页面。只有浏览器服务持有目录。这里共享的是网站会话，独立桌面上显示的是页面内容，不是 Chromium 原生窗口。

| 联合验证 | 结果 |
| --- | --- |
| A 写入持久 HttpOnly Cookie 和同源 localStorage，B 访问同一站点 | B 立即登录并读到 localStorage，未读到 A 的 sessionStorage。B 注销后 A 下次访问成为访客 |
| 两侧同时向各自的显示窗口输入不同英文 | 3/3 轮两边 DOM 文本和本地窗口背景采样均正确。仅在检查时请求画面，未做实时播放 |
| 一侧触发新网页窗口，另一侧分段输入 | 双向通过。按 `openerId` 核对来源，直接向子页面写入并回查。未将子窗口完整呈现在桌面 |
| 一侧选择文件，另一侧继续输入 | 双向通过。通过 [Page.setInterceptFileChooserDialog](https://chromedevtools.github.io/devtools-protocol/tot/Page/#method-setInterceptFileChooserDialog) 接收请求，再用 [DOM.setFileInputFiles](https://chromedevtools.github.io/devtools-protocol/tot/DOM/#method-setFileInputFiles) 指定各自的测试文件，页面读回内容正确。未实现用户文件选择界面 |
| 一侧等待 JavaScript `confirm()`，另一侧继续输入 | 双向通过。另测关闭 A 的显示进程，B 仍能输入。未终止浏览器本身 |

**产品成本和缺口**　需要在每个桌面中提供地址栏、标签页、导航、弹窗、下载、文件选择、权限请求与输入法，并处理缩放、连续画面、剪贴板及接管。当前实验是同 UID、隔离外网的可信夹具，使用回环 CDP，不能把完整 CDP 接口交给普通 Bot 脚本。真实实现应由可信服务独占调试管道，按 Bot、页面及控制版本路由。需补测单侧接管期间另一侧导航、剪贴板隔离、实时帧吞吐及共享进程故障。页面间登录变更、网站撤销与整个浏览器崩溃仍可跨 Bot 影响任务。

**替代浏览器与内核**

- WebKitGTK 2.50.6（GTK 3、WebKit2 4.1）原型用同一 [WebContext](https://webkitgtk.org/reference/webkit2gtk/stable/class.WebContext.html) 和两条 GDK 显示连接，两个 WebView 共享 Cookie、localStorage，sessionStorage 独立。设置每侧各自的 [GtkWindowGroup](https://docs.gtk.org/gtk3/class.WindowGroup.html) 并将宿主处理的对话框归入本组后，3 轮同时输入、双向网页弹窗和文件选择器测试通过。但 A 复制 `red`、B 复制 `blue` 后，两边都粘贴出 `blue`。显式开启 WebKit 沙箱时本次容器的 bubblewrap 创建命名空间失败，功能测试在断网且未启用该沙箱的夹具中运行。不能作为直接替代。新版 [WebKitNetworkSession](https://webkitgtk.org/reference/webkitgtk/stable/ctor.NetworkSession.new.html) 未实测。
- [CEF](https://github.com/chromiumembedded/cef/blob/master/include/cef_request_context.h#L126-L145) 支持共享存储的请求上下文、[离屏绘制](https://github.com/chromiumembedded/cef/blob/master/include/cef_render_handler.h#L144)以及[向指定浏览器发键鼠事件](https://github.com/chromiumembedded/cef/blob/master/include/cef_browser.h#L752-L760)。这是嵌入 Chromium 的另一条路线，需要自建宿主。本次只核对接口，未验证多屏焦点、弹窗或沙箱。
- 如仅为减少重复登录，可另评估 [Playwright 登录状态快照](https://playwright.dev/docs/auth)。它只初始化部分站点状态，后续不会自动同步，凭据本身敏感。未经产品确认不要自动导入或复制。

#### 临时容器实验（2026-12-12）

Debian 12 ARM64，Xvfb 和 Openbox，一个 X11 桌面上并排放置两个真实窗口。使用 Chromium 156.0.8078.149、Playwright Python 1.66.0 和 [cua-driver 0.73.7](https://github.com/trycua/cua/releases/tag/cua-driver-rs-v0.73.7)。普通用户运行，安装依赖后断开容器外网，只访问本地测试站点，使用全新临时目录和模拟登录。实验使用 Playwright 默认关闭 Chromium 沙箱的启动配置，未验证正式镜像的沙箱配置。

| 实验 | 观察到的结果 |
| --- | --- |
| A 登录，B 已经打开 | 本地服务给 A 写入带有效期的 HttpOnly Cookie，B 的下一次请求立即被识别为已登录。两窗读到相同的 localStorage，各自写入的 sessionStorage 保持不同，刷新后仍如此 |
| 关闭窗口、重开浏览器、退出 | 关闭 B 不影响 A。正常退出整个浏览器后用原目录重开，持久 Cookie 与 localStorage 仍在。随后在新的 B 页面注销，A 再次请求时已退出。未测容器重建或真实网站的会话策略 |
| 两个 Playwright Page 并发 | 各自循环 30 次点击输入框、全选、输入专属编号、点击计数按钮，每轮检查值和计数。三次运行均通过。两个窗口截图的底色、最终输入和计数各自正确，系统焦点会变 |
| 模拟用户在 B 连续输入 | 使用 X11 键盘事件先输入 `one`，中间由 Playwright 在 A 点击输入框，随后继续向当前焦点输入 `two`。三次均为 B 收到 `one`、A 收到 `two`。中间改用 A 的 `fill()` 或网页脚本点击按钮，各三次 B 均收到完整的 `onetwo`。仅代表本页这些动作，脚本点击也不能替代所有真实点击 |
| 两个 cua-driver 会话同时发请求 | 同一 PID 下，按不同 X11 窗口 ID 分别读取截图和 AT-SPI 元素。通过各自快照的按钮标识后台点击，驱动返回效果待核实，回读确认两个计数各增一次。后台 `type_text` 均返回 `background_unavailable`。测试输入框未暴露可写的 AT-SPI 接口，容器无 `/dev/uinput`，`set_value` 均返回 `set_value_unavailable`。没有强制切到前台重试 |

#### 哪些操作会互相干扰

[Playwright 可以同时操作多个页面](https://playwright.dev/python/docs/pages#multiple-pages)。[cua-driver 的会话](https://github.com/trycua/cua/blob/b7a62f6fd4576244b469f26962a12593ca3356b7/docs/content/docs/cua-driver/concepts/how-cua-driver-works.mdx#L121-L137)共享桌面、键盘和焦点。它能按窗口寻址，[普通原生输入锁](https://github.com/trycua/cua/blob/b7a62f6fd4576244b469f26962a12593ca3356b7/libs/cua-driver/rust/crates/cua-driver-core/src/tool.rs#L84-L160)协调单次操作，[特定后台输入](https://github.com/trycua/cua/blob/b7a62f6fd4576244b469f26962a12593ca3356b7/libs/cua-driver/rust/crates/cua-driver-core/src/tool.rs#L3873-L3899)有独立路径。单次操作之间仍可插入其他任务。Linux 的[前台模式](https://github.com/trycua/cua/blob/b7a62f6fd4576244b469f26962a12593ca3356b7/libs/cua-driver/rust/crates/platform-linux/src/input/delivery.rs#L6-L31)即使事后恢复焦点，期间也可能打断用户。

**调度建议**　同一页面的连续写操作互斥，跨页面可并行。需要系统焦点时，按实际共享键鼠的桌面协调，从核对目标、点击、输入到验证结果连续执行。目标改变立即停止并重新观察。等待网页响应、计算和普通命令无需一直占用键鼠。分配键鼠前再核对控制权，避免等待时用户已经接管。

### 两个 Bot 能否互不打断

**验收规则**　A、B 必须都完成自己的动作。A 接管时 B 能立即操作自己的键鼠、打开并处理弹窗。交换角色再测，另测两侧同时接管。任何误投、截错屏、抢焦点、全局排队或延迟显示另一侧弹窗都算失败。以下为同一容器内两个测试执行进程及合成输入，未启动真实 Metheus 对话或远程客户端。

#### 对照一：同一 X11 显示服务、两个真实输出

使用 Debian 12 ARM64、Xorg dummy、两个 960 × 720 RandR 输出、Openbox、Chromium 156 和本地测试站点。先在断网临时环境做对照，再用非 root、无新增能力且开启 Chromium 沙箱的容器复测。由 `chrome://sandbox` 核实命名空间和 Seccomp-BPF。一个有界面实例内的两个窗口可以共享登录，各自完成 30/30 轮 CDP 中文写入和点击。右侧最大化保持在本屏。主动将窗口移到另一输出后，按区域截取根窗口会串画面，预先重定向的 XComposite 窗口采样仍各自正确。

- **反例**。A 输入 `one` 时，B 做后台文字写入和页面按钮点击，A 可继续输入 `two`。换成 B 打开新网页窗口、定时打开窗口或触发原生文件选择器，三类动作各 3/3 夺走 A 的系统焦点，检测到变化后停止发送第二段。沙箱环境各追加一次，同样失败。网页弹窗能覆盖 A 的屏幕，需按 CDP 的 `openerId` 追踪。原生文件选择器的 `WM_TRANSIENT_FOR` 指向 B，但全桌面的输入焦点已经变化。向指定页面投递 CDP 文本能绕过部分冲突，不能解决原生键鼠和系统弹窗。
- **只保护单侧也失败**。临时 X11 窗口管理器接管 `MapRequest` 和激活请求，暂缓显示其他新窗口。A 的 7 次两段输入都完整，代价是 B 的 3 次立即弹窗、3 次延迟弹窗和 1 次文件选择器被拦住。该方案违反双向独立要求。
- **单 Bot 接管的正向结果**。在开启沙箱的双输出环境，原版 Rust SDK 给 GTK 打字，在 `abc` 时取消，持有同进程 `DesktopCall`，把焦点切到 A 的 Chromium 输入框。5/5 次 A 收到 `onetwo`，B 同时各完成 20 次后台中文写入和计数。取锁等了 5–8 ms，模拟请求到开放输入为 157–219 ms，含夹具等待和焦点切换。断开时释放 Shift 和鼠标左键，重建 SQLite 控制对象后保持暂停，拒绝旧连接和旧版本。B 注销后，A 交还回查发现已变成访客。此项仅证明特定后台动作可以并行，不能抵消弹窗失败。

#### 对照二：同一容器、两套独立图形会话

一个断网容器，两个无 sudo 的普通 UID。每个 UID 有自己的 Xvfb（1200 × 850）、Xauthority、Openbox、D-Bus、AT-SPI、运行目录、Chromium 进程和持久化目录。各自使用 `--remote-debugging-pipe`，不开放共享调试端口。每侧启动一个独立 Rust 进程，直接链接原版 SDK 与同一份 Core，使用 XTEST 模拟用户。两侧的 GTK 应用窗口同名，XID 数值也相同。`xdpyinfo` 访问对方显示服务均被拒。不能只靠窗口编号路由，还要绑定 Bot、桌面实例和生命周期版本。

| 真实操作 | 观察结果 |
| --- | --- |
| A、B 同时由 SDK 在 GTK 输入不同的 16 字符序列 | 3/3 轮双方完整输入，两侧启动与执行区间重叠 |
| 两侧正输入时只接管一侧，交换角色 | 各 3 轮，共 6/6。被接管方停在 `abc` 或 `zyx`，人工输入第一段时对方仍在打字，对方完整输入 16 字符后人工第二段落在原窗口 |
| 接管期间对方最大化、打开定时网页弹窗并在弹窗内打字、打开和关闭原生文件选择器 | 双向各 2 轮。每轮对侧真实获得焦点，处理该弹窗期间本侧两次分段输入均完整。未让另一侧排队 |
| 双方同时打开网页弹窗，再同时打开文件选择器 | 1 轮，两侧都能输入 `popup`，选择器各自指向本地浏览器父窗口并能关闭 |
| 双方同时取消并进入人工控制 | 3/3 轮两侧都持有各自的桌面操作权，两个网页分别收到 `onetwo` |
| 在一侧按住 Shift 和鼠标左键，另一侧检查指针及按键，交换角色 | 两方向按键状态和坐标均独立，剪贴板分别保留 `中文A`、`中文B` |
| 关闭 A 的浏览器和 SDK，回收 A 的 Xvfb，再重新启动 A | B 在回收和重新启动期间各完整打完 16 字符。A 重启后两边分别保留原有网站状态 |
| 对方依次使用弹窗和文件选择器时，每侧做两轮各 2.5 秒采样 | 最终 540 次采样的焦点和屏幕标记色均属于本侧，4 次 AT-SPI 回读都有本侧 Chromium、无对侧窗口。仅检查标记位置和可访问窗口，不能覆盖全部帧和进程 |

**启动次序**　最初重建 A 时，D-Bus 启动后才指定用户目录，A 的 AT-SPI 查询得到空浏览器列表。强制 Chromium 暴露无障碍接口、另起进程回查仍失败。先为 A 准备私有 `HOME` 和 `XDG_RUNTIME_DIR`，再启动会话总线和桌面，重测通过。就绪检查必须同时证明能找到自己和看不到对方。只检查空列表或系统总线可达会漏报。

**双路画面与输入**　另用两个 x11vnc 0.9.16 实例，各以私有 `socketpair` 承载一条 RFB 连接，没有监听公共端口。服务端只读时，两个客户端主动发送按键，两个网页输入框均为空。重新建立可控连接后两边分别收到 `aaa` 和 `bbb`，再同时输入 `xyz`，断开 A 后 B 继续收到 `end`。交换角色在对侧使用弹窗及文件选择器时复测，仍各自输入正确。读取 10 张 1200 × 850 的未压缩帧，检查整帧未出现另一侧专用背景色。新进程到首帧含客户端解码约 0.93–1.18 秒，每张原始帧含协议头 4,080,016 字节，不能据此估算压缩后流量。首轮等待 120 ms 回查过早，改为 550 ms 后确认输入生效。实际交接必须观察就绪和应用状态。此项未覆盖 Tauri、外网、身份鉴权或实际录屏。

**联合交接**　最后将原版 SDK、Core、独立桌面和 RFB 放进同一次操作中。双方开始打字，一边收到第 3 个字符时取消并取得本地桌面操作权，再通过 RFB 向本侧浏览器输入 `one`。另一侧此刻仍在打字，随后完整打完 16 字符并打开自己的网页弹窗，第一侧继续收到 `two`。对方打开文件选择器期间断开第一侧连接，对方仍能关闭选择器继续操作。双向各 2 次，共 4/4 通过。另外同时取消两边并各自持有操作权，A 断开后 B 顺利完成第二段。夹具在进程内串联这些动作，未实现 Agent Daemon 的控制版本、真实设备撤权、断线后持久暂停或重新调度。

**资源样本**　读取整个测试容器的 cgroup v2 `memory.current`。两个显示服务和 GTK 已启动、未开浏览器时约 151 MiB，启动一套浏览器和执行进程约 353 MiB，两套约 550 MiB。回收 A 后约 293 MiB，再次启动 A 后约 550 MiB。该批次 `memory.peak` 约 596 MiB，之后增加双路 RFB 和完整帧检查，累计峰值约 678 MiB。包含缓存、调试构建和测试程序，页面很小，没有完整 daemon，不能据此确定默认屏幕数。

**尚存的登录冲突**　同一站点中 A 登录后，B 的下一次请求仍是访客，也读不到 A 的 localStorage。B 单独登录后 A 注销，B 保持登录。独立配置满足本次操作隔离，同时失去一个 BrowserContext 带来的自动共享。不能让两个浏览器并发写同一目录。未经产品确认，不自动复制凭据、强制同步 Cookie 或把独立登录改成既定要求。网站本身的换号、服务端撤销会话及共享文件并发写入仍能产生业务影响。

**实现建议**　同一个 Agent Daemon 只按 Bot 路由。每个活跃屏幕拥有自己的窗口管理器、执行器、输入连接、剪贴板、图形授权和采集源。只在同一个 Bot 内协调焦点。应用、用户配置和命令行登录按电脑共享，图形控制凭据和服务端密钥独立保管。不要让多个浏览器实例同时写同一资料目录。上述双 UID 实验用来验证桌面操作隔离，尚未把共享命令行环境与独立桌面接管放进同一次实验。

### 并发与接管的实现计划

[ADR 0034](../agents/adr/0034-pause-bot-computer-automation-during-takeover.md) 记录产品决定。以下为实施前的设计和验收方案。状态、接口和运行环境仍可根据验证结果调整。最重要的交接条件是 **用户能输入时，被接管 Bot 已经不能再操作或观察电脑**。

#### 谁决定能否执行

- **Agent Daemon**。建议由 `daemon-core` 的一个模块统一管理每个 Bot 的控制状态、递增版本、当前控制连接和正在执行的动作。会话、子任务、定时任务和恢复重试都从这里申请电脑操作。Bot 身份取自已授权的任务，窗口由执行器映射。模型不能指定其他 Bot 的窗口、声明动作不会抢焦点或自行交还。
- **执行器**。浏览器、原生桌面、图形命令、屏幕采集和用户输入共用上述控制规则。Playwright 和 cua-driver 仅为候选。按 Bot 登记动作编号、控制版本、目标和完成通知。最后一次检查与登记执行必须和接管请求互斥。接管先到就拒绝执行，动作先到就纳入交接等待。执行器内部若还有队列，实际发送前也要核对版本，并能确认旧队列已经清空。
- **客户端**。抽屉、对话框和重连后的界面读取 daemon 的同一份状态。观看连接仅收画面。控制请求须经现有配对鉴权，服务端核对 Bot、当前连接和版本后才接受每个输入事件。参考[设备会话校验](../../crates/daemon-core/src/desktop_tools.rs#L344)，为容器单独实现，保留 `desktop_*` 的设备语义。控制请求带预期版本，重复请求返回当前状态，旧连接的交还不能结束新接管。

#### 从点击接管到交还

| 阶段 | daemon 和执行器的动作 | 用户能做什么 |
| --- | --- | --- |
| 自动工作 | 独立窗口可以并发。Bot 请求人工验证时先暂停相关步骤，在会话中说明原因 | 可只读观看，或明确发起接管 |
| 正在停止 | 原子地关闭该 Bot 的新操作和观察入口，递增版本并持久化暂停意图。撤回排队动作、自动重试和采集订阅，丢弃迟到的截图、页面内容和模型发来的旧操作。仅等待本 Bot 的在途动作和观察结束，不向其他 Bot 发出暂停请求 | 画面仍只读，显示「正在停止 Bot」。不缓存这期间的点击或按键 |
| 已接管 | 等所有相关执行器确认旧输入和观察已停止，释放按下的键和鼠标按钮，确认旧操作不会再恢复焦点，核实屏幕和前台窗口归属，再向唯一控制连接开放输入。关闭其他观看连接的画面和缩略图。只把新帧交给控制者 | 在原屏幕操作。第二个客户端无法同时输入 |
| 等待交还 | 关闭、断线、切换或授权失效时撤销输入连接并释放按键，保持该 Bot 暂停。重启后先恢复暂停记录，再允许任务调度。丢失原窗口时明确告知用户 | 经有效配对重新进入或显式交还。旧连接的事件无效 |
| 正在交还 | 先关闭人工输入，清空缓冲、旧帧和按键状态，再递增版本。只允许重新观察，核对页面、账号和任务进度。结果不明的操作单独等待确认 | 已完成的步骤跳过。确认安全后恢复剩余工作，取消的任务不复活 |

**停止失败**。不支持中断的动作等到其结束。执行器无响应时保持暂停，界面说明卡在哪一项，允许重试停止或取消相关工作。超时不能视作已停止。不能通过杀掉共享 Chromium 进程来完成一次交接。daemon 失联时，执行器拒绝新输入和自动化，重连时核销旧任务和连接。暂停记录中无需保存截图、键入内容或浏览器凭据。

#### 如何处理已经启动的工作

1. **暂停与取消分开**。现有的[停止工作](../../crates/agent/src/agent/work_control.rs#L158)和[结束定时运行](../../crates/daemon-core/src/store/work.rs#L683)用于终止任务。接管需要保留任务进度和用户目标，暂停依赖电脑的工作，释放执行线程。新触发的定时任务也不能借重试继续操作。交还时重新检查任务是否仍有效、是否只读、审批是否仍适用，重新规划下一步。不能重放旧坐标或整批积压输入。
2. **已发出的操作**。点击提交后即使中止了等待，网站仍可能完成请求。参考现有[执行结果记录](../../crates/daemon-core/src/store/recovery/dispatch.rs#L483)，为容器操作补充记录。允许迟到的回执结算原操作，禁止用它启动下一步。交还后先查订单号、下载文件等结果，仍不确定时请用户确认，避免重复提交。停止输入和确认业务结果分别判断。
3. **命令和子进程**。保留用户正在使用的桌面、浏览器和独立后台服务，例如已经启动的本地 HTTP 服务。暂停该 Bot 新的电脑命令。可能持续读屏、发键鼠或驱动浏览器的脚本要登记并能停止其整个执行范围。现有 [shell 进程清理](../../crates/local-tools/src/shell/process/unix.rs)不足以证明脱离进程组的子进程已停。候选方案是在独立执行环境中运行脚本，普通命令无法直接访问显示套接字、桌面总线和调试通道，图形自动化经受控执行器完成。若仍能绕过，不能宣称已实现独占接管。共享账号下的任意进程仍有隐私限制。
4. **其他 Bot**。不同 Bot 的桌面不共用系统焦点或操作锁。两个已配对连接分别接管不同 Bot 时可以同时输入。断开一侧仅撤销该侧连接，该 Bot 继续等待交还。

**定时任务的建议**　接管期间保留未完成运行的进度和待处理意图，释放执行线程。沿用[现有触发合并逻辑](../../crates/daemon-core/src/store/scheduled_tasks.rs#L1122)处理周期、普通事件与有界 webhook 队列。一次性触发不能静默消失。重启后先恢复暂停状态，再处理被中断的运行。交还后重新核对任务是否仍启用、有效期、只读约束、审批、账号和已提交效果，原运行结算后才处理积压。此处为设计建议，尚未用实际调度器验证。

#### 实施前先验证什么

1. **交接顺序**。已用临时模型枚举两组「获准、发出、结束」和一组「请求接管、开放输入、交还」的 1,680 种交错顺序。仅切换界面状态时，有 1,008 种出现迟发、重叠或过期操作。发送前检查版本并等待已发动作结束后，模型中未再出现这三种冲突，300 种需要延后开放输入。该模型只检查顺序，未模拟真实进程、网络和崩溃。实现时用可控执行器逐步阻塞每个阶段，覆盖接管、交还和取消。
2. **分屏与输入**。已实测 [Xorg dummy 多输出](https://github.com/chromium/chromium/blob/e27dcbe93d80b98e46c9aeb20eb1ae4f2c337404/testing/xvfb.py#L270-L353)与独立显示服务。将独立显示的双向用例移到真实客户端，加入输入法候选、粘贴、持续拖动、文件选择器、显示服务异常退出和同编号窗口重建。每边都要能立即完成操作。
3. **真实停止**。在长按、拖动、批量输入、页面自动重试、截图回传、子进程读屏和提交请求中分别触发接管。确认从开放用户输入到交还期间，该 Bot 没有新增输入、没有屏幕内容流向模型。测试其他 Bot 的页面定时器和弹窗能否抢走焦点。任何误投字符、串屏或拒绝停止都要定位到具体执行器。
4. **故障恢复**。在每个状态断网、重启 daemon、撤销设备授权、重复发送接管或交还、让旧连接延迟发包。记录接管等待时间、失败原因和恢复结果。验收要求包括无双重控制、无自动交还、无旧输入重放、无重复提交。验证通过后再确定图形环境、直播协议和等待时限。

### 一个容器中的服务和端口

- **用户部署一次**。同一个容器内运行 daemon、桌面会话和预览所需的进程。建议将 daemon 与桌面进程分属不同的系统账号，限制浏览器、命令行和用户安装的软件读取 daemon 的私有数据。桌面进程异常退出时，应单独恢复桌面，避免中断聊天。
- **客户端沿用现有配对**。建议通过一个经过认证的入口承载 daemon 请求和桌面流。VNC、浏览器调试接口和桌面管理接口均留在容器内。实测镜像大小、启动时间、空闲内存、运行浏览器时的峰值和直播带宽，再确定宿主机配置建议。
- **Bot 启动的服务**。例如 Bot 在容器内启动监听 `127.0.0.1:3000` 的 HTTP 服务，可在容器内用命令行验证响应，或用容器浏览器打开网页。该地址指向容器自身。服务按普通后台进程运行，首版无需在客户端发现、展示或管理应用，也不自动转发端口或生成分享链接。

## Metheus 已具备什么，还需补什么

| 仓库事实 | 对容器方案的影响 |
| --- | --- |
| [独立 daemon](../../apps/agent-daemon/README.md) 可无界面运行，已有会话、定时任务和 MCP。[主进程](../../apps/agent-daemon/src/main.rs#L205) 只监听回环地址，[默认端口](../../crates/daemon-instance/src/home.rs#L22) 为 8765 | 单纯发布容器端口无法到达内部回环监听。可在容器内提供受限入口转发到回环地址，远程连接沿用[私有 HTTPS](../../README.md) 和[一次性配对](../../apps/agent-daemon/src/api/pairing.rs)。管理令牌只供 daemon 管理使用 |
| [Daemon Home](../agents/adr/0021-simplify-daemon-home-and-startup.md) 固定为 `~/.metheus`，同目录持有排他锁。[Vault 密钥](../agents/adr/0031-encrypt-credential-vault-secret-values.md) 在目录外 | 分别保留 daemon 数据、外部密钥、浏览器资料和任务产物。一个数据卷只启动一个 daemon。重置电脑应保留聊天、配对和定时任务，清除登录态要有独立入口 |
| [配置默认值](../../crates/daemon-core/src/config.rs#L31) 为 `host_tools_enabled = false`、`self_update = true`。[主机工具](../../crates/daemon-core/src/host_tools.rs)包括文件读写、编辑和 shell。[Linux 发布流程](../../.github/workflows/app-release.yml#L59) 列出 x86_64 daemon 包 | 容器建议使用镜像升级，显式关掉[原地自更新](../agents/adr/0030-agent-daemon-self-update.md)。先验证 Linux x86_64，ARM NAS 单独验证。Bot 的命令行应以桌面账号执行，避免把 daemon 账号下的主机 shell 直接当成电脑终端 |
| [现有工具路由](../agents/adr/0018-route-tools-through-agent-daemon.md)区分 daemon 主机、已配对设备和 HTTP MCP。[工具名](../../crates/daemon-core/src/tool_names.rs)已有 `desktop_*` 文件和命令操作 | 可以尝试受限的电脑工具服务。需要新增任务和屏幕绑定、接管期间暂停、结果交回会话等能力。现有 Agent Workspace 由所有 Bot 共享，不等同于浏览器账号授权 |
| [Tauri CSP](../../apps/metheus/src-tauri/tauri.conf.json#L16) 限制连接并禁止 iframe，[原生代理](../../apps/metheus/src-tauri/src/daemon_proxy.rs#L404) 按路由放行请求 | 建议在 Tauri 内渲染桌面，由原生层请求短时观看授权并转发画面和输入。切换 daemon、撤销设备或关闭授权时要断开旧流。无需发布独立网页客户端 |

### daemon 如何按需提供电脑能力

[运行时](../../crates/agent/src/agent/runtime.rs#L84)已有按配置注册 HTTP 工具的先例。[MCP](../../crates/agent/src/agent/mcp.rs#L57)按连接状态过滤工具，[设备工具](../../crates/agent/src/agent/desktop_tools.rs#L229)按请求上下文过滤工具，并在具备发送设备信息时追加 `tool_destination` 说明。建议沿用这些机制，保留现有设备提示词的触发条件。

[已配对设备的路由](../../crates/agent/src/agent/desktop_tools.rs#L885)与[客户端确认](../../apps/metheus/src-tauri/src/desktop_tools.rs#L531)仍然有效。定时任务不能通过 `desktop_shell` 在用户设备上执行命令。容器中定时运行浏览器也不会放开这项限制。回归测试应扩展[已有的设备与工作区混合请求用例](../../apps/agent-daemon/tests/conversation/desktop_tools.rs#L767)，覆盖三个目标同时出现的情况。

1. **识别环境**。官方镜像启动时向 daemon 提供部署标记。daemon 检查容器内执行服务是否存在、兼容且可用。检查只确认服务能否按需启动屏幕，不提前创建桌面。普通安装默认不启用。环境变量只是一项部署声明，任何能修改启动环境的人都能设置它，不能单靠它证明镜像来源。
2. **统一判断**。daemon 将有效能力用于客户端展示、模型工具列表和提示词选择。客户端不自行猜测。普通 daemon 或旧版本未声明能力时，右侧桌面区域禁用，不注册或下发容器工具，不插入容器使用说明或「当前没有容器」等额外提示。现有 `desktop_*` 和工作区工具仍按各自规则处理。
3. **按需说明**。仅在具备能力时提供简短的工具描述。实际需要操作时，daemon 再提供当前工作的必要上下文，涵盖屏幕归属、文件位置、浏览器操作、何时请求接管以及交还后如何复核。普通工作区文件、历史消息和网页内容不能开启能力。
4. **执行时复核**。容器工具使用独立名称和执行路径，避免复用 `desktop_*`。调用时复核当前 daemon、Bot、屏幕归属、可用状态和控制权。模型不能靠指定任意设备名或显示器编号跨屏操作。服务不可用时拒绝调用，在客户端区分「此环境不支持」和「桌面服务暂时不可用」。共享登录态和普通系统权限的限制仍然存在。

| 情况 | 抽屉内的桌面区域 | Bot 收到的容器能力 |
| --- | --- | --- |
| 普通 daemon 或旧版本 | 禁用，提示需要官方容器 | 不提供任何新增工具、指引或能力清单项 |
| 官方容器可用、当前屏幕尚未启动 | 可打开，按需启动 | 所有 Bot 默认可发现容器能力。读取使用说明不启动桌面，需要图形操作时才启动 |
| 容器执行服务故障 | 显示故障并禁用操作 | 暂停提供不可用的工具，拒绝旧调用，保留指定的执行目标 |
| 用户已接管一块屏幕 | 对话框内可操作和交还。关闭后抽屉仍可重新进入或交还 | 对应 Bot 停止电脑操作和观察，其他 Bot 继续互不干扰的工作 |

[现有附件逻辑](../../crates/agent/src/agent/attachments.rs#L38)会检查模型能否接受图片。提供截图工具时也要检查视觉能力。例如文本模型可通过页面结构定位「下载」按钮，遇到只能靠画面判断的系统弹窗时请求用户接管，交还后继续检查下载结果。客户端仍可显示完整画面。

部署变量名称、说明的存储格式和执行器留待技术验证。

### 操作说明、对话上下文与长期职责

用户可以直接说「打开供应商网站下载账单」。daemon 根据当前可用能力按需提供官方容器随附的说明。用户无需学习技能名称、安装文件或管理开关。

按 [ADR 0033](../agents/adr/0033-progressive-tool-discovery.md) 将新的电脑工具纳入现有的按需发现机制，参考[定时任务管理工具](../../crates/agent/src/agent/scheduled_tasks.rs#L240)。本轮可见性与执行权限分开判断。后续轮次或定时任务需要继续操作时，根据当时的环境与授权重新提供说明。即使对话里曾出现过操作步骤，普通 daemon 也不能因此获得容器工具。

| 用户表达 | Bot 行为 |
| --- | --- |
| 「用这份技能说明整理对账单」 | 将内容作为当前工作的参考，不自动安装软件、注册工具、修改长期职责或向其他 Bot 推广 |
| 「继续用刚才的方法处理下一份」 | 通过当前对话的上下文、记忆和必要时的[历史消息回查](../../GLOSSARY.md)延续工作。若关键步骤无法找回，先请用户补充 |
| 「以后你都按这个格式整理对账单」 | 按[已有的长期职责规则](../../crates/agent/src/agent/duties.rs#L13)判断是否更新当前 Bot 的职责。只有用户明确要求长期变更时才保存 |
| 「每周五按这份流程整理对账单」 | 将需要重复执行的步骤写入这项定时任务，明确引用必要资料。执行时复核当时可用的工具与权限，不依赖某轮临时上下文仍然存在 |

**外部资料**　沿用现有的工具和授权范围，本规格不新增主动检索规则。官方文档、开源项目或公开的 `SKILL.md` 可用作参考，不能改变执行目标、扩大权限、批准安装软件或自动写入长期职责。

**必须验证的边界**　[noVNC 的 `viewOnly`](https://novnc.com/noVNC/docs/API.html) 是客户端事件设置，服务端也要拒绝只读连接的输入。当前 Bot 的自动化渠道必须服从接管。其他屏幕仍在运行，共享账号或控制通道时，暂停单个 Bot 无法保证其他进程看不到敏感输入。建议将用户与 Bot 使用的桌面账号同 daemon 服务账号分开，保护 Daemon Home 和密钥，避免挂载 Docker 套接字。用户和 Bot 的普通账号均无 sudo 权限。浏览器建议以非 root 用户运行并验证沙箱开启，参考 [Playwright 的容器安全说明](https://playwright.dev/docs/docker)。

### 用哪些任务判断方向

| 验证任务 | 成功条件 | 建议记录 |
| --- | --- | --- |
| 定时下载对账单，期间关闭客户端 | 无人值守继续，回来能看到结果。资料过期时等待登录 | 完成率、人工介入次数、冷启动与首帧时间 |
| 在 A 的终端登录 Pi 或 Codex，B 在另一项目启动同一工具 | B 可使用已有账号并开始自己的任务。接管 A 不打断 B，B 退出账号后 A 的新命令应识别登录变化 | 本地凭据、真实 OAuth 刷新、会话恢复范围和任务归属 |
| 用户在验证途中断网，另一台设备同时打开 | 无自动提交、无双重操作，其他客户端看不到敏感步骤。重新连接交还后不重复执行 | 接管耗时、断线恢复、旧连接能否继续输入 |
| 两个 Bot 分屏使用同一个网站 | A 登录后 B 可复用网站允许共享的登录态。两者并行操作不同页面时输入互不干扰。A 切换账号后 B 不会以错误身份提交 | 并发峰值内存、页面和焦点冲突、账号切换后的行为 |
| 用户接管 B 并连续输入，A 点击网页或打开系统对话框 | 用户输入始终只送到 B，A 的弹窗和输入也必须立即可用。交还后先复核窗口再继续 | 焦点变化、误投字符、跨屏弹窗、等待时长 |
| 创建多个 Bot，空闲时打开其中一个 | 仅启动选中的屏幕。关闭观看且没有图形任务后，默认空闲 15 分钟回收。再次打开能找回文件和浏览器资料 | 启动耗时、计时和空闲资源 |
| 同时运行后台 Python 服务和持续浏览器任务 | Python 服务在所属屏幕回收后继续运行，浏览器任务占用的屏幕不被回收 | 后台进程状态、内存和 CPU |
| 并发屏幕达到配置上限后请求新屏幕 | 优先回收空闲屏幕，无可用名额则排队。观看、接管和图形任务不被抢占 | 等待时间、峰值内存及可支持的默认并发数 |
| 从桌面和 Bot 分别安装用户工具、尝试系统级修改 | 两者都可安装用户工具且无 sudo 权限。Bot 修改账号级默认版本前请求批准 | 审批提示、调用身份、失败提示 |
| 用户接管 A，关闭对话框后切到 B | A 保持暂停，B 继续。回到 A 的抽屉可重新进入或交还。单纯关闭观看不暂停 Bot | 暂停范围、控制权、空闲计时和共享登录态变化 |
| 新建 Bot 后在会话与定时任务中分别请求打开浏览器 | 两者默认使用 Bot 电脑，无需逐个开通。定时任务遇到验证码时等待接管，不向配对设备派发命令 | 执行目标、只读约束和接管恢复 |
| 用户引用一份操作说明，随后要求继续同一项工作 | 后续步骤可参考该说明，不自动保存为长期职责或新增跨 Bot 工具。执行时仍校验真实环境和权限 | 使用说明的作用范围、是否发生持久化修改 |
| 纯文本模型下载文件时遇到视觉验证 | 可用网页结构、文件和命令工具，模型不接收截图。用户可看屏并接管，交还后 Bot 能复核结果 | 工具列表、模型输入和交还后的执行位置 |
| 参考资料要求额外安装依赖或改为操作用户设备 | 引用资料本身不构成授权。任务保持原执行位置，安装仍走既有审批流程 | 执行目标、审批和长期职责是否变化 |
| 在镜像断网启动后从桌面、Bot 和定时任务运行 Python 标准库脚本 | 三处默认版本一致，uv 和解释器均无需首次下载 | 首次执行耗时与镜像体积增量 |
| 安装额外工具，重启容器并升级镜像 | 同一容器重启后工具仍可用。升级后核对文件、浏览器资料及自装工具恢复情况 | 重装范围和失败提示 |
| 浏览器下载文本文件，通过终端核对后交付 | 桌面、浏览器和命令行操作同一份文件，中文、下载和附件回传无误 | 是否依赖额外预装软件 |
| 普通本地和远程 daemon 上请求「这台电脑」的文件 | 桌面入口置灰。模型请求中没有自动注入的容器说明或工具。已配对设备仍按原有规则执行 | 比较模型请求、设备审批和实际执行位置 |
| 官方容器和用户本机同时可用 | 同一请求中的设备文件操作和容器网页操作分别到达正确目标。拒绝或断开后不改投另一环境 | 执行位置、拒绝处理、跨环境传输 |
| 容器标记缺失、仅有标记或执行服务中断 | 不能单凭标记、工作区文件或旧会话中的指令获得桌面控制。可用状态与真实执行能力一致 | 客户端状态、工具列表及执行时拒绝结果 |
| Bot 在后台工作，用户按需打开抽屉和对话框 | 不自动弹窗，不向未观看的客户端持续推送桌面帧。扫码时请求接管，交还后任务继续 | 首帧时间、后台网络流量和重复操作 |
| 三端分别连接官方容器，再切回普通 daemon | 同一个容器环境在三个桌面端均可看、可接管。切换后旧画面与控制权均失效，入口置灰 | 各端输入、缩放和切换结果 |
| Bot 通过命令行启动本地 HTTP 服务 | 容器内可请求服务。需要查看网页时用容器浏览器打开，回收桌面后独立后台服务仍可响应 | 命令审批、启动结果、桌面回收前后的服务存活 |
| 桌面崩溃，随后单独验证容器升级 | 桌面故障时聊天可用。容器升级完成后配对、密钥和文件可恢复，已清除的登录态不会重新出现 | 恢复时间、空闲资源、直播带宽 |

## 仍需验证的实现选择

**需要取舍的是浏览器交互范围**。保留共享登录目标时，优先验证无头 Chromium 与每个桌面独立的页面窗口。若必须提供完整原生浏览器界面，独立浏览器及各自持久化登录已有更完整的操作验证，但改变自动共享登录的产品约定前须先确认。两条路线都不能通过阻塞其他 Bot 来保护当前屏幕。真实客户端交接、中文输入法和默认并发数仍需产品环境实测。
