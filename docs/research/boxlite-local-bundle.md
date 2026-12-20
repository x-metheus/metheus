# 随 Daemon 交付 BoxLite 镜像与本地启停实测

2026-12-19，Metheus `f86e7463`，BoxLite [v0.17.1](https://github.com/boxlite-ai/boxlite/releases/tag/v0.17.1)。本文验证[方案 B](boxlite-external-daemon.md)的本地 SDK 路径。实验使用独立临时目录、Linux x86_64、KVM、Python 3.13 和 `boxlite==0.17.1`，未启动 Metheus 或 Docker。下文将 SDK 实测、Rust 源码和产品建议分开。

## 交付边界

Metheus 可以在安装 daemon 时一起交付目标架构的 Linux 镜像。BoxLite 已提供本地 OCI 加载能力。运行时和 Linux 用户环境有不同的交付方式。

| 内容 | 上游提供的能力 | 对 Metheus 的含义 |
| --- | --- | --- |
| SDK 与运行时 | Rust crate 默认启用 [`embedded-runtime`](https://github.com/boxlite-ai/boxlite/blob/v0.17.1/src/boxlite/Cargo.toml#L27-L36)，[运行时文件按需解出](https://github.com/boxlite-ai/boxlite/blob/v0.17.1/src/boxlite/src/runtime/embedded.rs#L1-L15)。[构建脚本](https://github.com/boxlite-ai/boxlite/blob/v0.17.1/src/boxlite/build.rs#L447-L472)会检查能否嵌入 | 在发布产物上验证所需二进制和运行库齐备。这个特性不包含 Metheus 的 Chromium、Linux 软件和屏幕执行器 |
| Linux 基础镜像 | [官方本地示例](https://github.com/boxlite-ai/boxlite/blob/v0.17.1/examples/python/02_features/use_local_oci_bundle.py#L18-L37)使用含 `oci-layout`、`index.json`、`blobs/` 的目录。Rust 使用 [`RootfsSpec::RootfsPath`](https://github.com/boxlite-ai/boxlite/blob/v0.17.1/src/boxlite/src/litebox/init/tasks/container_rootfs.rs#L171-L189) | 安装器负责校验并展开匹配 Linux 来宾 CPU 架构的 OCI 包。直接传目录，无需用户安装 Docker、运行镜像仓库或手动导入 |
| 持久 Box | [重启路径](https://github.com/boxlite-ai/boxlite/blob/v0.17.1/src/boxlite/src/litebox/init/tasks/container_rootfs.rs#L113-L152)复用可写盘，同时从原路径读取本地镜像配置 | 将 OCI 目录放在应用升级不会覆盖的稳定位置，按内容摘要区分版本。只要原 Box 还引用该目录，就必须保留。更新应用不改变已安装软件的系统盘 |

**发布建议。** 安装支持本地虚拟化的 daemon 时交付匹配的镜像资源，安装后无需首次任务联网拉取镜像。可在一个安装包中携带独立的镜像资源。安装结束只需保证镜像就绪，首次需要 Linux 时创建持久 Box。后续始终按保存的完整 ID 找回它。镜像目录、运行时数据目录与 Agent Workspace 分开，只有工作区作为用户文件目录挂入来宾。镜像缺失时修复原版本资源，禁止创建空白系统盘冒充恢复。

## 实验与结果

在隔离目录将一个自行编译的静态 Linux 小程序封装为单层 `linux/amd64` OCI 布局。该程序支持等待、写入标记、读取标记和延迟返回指定退出码。通过本地 `rootfs_path` 加载，使用空的运行时数据目录、1 vCPU、512 MiB 内存、1 GiB 虚拟盘、`auto_delete=0`、`detach=false`。未挂载宿主目录，标记位于来宾根盘。表中均为该实验的实际观察。

| 操作 | 观察 | 相关上游依据 |
| --- | --- | --- |
| 本地创建时设置 `auto_stop=2` | 抛出 `UnsupportedError`，消息为 `AutoStop is only supported by REST runtimes` | [本地与 REST 的配置差异](https://github.com/boxlite-ai/boxlite/blob/v0.17.1/src/boxlite/src/runtime/options.rs#L431-L461) |
| 省略 `auto_stop`，加载本地目录并显式启动 | 创建后状态为 `configured`，启动后为 `running`，写入标记成功 | [本地加载](https://github.com/boxlite-ai/boxlite/blob/v0.17.1/src/boxlite/src/litebox/init/tasks/container_rootfs.rs#L171-L189) |
| `stop()` 后在原句柄调用 `start()` | 状态为 `stopped`，旧句柄抛出 `StoppedError`。改为 `runtime.get(原 ID)` 获取新句柄再启动，能读回标记 | [句柄失效检查](https://github.com/boxlite-ai/boxlite/blob/v0.17.1/src/boxlite/src/litebox/box_impl.rs#L383-L408) |
| 发起异步 `exec`，先取得执行 ID 再 `wait()` | 等待 3 秒的命令返回预定退出码 13。另一个等待 30 秒的命令在 `kill()` 后 `wait()` 返回 -9 | 只验证了所启动的单进程，未验证派生进程树或无人值守服务 |
| Box 正在运行时显式 `runtime.shutdown()`，随后在新进程重开原运行时目录 | 按原 ID 找到已停止的 Box，启动后读回标记 | [跨运行时测试](https://github.com/boxlite-ai/boxlite/blob/v0.17.1/src/boxlite/tests/lifecycle.rs#L490-L537) |
| 停机后移走本地 OCI 目录，重开运行时再启动 | 找到了原 ID，启动失败并报告 `Rootfs path does not exist`。恢复原目录后同一实例再次启动并读回标记 | [原路径检查](https://github.com/boxlite-ai/boxlite/blob/v0.17.1/src/boxlite/src/litebox/init/tasks/container_rootfs.rs#L134-L146) |

### 主进程退出后，子进程仍能写盘

第二组实验使用相同版本和资源配置，新建另一份临时运行时目录和 OCI 镜像。通过异步 `exec` 启动静态程序，程序调用 `fork()`。子进程关闭三个标准流，等待 2 秒后在来宾根目录写入标记。它没有自行创建新会话。分别让父进程立即正常退出和持续等待，后者在 350 毫秒时由 SDK `kill()` 终止。`wait()` 返回后立刻通过另一条命令检查文件并读取 `executions().list()`，2.25 秒后再查文件。

| 父进程结果 | `wait()` 返回时 | 2.25 秒后 |
| --- | --- | --- |
| 正常退出，退出码 0 | 标记不存在，执行列表只剩 1 项，原执行 ID 已消失 | 标记存在 |
| SDK 终止，退出码 -9 | 标记不存在，执行列表只剩 1 项，原执行 ID 已消失 | 标记存在 |

两次都观察到子进程在原执行结束后继续写盘。与[本地信号只发给主进程](https://github.com/boxlite-ai/boxlite/blob/v0.17.1/src/boxlite/src/portal/interfaces/exec.rs#L322-L329)一致。该结果仅证明此类派生进程可存活，不能代替完整 Shell、浏览器与接管联测。实验结束后通过 SDK 确认两组独立运行时都没有剩余 Box。

本实验验证了本地镜像加载，无需远程镜像拉取。没有关闭宿主网络，也未测完整桌面镜像的离线安装、包大小、跨 SDK 版本复用、异常掉电、macOS 和 Windows。此前 v0.17.0 的[图形与 DNS 实验](boxlite-bot-computer.md#实测记录)仍需用最终发布产物复测。

## 仓库改动与验收落点

- [独立发布脚本](../../tools/release/build-agent-daemon.ts)只打包 daemon 和 `recall-model`，[桌面打包资源](../../tools/release/build-config.ts)及[本地启动](../../apps/metheus/src-tauri/src/agent_daemon.rs)也需要覆盖随包镜像。复用现有产物校验和安装流程，避免应用另起镜像拉取服务。
- [更新解包器](../../apps/agent-daemon/src/updates/install.rs)只接受可执行文件与模型目录。[当前上限](../../apps/agent-daemon/src/updates.rs)为 1 GiB，下载和解包均受限。完整镜像尚未测量。确定归档形式前分别测量下载、展开、安装峰值占用，保留路径白名单、签名校验与容量限制。安装和更新必须保证正在使用的旧镜像目录可达。
- 扩展[发布冒烟检查](../../tools/release/agent-release-smoke.ts)和[更新测试](../../apps/agent-daemon/src/api/tests/updates.rs)。以干净环境验证无 Docker、无镜像缓存、阻断仓库访问时能首次开机。复测重复唤醒、升级后原 Box 重启、缺失原镜像、路径替换、校验失败和空间不足。原有 `target=host` 冒烟动作应替换为内置电脑目标。以上为设计验收项，尚未实施。
