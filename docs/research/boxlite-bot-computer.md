# BoxLite 能否承载容器里的 Bot 电脑

2026-12-17，基于 Metheus `96f8d8a7` 和 [BoxLite v0.17.0](https://github.com/boxlite-ai/boxlite/releases/tag/v0.17.0)。以现有 [Agent Daemon 容器](../../deploy/agent-daemon/README.md) 为部署基线。本文保留当时的可行性分析和实测记录。后续已选定[方案 B3](boxlite-external-daemon.md)作为本地与远程的统一设计方向，见 [ADR 0045](../agents/adr/0045-run-the-bot-computer-on-demand.md)。[v0.17.1 的本地 SDK 验证](boxlite-local-bundle.md)补充了镜像随包分发、停机和重启的实测。下文的容器基线、方案 A 试点和旧版部署选项仅供历史对照。方案 B 不提供 Docker 或旧版本兼容路径。

**BoxLite 可以免装 Docker，但单靠它无法覆盖 Metheus 当前三端的本地直接启动。** 原实验以远程 Docker 部署为对照。在具备虚拟化条件的机器上，可以试用一个持久 Box 承载一台 Bot 电脑，里面仍由同一个 daemon 管理多个 Bot Screen。现有图形执行器在 Linux Box 内跑通了。默认网络在本机可复现进程崩溃，完整镜像、配对和换版恢复也还没有验收。

## 用户只安装 Metheus，能否在本机启动 Bot 电脑

[BoxLite 的嵌入方式和内部架构](https://github.com/boxlite-ai/boxlite/blob/v0.17.0/README.md#architecture)允许应用自带运行时，无需用户安装 Docker Engine、Docker Desktop 或常驻的 BoxLite 服务。运行时在微型虚拟机内运行 OCI 容器，仍需提供来宾系统和应用文件。可以在发布时准备对应架构的[本地 OCI 包](https://github.com/boxlite-ai/boxlite/blob/v0.17.0/examples/python/02_features/use_local_oci_bundle.py)，随应用分发或首次使用时下载。若要求内部也完全不用容器，BoxLite 的标准路径不满足。

对照 [Metheus 发布目标](../../tools/release/app-release.ts)、[BoxLite 平台要求](https://github.com/boxlite-ai/boxlite/blob/v0.17.0/docs/getting-started/README.md)和 [v0.17.0 发行包](https://github.com/boxlite-ai/boxlite/releases/tag/v0.17.0)，本地运行有以下限制。

| Metheus 客户端 | 本机启动条件 |
| --- | --- |
| macOS Apple Silicon | macOS 12+ 有上游原生支持，应用打包、签名和实际启动仍待验证 |
| macOS Intel | 上游明确不支持 |
| Linux x86_64 | 需要当前用户能访问 `/dev/kvm`，并验证宿主沙箱和 DNS 兼容性 |
| Windows x86_64 | 无原生 Windows 运行包。官方路径要求在支持 KVM 的 WSL2 内运行，普通 Windows 安装不能假设具备该条件 |

如果目标是本地一键启动，可在满足条件的 macOS 和 Linux 上由 Metheus 启动随附运行时，等待来宾 daemon 就绪后沿用已有连接协议。Windows 可独立评估通过 [WSL 的发行版导入](https://learn.microsoft.com/en-us/windows/wsl/use-custom-distro)直接运行预制 Linux 环境，省去在 WSL2 中再开一层虚拟机，仍要先有 WSL2。此路径未实测。若允许电脑运行在远端，所有客户端都能沿用现有远程连接，无需在客户端准备虚拟化环境。

如果目标只是让用户观看和接管远程桌面，当前容器已经提供这条路径。BoxLite 的新增价值是把运行环境放到独立虚拟机内。它不解决同一个 daemon 下的 Bot 彼此读取文件和凭据的问题，也不提供现有的接管语义。[BoxLite 架构](https://github.com/boxlite-ai/boxlite/blob/v0.17.0/README.md) · [Metheus 信任边界](../../deploy/agent-daemon/README.md) · [术语定义](../../GLOSSARY.md#language)

## Daemon 放在 BoxLite 内还是外

**方案 B 让 daemon 在来宾关机期间继续调度工作。** 方案 A 能直接复用更多现有镜像、`host` 和接管链路。两者均未完成端到端验证。下文按一个 daemon、一台虚拟机、多个独立 Bot 屏幕比较，不假定每个 Bot 独占一台虚拟机。

### A · 宿主启动器管理 Box，daemon 在来宾内

```mermaid
flowchart TB
  UI[Metheus Desktop]
  subgraph H[用户电脑或远程服务器]
    L[Metheus 启动器与 BoxLite Runtime]
    F[宿主端口转发]
    subgraph VM[Linux 微型虚拟机 · Metheus OCI 镜像]
      D[Agent Daemon · 配对、对话、模型、调度、审批]
      E[Bot Screen Executor]
      S[独立屏幕与 Chromium 配置]
      W[工作区与 Shell]
      P[Daemon Home 和独立的 Vault 密钥卷]
      D <-->|子进程协议与私有 RFB| E
      E --> S
      S -->|下载| W
      D <-->|host| W
      D --> P
    end
    L -.->|启动、健康检查、停止| VM
    F <-->|只转发 8766| D
  end
  UI <-->|本机回环或远程 HTTPS| F
```

启动器可以随桌面安装包分发，也可作为服务器上的无界面程序。它负责验证镜像、挂载数据、控制 Box、等待 `/health` 并校验实例身份及协议版本。配对、令牌和接管继续由 daemon 处理。客户端不需要第二个宿主 daemon。后台模式要保证关闭窗口后运行时仍有人管理，不能让 Box 随界面进程意外退出。还需解决首次配对和优雅关机，不能把 8765 管理端口对外开放。

### B · 宿主 daemon 管理 Box，来宾只执行电脑操作

详见[方案 B 独立设计文档](boxlite-external-daemon.md)的逐项功能改动清单。选定的 B3 让同一套文件和命令工具服务于 Bot 电脑与用户指定的真实设备。本机随 daemon 启动，远端设备配对连接后默认可用，用户可逐台关闭。首版本机只使用 daemon 的运行账户，远端使用配对 Desktop 的账户，操作仍需遵守审批规则。同机 Desktop 复用设备身份，不另注册执行目标。首期将 daemon 与 BoxLite 部署在同一台机器上。

```mermaid
flowchart TB
  UI[Metheus Desktop]
  subgraph H[用户电脑或远程服务器]
    D[原生 Agent Daemon · 配对、对话、模型、调度、审批]
    P[宿主 Daemon Home 与独立 Vault 密钥]
    L[BoxLite Runtime]
    F[(共享 Agent Workspace)]
    D <-->|受限文件工具| F
    subgraph VM[Linux 微型虚拟机 · 电脑环境镜像]
      G[来宾代理 · 提议新增]
      E[Bot Screen Executor]
      S[独立屏幕与 Chromium 配置]
      W[挂载的工作区与 Linux Shell]
      G <-->|子进程协议与私有 RFB| E
      E --> S
      S -->|下载| W
      G <--> W
    end
    D --> P
    D --> L
    D <-->|设备 ID 与本机授权| Local[本机设备执行器]
    F <-->|virtio-fs| W
    L -.->|按需启动与安全关机| VM
    D <-->|私有通道 · 任务、文件、画面和接管输入| G
  end
  UI <-->|本机回环或远程 HTTPS| D
  D <-->|设备 ID 与已认证会话| X[远程设备执行器]
```

来宾代理是一种候选实现。可以复用 SDK 的命令和文件能力，但需要为执行器会话、取消、画面与输入设计跨虚拟机传输。宿主 daemon 持有配对令牌和审批状态，继续过滤 RFB 输入。代理只处理当前虚拟机获准的操作。关机前要检查活动任务、下载、用户观看、接管和未决操作，空闲屏幕回收不能直接触发整机关闭。

### 对同一批需求的影响

| 关注点 | A · Daemon 在 Box 内 | B · Daemon 在 Box 外 |
| --- | --- | --- |
| 本地与远程 | 共用启动器和完整镜像，区别是登录启动或服务器常驻、地址和 TLS | 共用 daemon 管理逻辑，宿主需要对应平台的原生 daemon 和可用的 BoxLite 后端 |
| 首次启动 | 镜像、虚拟机、daemon 都就绪后可对话 | 随 daemon 安装本地镜像。首次使用时自动创建持久 Box，连同当前 Bot 的桌面一起启动。普通聊天不等待 VM |
| 关闭客户端 | 后台模式下启动器须维持 Box，远程由服务器托管 | 后台模式下 daemon 可继续运行，远程同样独立于客户端 |
| 回收屏幕、关机和定时任务 | 空闲可关屏幕，整个 Box 关机则聊天和调度都停止。只靠内部调度器无法唤醒自己 | 关机后宿主 daemon 仍可调度和读写已授权的共享工作区。Linux 命令和开屏请求一并唤醒来宾与当前 Bot 的桌面，其他 Bot 不受影响 |
| 资源与响应时间 | 对话期间有常驻 VM 成本，执行器通信在来宾内部 | 纯聊天时可以释放 VM，操作电脑可能多一次冷启动和跨 VM 通信。两者峰值、延迟均未实测对比 |
| 文件、Shell 与浏览器 | `host` 指来宾，下载与 Shell 共用工作区 | 取消 `host`。Bot 电脑的文件交给受限工作区工具，Shell 和浏览器在来宾中运行。本机与远程设备统一授权，分别通过本机执行器和已认证的远程会话执行 |
| MCP 和外部网络 | daemon 发起的模型请求、MCP 和浏览器都依赖来宾网络 | 模型调用走宿主网络。明确哪些 MCP 在来宾运行以及可见的文件路径。来宾网络故障可仅影响电脑任务 |
| 接管与断线 | 复用本地执行器和私有套接字 | 跨 VM 核实停止确认、输入授权、断线暂停与重连。拒绝旧实例迟到的帧和输入，写操作结果不明时禁止盲目重试 |
| 隔离和密钥 | 宿主与来宾隔离。同账户 Shell 能触及 daemon 文件，Vault 密钥单独存放不能防御同账户进程 | 可隔离来宾 Shell 和宿主凭据。前提是严格限制宿主 Shell、管理口、网络、挂载和凭据下发，禁止把整个 Daemon Home 共享给来宾 |
| 故障与恢复 | Box 崩溃时整套实例离线，需宿主恢复并重新校验身份 | 单个来宾崩溃时宿主 daemon 可继续工作，需识别中断的任务。宿主 daemon 故障仍会影响全部 Bot |
| 重置与持久化 | 当前浏览器配置和默认工作区都在 Daemon Home 下。仅重建根盘可能保留旧浏览器状态，删除整个 Home 会丢对话 | 保留同一个持久 Box，关机后复用原盘。工作区独立保存。重建系统盘是单独的产品决策 |
| 版本升级与回滚 | daemon 与执行器可随同一镜像发布。要协调启动器、客户端协议和数据库迁移，镜像回退不能自动回退数据 | 原生 daemon 通过 SDK 管理持久实例。交付匹配版本，不做旧版部署兼容。升级不自动重建系统盘 |
| 多 Bot 与多台电脑 | 延续一台电脑多屏。额外 Box 默认会带来额外 daemon 身份和数据 | 一个 daemon 至多提供一台内置电脑。多个 Bot 共用 Linux 环境，多屏不提供账户隔离 |
| 迁移成本 | 相对较低，主要在分发、启动、网络和数据恢复 | 相对较高，额外涉及执行目标、审批、任务恢复、来宾通信与数据拆分 |

**用下载后处理文件检验差别。** 在 A 中，Bot 浏览器将报表写入工作区下的 `Downloads/<bot-id>/`，随后获批的 `shell(target="host")` 能在同一环境处理文件。在 B 中，沿用 `host` 会混淆真实宿主与 Bot 电脑。方案 B 拒绝这个目标，改用 `shell(target="bot-computer")` 处理同一份挂载文件。现有[执行目标解析](../../crates/daemon-core/src/execution_target.rs)只识别宿主和配对设备。B 将新增显式的 Bot 电脑目标，绑定电脑身份并重新核对[定时任务权限](../../crates/daemon-core/src/execution_scope.rs)。不能把既有 `host` 审批静默转换成来宾权限，也不能在来宾不可用时自动回退到宿主。[ADR 0045](../agents/adr/0045-run-the-bot-computer-on-demand.md) 记录了这项变更。

**共用验收标准。** 分别在用户电脑和无界面服务器上验证后台、随应用运行和手动启动的适用模式，区分关闭窗口、断网、回收屏幕和 Box 关机。按[本地生命周期](../agents/adr/0026-local-daemon-lifecycle-modes.md)、[凭据存储](../agents/adr/0031-encrypt-credential-vault-secret-values.md)、[执行器目录约定](../../apps/bot-screen-executor/README.md)和[接管回归测试](../../apps/agent-daemon/tests/conversation/computer_control.rs)核对行为。用同一台机器、相同并发、同一批网页和任务量测首次可聊天、首次可操作、空闲内存、多屏峰值、输入延迟和恢复时间。任一方案都不能凭图形执行器通过测试就判定部署已可用。

## 部署选择

| 方案 | 对当前系统的影响 | 判断 |
| --- | --- | --- |
| 继续用 Docker 跑 daemon 和执行器 | 沿用当前的配对、卷、沙箱和图形栈，无新增 KVM 要求 | 原实验基线，方案 B 不支持 |
| 宿主机用 BoxLite 加载 Metheus OCI 镜像 | daemon、执行器、浏览器、工作区都在一个 Box 内。宿主负责拉镜像、启动、健康检查、存储和端口。可以保留客户端和工具协议 | 需要更强宿主隔离时首选试点。直接运行 OCI 镜像，无需在 Box 里再启动 Docker |
| 宿主原生 daemon 调度 BoxLite 和真实设备 | 统一审批与派发，工作区同机挂载，来宾执行 Shell 并提供 Bot 屏幕 | 方案 B。适用于电脑关机后仍需聊天和调度的场景 |
| daemon 留在 Docker，宿主机另跑 BoxLite 供其调用 | 仅把桌面搬走会拆开 `host` 文件、命令、浏览器和下载目录。还需跨虚拟机传执行器请求、取消、RFB 和失联状态 | 对现有 Bot 电脑改动大。可另行评估无登录、可销毁的独立任务 |
| 容器里的 daemon 自己启动 BoxLite | Linux 容器要能访问 `/dev/kvm`，还需验证权限、命名空间、沙箱和运行时目录。现有启动参数没有传入设备。桌面跨边界的问题仍在 | 不建议给可执行 Bot shell 命令的容器增加虚拟机管理权限 |

[当前 Dockerfile](../../deploy/agent-daemon/Dockerfile) 使用 Debian Bookworm、非特权用户 `metheus`（UID 12000）、`tini`、daemon 和本地执行器。BoxLite [支持 OCI、入口命令和用户配置](https://github.com/boxlite-ai/boxlite/blob/v0.17.0/src/boxlite/src/runtime/options.rs#L378-L498)。Docker 的运行参数需单独映射。宿主条件见 [平台要求](https://github.com/boxlite-ai/boxlite/blob/v0.17.0/docs/getting-started/README.md) 和 [Linux 沙箱](https://github.com/boxlite-ai/boxlite/blob/v0.17.0/docs/concepts/security.md)。Linux x86_64 或 ARM64 要求可用的 KVM，云虚机还要确认上层开放嵌套虚拟化。上游另列 Apple Silicon 和有 KVM 的 WSL2。条件取决于运行 BoxLite 的机器，远程客户端无需提供 KVM。

### 为什么整套放在一起

1. [ADR 0036](../agents/adr/0036-name-the-execution-target-in-every-operation.md) 规定 `host` 是 daemon 所在的执行环境。Bot 共享软件、普通用户、工作文件和命令行登录，各有自己的屏幕和 Chromium 配置。每 Bot 单独建 Box 会改变共享规则。给每 Bot 再起一个 daemon 也会改变配对和数据边界。
2. [打开屏幕的 API](../../apps/agent-daemon/src/api/computer.rs) 调用 `daemon.computer.open_screen`。[执行器管理器](../../crates/daemon-core/src/bot_computer/executor.rs) 启动本地子进程并传入 Daemon Home 和 Workspace。[观看路径](../../crates/daemon-core/src/bot_computer/viewer.rs) 取得租约后连接 [Xtigervnc 私有 Unix socket](../../apps/bot-screen-executor/src/linux/display.rs)。转发一个 TCP 端口无法代替这条本地调用链。
3. [ADR 0034](../agents/adr/0034-pause-bot-computer-automation-during-takeover.md) 和 [ADR 0038](../agents/adr/0038-stream-bot-screens-over-vnc.md) 要求 daemon 确认自动化停止，才允许接管者输入。断线仍须保持暂停，其他 Bot 继续工作。保留现有 noVNC 和 daemon 的 RFB 过滤，避免额外开放桌面入口。对应测试见 [能力和审批](../../apps/agent-daemon/tests/conversation/bot_computer.rs) 与 [控制权](../../apps/agent-daemon/tests/conversation/computer_control.rs)。

BoxLite 的 [ComputerBox](https://github.com/boxlite-ai/boxlite/blob/v0.17.0/sdks/python/boxlite/computerbox.py#L65-L164) 默认使用 [Webtop XFCE](https://github.com/boxlite-ai/boxlite/blob/v0.17.0/sdks/python/boxlite/constants.py#L9-L24)，通过 Selkies 提供网页桌面。[Webtop 默认无认证](https://github.com/linuxserver/docker-webtop/blob/4a64cb00903874e2265f78b1f9af7650755ba0ba/README.md#L148-L166)。[BrowserBox](https://github.com/boxlite-ai/boxlite/blob/v0.17.0/sdks/python/boxlite/browserbox.py#L127-L180) 提供 Playwright 等浏览器接口。两者都不能直接复用上述按 Bot 授权的桌面链路。

## 实测记录

宿主为 Linux x86_64，内核 `7.3.6-17-omarchy`，KVM 可用。用隔离的 Python 3.13 环境安装 `boxlite==0.17.0`，通过本地 SDK 启动 `debian:bookworm-slim`，来宾内核 `6.12.87`。图形 Box 配 3 vCPU、4096 MiB 内存和 6 GB 磁盘。仅使用临时数据，未接入现有 daemon、用户目录、真实账号或密钥。

### 现有执行器可运行

- 用 Rust 1.97.1 Bookworm 环境执行 `cargo test --locked -p metheus-bot-screen-executor --test graphical --no-run`，将生成的执行器和测试二进制以相同的绝对路径放入 Box。通过离线包安装 TigerVNC、Openbox、Chromium `156.0.8078.149` 及其沙箱和字体，安装[仓库浏览器策略](../../apps/bot-screen-executor/chromium-policy.json)。以 UID 12000、`--test-threads=1` 运行[图形测试](../../apps/bot-screen-executor/tests/graphical.rs)。这是按依赖搭建的环境，未直接启动正式镜像。
- 普通用户 `unshare -Urnpf true` 成功。来宾 `/dev/shm` 实测 64 MiB，现有 Docker 启动示例指定 1 GiB。第一轮将来宾 DNS 指向本地回环以隔离外部解析问题，**45/45 通过**，包括三 Bot 同时开屏、私有 RFB、[浏览器配置和下载隔离](../../apps/bot-screen-executor/tests/graphical/chromium.rs)、[接管与输入释放](../../apps/bot-screen-executor/tests/graphical/takeover.rs)。这些测试使用本地网页，不能推断真实网页负载下的共享内存余量。
- 恢复默认来宾 DNS，采用下述临时宿主解析配置。外部域名成功解析后第二轮 **44/45**，`lost_paused_screen_reopens_chromium_before_a_fresh_takeover` 的 `Stop` 确认断言失败。该用例单独重复 **10/10 通过**，第三轮全套 **45/45 通过**。没有同条件 Docker 对照，无法归因到 BoxLite。切换前应重复验证中途丢屏后的接管。

### 宿主 DNS 是本机的上线阻塞项

复测时使用同一个 Box，来宾 `/etc/resolv.conf` 为默认 `192.168.127.1`，运行 `getent ahostsv4 host.boxlite.internal`、`getent ahostsv4 example.com` 和 `getent ahostsv4 deb.debian.org`。

| 运行条件 | 观察 |
| --- | --- |
| 原宿主的 `hosts` 顺序含 `mymachines`、`mdns_minimal`、`resolve` 和 `myhostname` | 内置别名可解析，外部查询时 SDK 报 `ExecStream` 断开，Box 的 `exit.previous` 记录 `SIGSEGV`、退出码 139。独立查询 Debian 域名也复现。对照中直接连 Debian 的 IPv4 TCP 80 成功 |
| 只在临时挂载命名空间内给 BoxLite 进程提供 `hosts: files dns` | 两个外部域名都能解析，Box 保持运行 |
| 同样的挂载方式换回原宿主配置 | `example.com` 再次触发退出码 139。另用 v0.16.4 默认配置也复现 |

上游 [PR #3257](https://github.com/boxlite-ai/boxlite/pull/3257) 讨论静态链接的 Linux shim 加载宿主 NSS 库时的兼容性，调研时仍未合并。该机制与对照结果相符，尚未确认崩溃栈。不要据此全局修改宿主 DNS。应在实际部署机用计划发布的版本验证外部域名、模型 API、代理和浏览器长连接，解析失败时也要保证 Box 存活。

### 端口和存储只完成了基础探测

- 在单独的 `python:3.13-slim-bookworm` Box 里以 `12000:12000` 启动临时 HTTP 服务。用 `ports=[(18766, 8766, "tcp", "127.0.0.1")]`，首次连接被重置，重试得到 HTTP 200。另一次先选空闲临时端口再启动，出现 `address already in use`。应检查服务就绪并处理端口冲突。这里没有验证真实 `/health`、长连接、TLS 或配对。[SDK 端口参数](https://github.com/boxlite-ai/boxlite/blob/v0.17.0/sdks/python/src/options.rs#L1124-L1151) · [省略宿主 IP 会绑定所有接口](https://github.com/boxlite-ai/boxlite/blob/v0.17.0/src/boxlite/src/runtime/options.rs#L1818-L1844)
- 将空的宿主 0700 目录映射到 `/home/daemon/.metheus` 后，来宾 UID 12000 能写入标记文件。图形 Box 停止再启动后，根盘 `/home/daemon` 中的标记仍在。尚未验证数据库锁、Vault 解密、浏览器登录、异常掉电或换镜像恢复。[BoxLite 卷文档](https://github.com/boxlite-ai/boxlite/blob/v0.17.0/docs/guides/volumes.md) · [本地运行时生命周期](https://github.com/boxlite-ai/boxlite/blob/v0.17.0/src/boxlite/src/runtime/options.rs#L427-L461)

## 方案 A 的试点验收与回退

1. **隔离与网络。** 宿主侧单独管理运行时，Bot 无权访问 KVM、管理接口或其他 Box 的卷。只将来宾 8766 发布到回环或可信私网，保留 TLS 和设备配对。管理端口 8765、VNC 和浏览器调试端口不对外开放。按 [BoxLite 网络文档](https://github.com/boxlite-ai/boxlite/blob/v0.17.0/docs/guides/networking.md#L269-L275)，空 `allow_net` 允许来宾访问宿主回环服务。需实测限制宿主管理面和内网访问，同时保留需要的浏览能力。
2. **镜像与数据。** 用正式镜像和全新测试卷验证 `USER`、`HOME`、`PATH`、`tini`、信号转发、沙箱、共享内存和稳定主机名。显式设置保留策略，例如本地 `auto_delete=0`，并由宿主服务管理重启。单独持久化 `/home/daemon/.metheus` 和 `/home/daemon/.config/metheus`，不能只依赖同一个 Box 重启时还在的根盘。
3. **端到端。** 以[容器冒烟检查](../../deploy/agent-daemon/smoke.sh)为起点，验证真实 `/health`、`pair-device`、客户端观看、接管断线再交还、跨 Bot 并发、文件下载后用 `host` 读取、重启和换镜像。核对 `instanceId`、已配对设备、Vault、登录和工作区。与 Docker 同机对比冷启动、空闲内存、多屏峰值和输入延迟，再决定是否值得迁移。
4. **回退。** 正式切换前按[部署手册](../../deploy/agent-daemon/README.md)停旧 daemon，备份两份卷，用副本验证恢复。禁止两个 daemon 同时写同一 Home。保留原镜像、主机名和一致的备份。若新环境已经接收写入，先停写并处理增量，避免直接回滚丢数据。
