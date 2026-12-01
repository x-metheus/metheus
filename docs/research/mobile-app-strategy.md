# Metheus 移动端（Mobile App）技术与架构战略调研

调研日期 2026-12-01。本文面向 2027–2030 年的 AI Agent 产品演进，基于仓库当前 `main` 代码基线与截至 2026 年底的一手官方文档与规范，系统评估 Metheus 移动端的技术路线、UI 面板/卡片插件模型、AI 辅助双端原生工程实践、四大底层技术挑战及分阶段演进路径。文中明确区分**已验证的平台/仓库事实**与**面向 2027–2030 年的架构推演**。

## 建议

1. **主选方案（长期天花板最高、最契合 AI 主导开发）：Agent Daemon 导出语言无关强契约（OpenAPI + JSON Schema）+ 双端纯原生（iOS SwiftUI + Android Jetpack Compose），先单端真机跑通定型再对照补齐第二端，前期不上 Rust Client Core。**
   - Metheus 的重资产与智能全部在 Rust `Agent Daemon`（[ADR 0017](../agents/adr/0017-rig-agent-daemon.md) · [ADR 0018](../agents/adr/0018-route-tools-through-agent-daemon.md)），手机端是“轻控制面 + 重 OS 入口 + 重隐私推送”。协议防漂移应由语言无关的 **OpenAPI / JSON Schema** 解决，而非强绑 Rust FFI；网络 I/O 交给系统亲儿子 `URLSession` / `OkHttp`，可无成本继承系统代理、用户信任的私有 CA、Wi-Fi↔5G 切换、HTTP/3 与省电调度；本地推送解密用原生 `CryptoKit` / Keystore 即可，零跨端构建链负担。[Apple App Intents](https://developer.apple.com/documentation/appintents) · [Android AppFunctions](https://developer.android.com/ai/appfunctions) · [Apple URLSession](https://developer.apple.com/documentation/foundation/urlsession) · [Apple CryptoKit](https://developer.apple.com/documentation/cryptokit)
   - **何时才抽离共享逻辑内核**：仅当双端并行演进到后期、离线同步/Outbox/SSE 状态机复杂度确实导致双端维护疼痛时，再按需抽离一层薄而纯的 **Sans-I/O 共享内核**（Rust UniFFI 或 KMP，仅负责确定性状态机与加解密，绝不接管网络 I/O 与 OS 生命周期）。
2. **仅在两类明确硬约束下，再改选备选路线：**
   - **硬约束 A（核心开发者本就精通 Kotlin/Android 且必须双端同步推进）**：选 **KMP（仅共享逻辑，Ktor 底层走 `URLSession`/`OkHttp`）+ Android Compose + iOS SwiftUI**；仅当底线是“绝不写两遍 UI 且接受 iOS 85–90 分自绘质感”时，才考虑 **KMP + Compose Multiplatform (CMP)**（iOS 系统扩展仍需写 SwiftUI）。[Ktor Client Engines](https://ktor.io/docs/client-engines.html) · [Kotlin Swift Export](https://kotlinlang.org/docs/swift-export.html)
   - **硬约束 B（仅有 1 名 TS 工程师且必须 1–2 个月内双端齐发验证 PMF）**：选 **Expo / React Native（New Architecture）+ OpenAPI + 纯 TS（明确不加 Rust/JSI）**，先克制不做重度 OS 扩展，并清醒接受其 6 类中后期债务与“过渡变永久”的组织风险。[React Native Architecture](https://reactnative.dev/architecture/landing-page) · [Expo CNG](https://docs.expo.dev/workflow/continuous-native-generation/)
3. **明确不选作主方案**：**Tauri v2 Mobile**（WebView 后台冻结、无法承载 iOS 扩展、三跳 IPC）、**Flutter**（引入正交 Dart 栈且 iOS 扩展仍需 SwiftUI）、**PWA**（受 Safari 推送与后台限制，仅作零安装应急入口）。[Tauri v2 Mobile Plugins](https://v2.tauri.app/develop/plugins/develop-mobile/) · [Flutter iOS App Extensions](https://docs.flutter.dev/platform-integration/ios/app-extensions) · [WebKit iOS Web Push](https://webkit.org/blog/13878/web-push-for-web-apps-on-ios-and-ipados/)
4. **UI 面板与卡片插件沿用三端统一的“80/20 双层渲染架构”**：衔接 [plugin-mechanism.md](plugin-mechanism.md)，80% 卡片与面板采用**声明式卡片协议（SDUI / JSON Schema）**由三端原生渲染（可直达 iOS Widget / Live Activity 并顺手承接 Generative UI），20% 重交互面板采用**沙箱 `WKWebView` / Android `WebView` + 白名单 `postMessage`（`metheus-ui/v1`）**，一套 Web 插件通吃 Desktop / iOS / Android 且 100% 符合 [App Store 审核条款 2.5.2](https://developer.apple.com/app-store/review/guidelines/#software-requirements)，无需为了 UI 插件降级整个主 App。
5. **先补强 Daemon 移动化契约，再启动客户端（Phase 0 原则）**：在仓库现有 `/conversations/events` 全局同步流的基础上，优先补齐 OpenAPI 契约导出、待审批/工具进度跨 Bot 同步、增量消息分页、`clientMessageId` 发送幂等键、设备能力声明与 E2EE 推送订阅接口。

---

## 一、Metheus 现状与移动端架构前提

### 1.1 职责边界：Daemon 持有智能与状态，客户端是控制面与感知面

依据 [ADR 0017](../agents/adr/0017-rig-agent-daemon.md)、[ADR 0018](../agents/adr/0018-route-tools-through-agent-daemon.md) 与 [ADR 0019](../agents/adr/0019-use-one-root-per-daemon-instance.md)，Metheus 已确立极利于移动端演进的中心化架构：

- **`Agent Daemon`（Rust + Rig `0.47.1` + Axum + SQLite）持有全部核心状态与执行权**：每个 **Bot** 拥有独立持久 **Conversation** 与 Rig 根 Agent；Daemon 独立管理 Message History、UserMemory、Observational Memory、Recall、Scheduled Tasks（含时间/文件变更/Webhook/MCP 资源订阅 Trigger 与无模型 Precheck）、模型 Provider 凭据（AES-256-GCM 密封）以及全部远程 HTTP **MCP Connection** 与权限审批裁决。[Agent Daemon 指南](../../apps/agent-daemon/README.md) · [Scheduled Tasks 规格](../specs/scheduled-tasks.md) · [MCP 与跨设备规格](../specs/mcp-and-cross-device-execution.md)
- **移动端的职责天然是“轻计算、重交互、重 OS 集成”**：手机端**不需要**内嵌 Rig 运行时或后台调度器；其核心价值是随时随地连入用户的远程/私网 Daemon，实现**后台结果零漏接、锁屏秒级审批高风险工具、免提语音输入与实时纠偏（`redirect_work`）、以及作为一等 Target Device 安全暴露手机侧能力**。[词汇表](../../GLOSSARY.md)

### 1.2 基于当前 `main` 的现有资产与移动端断裂点

审视当前 `main` 上 `apps/agent-daemon/` 与 `apps/metheus/` 的真实实现，已具备良好基础的模块与在移动端不成立的桌面假设如下：

| 模块 / 机制 | 当前 `main` 仓库现况（已验证事实） | 移动端复用与演进评估 |
| --- | --- | --- |
| **跨 Bot 全局同步与在线设备通知（已落地）** | Daemon 已实现 `GET /conversations/events`（`events::sync`），基于 SQLite 全局游标 `Last-Event-ID` 回放所有 Bot 的 `message`、`caught_up` 边界标记及在线 `device_notification`（4 类：`background_result`、`actionable_failure`、`approval_required`、`desktop_approval_required`）；Desktop 侧已有 `conversationSync.ts` 与 `notifications.rs`。[api.rs](../../apps/agent-daemon/src/api.rs#L89) · [events.rs](../../apps/agent-daemon/src/api/events.rs#L80-L184) · [store/notifications.rs](../../apps/agent-daemon/src/store/notifications.rs#L12-L25) · [conversationSync.ts](../../apps/metheus/src/lib/conversationSync.ts) · [src-tauri/notifications.rs](../../apps/metheus/src-tauri/src/notifications.rs) | **极佳的现成起点，但移动端还缺三块**：(1) 退后台断联后的**远端推送（APNs/FCM/UnifiedPush）**；(2) 全局流目前仅含 `message` 与 `device_notification`，需补充跨 Bot 的待审批快照/变更与活跃工具进度；(3) 需增量消息分页避免重连全量拉取 `GET /bots/{id}`。 |
| **核心 API 契约与会话规约** | `agentDaemon.ts` 与 `conversationSession.ts`（~390 行）覆盖 Bot、Conversation、ScheduledTask、WorkStatus、ToolProgress、BotApproval、McpApp 等全部 REST + SSE 交互；发消息遇断网尚无幂等重发，仅报错提示用户检查会话。[agentDaemon.ts](../../apps/metheus/src/lib/agentDaemon.ts) · [conversationSession.ts](../../apps/metheus/src/lib/conversationSession.ts#L371) | **客户端状态逻辑体量很轻。** Daemon 导出 **OpenAPI / JSON Schema** 后，Swift / Kotlin 可直接生成强类型模型，再配少量原生状态规约与 UUIDv7 `clientMessageId` 幂等发件箱即可，无需为这 ~400 行逻辑提前背负跨端 FFI 债。 |
| **本地 Daemon 启动与 Loopback 校验** | `agent_daemon.rs` 拉起本地子进程，通过 `127.0.0.1:<port>` 与 `/health?challenge=...` 校验本机归属。[agent_daemon.rs](../../apps/metheus/src-tauri/src/agent_daemon.rs) | **移动端完全不成立。** iOS/Android 沙箱禁止运行常驻守护进程，手机的 `127.0.0.1` 是手机自身。 |
| **配对深链与重启切换** | `main.rs` 已支持 `metheus://pair?service=<origin>&code=<code>` 解析与 10 分钟一次性配对码兑换；但配对/吊销后通过 `app.exit(RESTART_EXIT_CODE)` 重启进程；`pairing.rs` 的 CORS 仅放行 `tauri://localhost` 与本地开发端口。[main.rs](../../apps/metheus/src-tauri/src/main.rs#L23) · [main.rs](../../apps/metheus/src-tauri/src/main.rs#L70-L85) · [pairing.rs](../../apps/agent-daemon/src/api/pairing.rs#L313-L362) | **深链格式可直接复用于二维码扫码配对**；原生移动端不受浏览器 CORS 约束，但**严禁“退出进程重启”**（违反移动商店规范且体验像崩溃），必须内存态热切换连接与清缓存。 |
| **桌面工具执行通道** | `desktop_tools.rs` 维护常驻 `/api/desktop-tools` 流，执行文件读写与 `sh`/PowerShell 并弹出桌面模态框审批。[desktop_tools.rs](../../apps/metheus/src-tauri/src/desktop_tools.rs) · [api/desktop.rs](../../apps/agent-daemon/src/api/desktop.rs) | **执行器不成立，协议范式可泛化。** 手机无桌面文件系统/shell，但可演进为基于能力声明 + 推送唤醒 + 生物识别本地审批的移动 Target Device 协议。 |
| **MCP OAuth 本地回环回调** | `mcp_oauth_callback.rs` 在桌面起临时本地 HTTP 端口接收 OAuth 回调。[mcp-client-and-authorization.md](mcp-client-and-authorization.md#desktopmobile-与-daemon-的授权分工) | **移动端不适用。** 应改用 `ASWebAuthenticationSession` / Android Custom Tabs + 公网 HTTPS 回调或 Universal Links / App Links 接力。 |

---

## 二、客户端技术路线深度对比（截至 2026 年底的一手事实）

### 2.1 全景对比矩阵

| 维度 | **方案 1（主选）：OpenAPI + 双端纯原生（SwiftUI + Compose）** | 方案 2：双端纯原生 + 共享 Rust Core（UniFFI） | 方案 3a：KMP（仅共享逻辑）+ SwiftUI & Compose | 方案 3b：KMP + Compose Multiplatform（CMP 跨 UI） | 方案 4：Expo / RN（New Arch + 纯 TS） | 方案 5：Tauri v2 Mobile / Flutter / PWA |
| --- | --- | --- | --- | --- | --- | --- |
| **iOS / Android UI 质感** | **100% 双端原生满分** | **100% 双端原生满分** | **100% 双端原生满分** | Android 满分 / iOS 85–90 分（Skia 自绘） | 良–优（Fabric，但聊天/键盘/划词细节调教成本高） | Tauri/PWA 弱；Flutter 自绘（iOS 细节慢半拍） |
| **OS 级 AI 与扩展**（NSE / Live Activities / App Intents / AppFunctions / Live Updates / 端侧 AI） | **Day-0 直调，最轻最稳** | Day-0 直调，静态库可进扩展 | Android 直调；iOS 扩展需 SwiftUI 且注意 K/N 内存裁剪 | Android 直调；**iOS 扩展跑不了 Skia，仍需另写 SwiftUI** | 中等（多扩展靠 CNG Config Plugin 注入，脆弱且前台 JS / 后台原生割裂） | Tauri/PWA 极差；Flutter 扩展无法跑引擎，仍需 SwiftUI |
| **移动网络栈与代理/私有 CA 兼容** | **最优**（直走 `URLSession` / `OkHttp`） | 若放网络进 `rustls` 会踩代理/CA/切网坑；须做 Sans-I/O | **优**（Ktor 底层走 `URLSession` / `OkHttp`） | **优**（同左） | 良（前台走原生 fetch，后台原生扩展仍须另写） | Tauri 走 Rust/WebView 割裂；PWA 受浏览器与 CORS 限制 |
| **工具链复杂度 & AI 编码友好度** | **最干净、最对 AI 友好**（单语言强类型编译报错） | 中–高（多 `XCFramework` / `cargo-ndk` 交叉编译链） | 中–高（iOS 挂 Gradle + Kotlin/Native + 互操作） | 高（多 Skia 渲染引擎 + iOS 扩展双 UI 栈） | 中–高（RN + Hermes + CNG + 社区原生库升级链） | Tauri 三语言联调；Flutter 另起 Dart 栈 |
| **2027–2030 演进天花板** | **无天花板** | **无天花板** | **高**（仅受少量 iOS 互操作与包体约束） | 中（受制于框架对苹果新系统设计/API 适配节奏） | 中（重度扩展长期交双份维护税） | 低–中 |
| **何时选它** | **默认推荐**（先单端跑通，再对照补齐第二端） | **后期演进选项**：仅当双端同步状态机复杂到写两遍确实痛时抽 Sans-I/O 内核 | 团队本就精通 Kotlin/Android 且必须双端同步推进 | 底线是“绝不写两遍 UI”且能接受 iOS 自绘折扣 | 仅 1 名 TS 工程师、1–2 月双端验证 PMF 且克制不做重扩展 | 不选作长期主方案（PWA 仅作零安装应急入口） |

### 2.2 为什么协议不绑 Rust，且前期不应先造 Rust Client Core？

必须把**“共享协议契约”**与**“共享运行时逻辑”**彻底拆开：

1. **共享协议（数据结构 + API 路由）完全不需要 Rust**：服务端是 Rust ≠ 客户端必须靠 Rust 防漂移。Daemon 侧用 `utoipa` / `schemars` 直接从现有 `serde` 类型导出 **OpenAPI 3.1 / JSON Schema**（未来若需二进制双向流也可平滑引入 Protobuf / ConnectRPC），CI 自动生成 Swift、Kotlin、TypeScript 强类型模型与校验漂移，客户端 0 FFI 依赖。[OpenAPI Specification](https://spec.openapis.org/oas/latest.html)
2. **移动端客户端实际逻辑体量很轻**：重逻辑已全在 Daemon。手机端只需 HTTP + 单条全局 SSE（`URLSession` / `OkHttp` 原生支持）、本地 SQLite（iOS GRDB / Android Room）以及约 150–200 行的 RFC 8291 密文解密（iOS 原生 `CryptoKit` / Android `javax.crypto`）。
3. **把全栈 Rust 网络层（`reqwest` + `rustls` + `tokio`）塞进手机反而踩坑**：
   - 手机用户普遍使用系统代理、公司 VPN、分流规则或在操作系统内手动信任企业/家庭私有 CA；iOS `URLSession` 与 Android `OkHttp` 天然生效，而 `rustls` 默认绕过系统代理与部分平台策略。
   - `URLSession` 原生接管 Wi-Fi↔5G 切换、HTTP/3 连接迁移、省电调度与后台传输续期；自管 Tokio 连接池在进出后台时更易出现僵尸连接与耗电问题。
   - 交叉编译 `XCFramework` / `cargo-ndk`、调试跨 FFI 崩溃符号会显著拖慢早期迭代。

#### 如果未来确实需要抽离 Rust Core，它的正确形态是「Sans-I/O 纯确定性内核」

只有当双端（甚至含 Desktop）并行演进到后期，确认“在 Swift 和 Kotlin 里同步维护离线状态机、并发审批竞态与加解密确实产生维护痛点”时，才引入 Mozilla UniFFI 构建极薄的 **Sans-I/O Rust Core**（[UniFFI 官方文档](https://mozilla.github.io/uniffi-rs/latest/) · [UniFFI Futures](https://mozilla.github.io/uniffi-rs/latest/futures.html)）：

| ✅ Sans-I/O Rust Core 该做的事 | ❌ 明确留给 Swift / Kotlin 原生壳的事 |
| --- | --- |
| 1. **SSE 事件规约与状态投影**：乱序帧、断网重连、并发审批竞态的确定性 Reducer，一套单测保证全端一致。<br>2. **同步与幂等 Outbox 决策**：游标断档补拉、UUIDv7 `clientMessageId` 合并去重策略。<br>3. **安全编解码**：RFC 8291 (`aes128gcm`) 密文解密、`metheus://pair` 校验。<br>4. **（可选）统一本地 SQLite Schema 与迁移**。 | 1. **HTTP / TLS / 连接池管理**：全部交给 `URLSession` / `OkHttp`，Rust 只发命令、收字节。<br>2. **凭据与硬件生物识别**：Keychain、Secure Enclave、Android Keystore、`BiometricPrompt.CryptoObject`。<br>3. **OS 生命周期、推送、OAuth 浏览器与端侧 AI**：APNs/FCM/UnifiedPush、Live Activities、App Intents / AppFunctions、`ASWebAuthenticationSession`、端侧模型与语音。<br>4. **高频 UI 临时态**：滚动偏移、输入框敲字、动效，不跨 FFI。 |

### 2.3 Kotlin 跨端深度评估：KMP（逻辑）vs CMP（UI），聚焦 iOS 真实差异

在 Android 端，Kotlin + Jetpack Compose 本就是官方原生，差异为 **0**；所有权衡都集中在 **iOS 端**，必须把两层分开评估：

1. **玩法 1：KMP 仅共享逻辑 + Android Compose + iOS SwiftUI**
   - **优势**：Ktor Client 在 Android 底层用 `OkHttp`，在 iOS 底层用 `NSURLSession`（`ktor-client-darwin`），天然继承系统代理、私有 CA、HTTP/3 与弱网切换，比全栈 Rust 网络层更贴合手机；且无 Expo 的前后台 JS/原生割裂。[Ktor Client Engines](https://ktor.io/docs/client-engines.html) · [Ktor Darwin Engine](https://ktor.io/docs/darwin.html)
   - **iOS 端真实工程代价（用户侧体验几乎 0 差异）**：
     - **包体与扩展内存**：Kotlin/Native 携带自有 GC 运行时，通常增加约 **5–15 MB** 包体；在内存红线仅 ~24–30 MiB 的 iOS `UNNotificationServiceExtension` 中必须将解密模块独立拆小以防 OOM。
     - **Swift 互操作摩擦**：传统导出走 Objective-C 桥接（`sealed class`/协程 `Flow` 体验受限）；官方 **Swift Export**（仍处演进期，支持 `async/await` 与 `AsyncSequence` 映射）与社区 SKIE 已显著改善，但仍不及纯 Swift 顺滑。[Kotlin Swift Export](https://kotlinlang.org/docs/swift-export.html)
     - **纯 Swift 系统新框架不可直调**：`ActivityKit`、`App Intents`、`FoundationModels`、`SpeechAnalyzer` 均无 ObjC 头文件，必须由 Swift 层封装接入。
     - **编译与调试**：改共享逻辑需经 Gradle 编 `XCFramework`，增量编译和断点调试慢于纯 Xcode。
2. **玩法 2：KMP + Compose Multiplatform（CMP）连 UI 一起跨端**
   - CMP for iOS 已达 Stable（[Compose Multiplatform](https://www.jetbrains.com/compose-multiplatform/)），但 iOS 底层由 **Skia (Skiko) 在 Metal 画布上自绘**，差异会直接暴露给用户：
     - **质感与细节**：滚动阻尼、系统菜单、动态字体、VoiceOver 及苹果新系统视觉语言（如 Liquid Glass）全靠框架模拟，存在轻微异物感且适配慢半拍。
     - **撞上 AI 聊天高频痛点**：长 Markdown/代码块自由划词复制、中文输入法候选词联动、键盘交互式下滑收起、流式撑高防抖，自绘引擎长期比原生 `UITextView`/SwiftUI 更容易出边界 bug。
     - **扩展无法复用**：WidgetKit、Live Activities、ControlWidget、Share Extension、Apple Watch 均不能跑 Skia，最终仍要在 iOS 维护第二套 SwiftUI 栈，并增加约 15–30 MB 渲染引擎包体。

### 2.4 Expo / React Native 过渡方案的真实差距与 6 类长期麻烦

自 React Native 0.76 起 New Architecture（Fabric + TurboModules + JSI + Bridgeless）成为默认，并在 0.82 移除旧 Bridge；Expo SDK 55–56 的 CNG、`expo-widgets` 与 `@expo/ui` 也提升了常规 Widget/Live Activity 开发效率。[React Native Architecture](https://reactnative.dev/architecture/landing-page) · [Expo CNG](https://docs.expo.dev/workflow/continuous-native-generation/) · [Expo Config Plugins](https://docs.expo.dev/config-plugins/introduction/)

但针对 Metheus 这种**强后台解密推送 + 高频流式对话 + 深度 OS 入口**的 AI Agent 产品，走 Expo/RN 会在中后期集中暴露 **6 类麻烦**：

1. **CNG 维护多扩展工程很脆**：挂上 NSE、Share Extension、Widgets、Live Activities（3–4 个独立原生 target + 共享 App Group / Keychain Group / 独立签名 Entitlements）后，靠 JS Config Plugin 动态改 `.pbxproj` / `Podfile` / `Gradle`，每次升级 Xcode 或 Expo SDK 极易产生难排查的工程冲突。
2. **前台 JS + 后台原生的“双脑割裂”**：iOS NSE（~24–30 MiB 内存上限）根本拉不起 Hermes JS 引擎；退后台解密推送、锁屏审批、手机作 Target Device 唤醒执行时全走原生代码。若业务状态/SQLite 写在 JS 里，最终被迫“前台 JS 写一套、后台 Swift/Kotlin 重写一套”，还要对抗跨进程 SQLite 锁和状态不一致。
3. **OS 新 AI API 永远慢半拍**：`App Intents`、`ControlWidget`、`SpeechAnalyzer`、`FoundationModels`、Android 16 `AppFunctions` / `Live Updates`、`AICore` 在原生 Beta 1 当天可用；Expo 要么等社区 3–12 个月，要么手写 Expo Module（Swift + Kotlin + TS 桥接）——**最终双端原生照写，还多养一层桥接胶水**。
4. **流式聊天与键盘联动打磨成本高**：高频 Markdown/代码块/审批卡动态撑高不抖动、键盘交互滑动、局部文本自由划词复制，在 RN 中重度依赖第三方社区库，在新系统与国产安卓定制 ROM 上踩坑远多于原生。
5. **大版本升级的依赖链连锁反应**：Expo SDK、RN、Hermes、社区原生插件、Xcode、Gradle 强耦合，每年商店强制升编译 SDK 时，1–2 个滞后社区插件即可卡死整条升级链。
6. **“短期过渡”在组织上极难真正换壳**：一旦 Expo 版上线、攒了几十个界面并持续响应需求，团队几乎拿不出完整窗口停下来重写双端 UI，最终长期卡在“既无纯原生上限，又交双份 RN + 扩展维护税”的中间态。

> **明确约束**：若因极短期人力限制确实选择 Expo 验证 PMF，**直接用 OpenAPI + 纯 TS（参考复用桌面 `agentDaemon.ts` / `conversationSession.ts`），严禁叠加 Rust + `uniffi-bindgen-react-native` (C++ JSI)**，并明确 Phase 1 克制不做重度 OS 扩展。

### 2.5 Tauri v2 Mobile、Flutter 与 PWA 的硬边界

- **Tauri v2 Mobile**：官方 `@tauri-apps/plugin-notification` 仅支持本地通知，无远程 APNs/FCM 官方插件（[Tauri Notification](https://v2.tauri.app/plugin/notification/)）；iOS 退后台迅速冻结 `WKWebView` 与 JS；所有 iOS 扩展均不能运行 WebView；数据穿越 `JS ↔ Rust ↔ Swift/Kotlin` 三层，长期撞墙极快。
- **Flutter**：引入与 Metheus 现有 Rust + TS 栈完全正交的 Dart 生态；且官方明确 iOS App Extensions 无法直接运行 Flutter 渲染引擎，仍需手写 SwiftUI 并经 App Group 同步（[Flutter iOS App Extensions](https://docs.flutter.dev/platform-integration/ios/app-extensions)）。
- **PWA / Mobile Web**：iOS 仅允许“手动添加到主屏幕”的独立 Web App 使用 Web Push，不支持 Background Sync，无锁屏 Live Activities、NSE 密文解密、硬件生物识别签名与 App Intents（[WebKit iOS Web Push](https://webkit.org/blog/13878/web-push-for-web-apps-on-ios-and-ipados/)）；仅适合作为未来 Daemon 可选的“零安装临时查看/应急审批”附属入口。

---

## 三、移动端 UI 面板与卡片插件架构（衔接 `plugin-mechanism.md`）

仓库已有 [plugin-mechanism.md](plugin-mechanism.md) 确立了 Desktop 与 Daemon 的原生插件体系（独立于 MCP / Connect Apps）。当移动端同样需要支持**第三方/扩展的 UI 面板与卡片**时，先澄清一个常见误区：

> **误区澄清：用 Expo / React Native 并不能复用 Metheus 桌面端的 React UI 插件。**
> 1. 桌面端是 Web React（DOM/CSS），RN 是 `<View>`/`<Text>`，社区 Web 插件扔进 RN 无法运行；
> 2. RN 依赖 Metro 打包期静态编译，且 **Apple App Store 审核条款 2.5.2** 严禁在运行时下载并执行改变应用功能的任意外部代码（[App Store Review Guidelines §2.5.2](https://developer.apple.com/app-store/review/guidelines/#software-requirements)）；即使强行热更 JS 到主进程，也毫无安全沙箱，插件一行脚本即可窃取 Daemon Bearer Token。

真正能**一套插件通吃 Desktop + iOS + Android、强安全隔离、且 100% 合法过审**的方案，与 [plugin-mechanism.md](plugin-mechanism.md#三client-端插件架构appsmetheustauri-v2--reactvite) 高度同构——**80/20 双层 UI 渲染架构**，并且放在纯原生主壳里效果最佳：

| 分层与占比 | 承载机制与业界范式 | 适用场景 | 核心收益与安全边界 |
| --- | --- | --- | --- |
| **第一层（80%）：声明式卡片协议（SDUI / JSON Schema）** | 参考 Google **[A2UI](https://a2ui.org)**（[GitHub](https://github.com/a2ui-project/a2ui)）、Microsoft Adaptive Cards、Slack Block Kit：定义约 15–25 个基础原语（布局 `Stack/Grid/Tabs`、展示 `Markdown/Metric/Badge/List/Chart/Diff`、交互 `Button/Toggle/Input/Select`）+ 统一 `action` 回调。Desktop（React）、iOS（SwiftUI）、Android（Compose）各实现一套薄原生渲染器。 | 审批详情卡、定时任务卡、结构化工具结果、多账号选择器、表单确认、状态仪表盘 | 1. **100% 原生手感**，自动跟随深浅色与系统字体；<br>2. **可直达 iOS Widget 与锁屏 Live Activity**（WebView 根本做不到）；<br>3. **顺手解决 Bot 的 Generative UI**（LLM 天然擅长按 JSON Schema 输出）；<br>4. 零外部代码执行，100% 过审，一次实现渲染器后新增插件免发版。 |
| **第二层（20%）：沙箱 WebView 面板（HTML/JS/CSS）** | 插件由 Daemon 托管标准 Web 静态包（`/plugins/{id}/assets/*`），Desktop 用 `<iframe sandbox>`，iOS 用受限 **`WKWebView`**，Android 用受限 **`WebView`**，通过极简白名单 `postMessage` 桥（沿用 [plugin-mechanism.md](plugin-mechanism.md#33-tauri-v2-下承载沙箱-iframe--自定义协议的关键工程细节) 的 `metheus-ui/v1`）仅暴露 `theme`、`resize`、`emitAction/rpc`。 | 复杂交互图表、DAG 流程图、白板、富媒体/Artifact 预览器、自定义工作台面板 | 1. **一套 Web 插件代码真正通吃 Desktop + iOS + Android**；<br>2. 独立不透明 Origin + 严格 CSP（默认 `connect-src 'none'`），宿主代发 RPC，插件**永远拿不到 Daemon Token**；<br>3. 符合 Apple 对沙箱 WebKit 展示 Web 内容的规范，插件崩溃不拖垮主 App。 |

**对主壳选型的结论**：前期只需先落地第一层 **Card JSON Schema** 声明式渲染器；待生态真正需要自定义复杂交互面板时，在协议里增加 `type: "webview_panel"` 节点即可在纯原生壳里平滑拉起沙箱 `WKWebView`/`WebView`——**绝不需要为了 UI 插件把主 App 降级为 WebView 或 RN**。

---

## 四、纯双端原生的工程治理：UI 一致性与 AI 主导开发铁律

### 4.1 纯双端如何保持 UI 一致？（设计一致，而非像素一致）

顶级移动产品（如 Linear、ChatGPT、Claude、Telegram）在双端均追求**“品牌与心智一致，而非像素级强行一致”**：

- **严格统一**：信息架构（Inbox、审批流、对话页、设置层级）、品牌色/语义色/暗黑模式/字号层级/圆角与间距、SDUI 卡片结构与业务文案。
- **各顺其性**：导航栏与返回手势（iOS 右滑返回 vs Android 预测性返回）、系统弹窗与文件/相册选择器、输入法与触觉反馈。

工程上靠 **4 个极轻的抓手** 锁死双端不跑偏：
1. **单一 `design-tokens.json`**：颜色、间距、圆角、字号层级只维护一份，脚本自动生成 SwiftUI `Theme.swift` 与 Compose `Theme.kt`。
2. **单一 `card-schema.json`**：对话流里的审批卡、任务卡、插件卡片结构完全由同一份 JSON 驱动。
3. **声明式范式天然对称**：SwiftUI 与 Jetpack Compose 高度一一对应（`VStack/Column`、`LazyVStack/LazyColumn`、`Sheet/ModalBottomSheet`、`@Observable/StateFlow`），结构翻译极直白。
4. **先单端定型，再同步第二端**：不在交互天天变的探索期双端同步瞎改，第一端真机打磨定型后再同步第二端。

### 4.2 为什么纯原生反而更适合 AI 主导开发？

在 AI 编码时代，“多写一种语言的代码量”已不再是核心瓶颈；真正决定 AI 开发效率与上限的，是**工具链是否干净、编译报错是否精确**：

- **纯原生（SwiftUI + Compose）**：强类型编译器（`swiftc`/`kotlinc`）直接给出精确到行和类型的报错，训练语料极其丰富，AI 跑几轮 `xcodebuild` / `gradle` 即可自愈。
- **跨端框架（Expo CNG / KMP / Rust UniFFI）**：一旦涉及多扩展 target、Config Plugin 改 `.pbxproj`、Gradle 编 `XCFramework`、C++ JSI 桥接报错，往往跨三层工具链，AI 极易在环境报错里反复打转。

| 分类 | 具体工作内容 | AI 主导开发的真实表现 |
| --- | --- | --- |
| **AI 降维打击区**（占代码量 70%–80%） | SwiftUI / Compose 页面、SDUI 卡片渲染器、OpenAPI 客户端、SQLite 缓存与迁移、SSE 状态机、RFC 8291 解密、单元测试 | **极稳**。只要 Spec 与契约明确，AI 可将已定型的第一端 SwiftUI 高质量对照生成 Android Compose。 |
| **真正卡人的区**（占坑位 70%） | 1. Xcode `.pbxproj` / 证书 / Provisioning Profile / App Group / Entitlements（尤其挂 NSE、Widget 时）<br>2. 真机手感与系统玄学（流式输出滚动锚定、键盘弹起动画、锁屏 APNs 唤醒 NSE 内存红线、国产安卓后台杀进程）<br>3. 最新 OS API 细节（iOS 26 / Android 16 新签名，需向 AI 喂最新官方文档） | **AI 无法独立闭环**，必须人在真机实测、抓日志/录现象喂给 AI 修复。（注：选 Expo/KMP 时这 30% 坑一个也逃不掉，反而多一层跨端排查成本。） |

### 4.3 AI 主导双端纯原生的 4 条防翻车铁律

1. **iOS 必须用 `XcodeGen` 或 `Tuist` 声明式管理工程**：严禁让 AI 直接编辑 `.pbxproj`（极易改坏 UUID 引用）。用可读的 `project.yml`（[XcodeGen](https://github.com/yonaskolb/XcodeGen)）或 `Project.swift`（[Tuist](https://tuist.dev/)）声明主 App、NSE、Widget、Share Extension 与 Entitlements，AI 改声明文件几乎零失误。
2. **用“四件套强契约”锁死双端一致性**：`openapi.json`（接口/模型）+ `design-tokens.json`（视觉变量）+ `card-schema.json`（UI 卡片与沙箱桥接）+ **共享测试向量（`test-vectors/`）**（标准 SSE 帧序列、断网 Outbox 重试、RFC 8291 密文解密样例）。让 Swift 与 Kotlin 单测跑过同一批向量，杜绝行为漂移。
3. **先单端真机跑通，再让 AI 对照生成第二端**：先聚焦一端（例如 iOS）在真机跑通扫码配对、锁屏解密推送、流式聊天与审批闭环；交互定型后再以第一端为参考蓝本生成 Android Compose，返工最少。
4. **备齐本地编译与真机验收闭环**：APNs/FCM、生物识别、弱网切网、锁屏审批在模拟器里无法完整验证，须配备 Mac 跑 `xcodebuild` 与真实 iOS / Android 手机做关键里程碑验收。

---

## 五、Metheus 移动端特有的四大底层技术挑战与远瞻解法

### 5.1 挑战 1：私网连接、配对与弱网漫游

Metheus 坚持自托管与隐私优先：Daemon 默认仅监听 IPv4 loopback，远程连接强制 HTTPS，官方推荐 **Tailscale Serve**（[README](../../README.md#installation) · [Agent Daemon 指南](../../apps/agent-daemon/README.md#desktop-connection)）。

| 接入层级 | 技术机制（一手事实） | 对 Metheus 移动端的价值与权衡 |
| --- | --- | --- |
| **L1：零改动远程 HTTPS（Phase 1 首选）** | **Tailscale Serve**（自动签发受系统信任的 `*.ts.net` TLS 证书，仅 tailnet 可达）或 **Cloudflare Tunnel**（`cloudflared` 出站隧道 + Cloudflare Access 零信任策略）。[Tailscale Serve](https://tailscale.com/docs/features/tailscale-serve) · [Cloudflare Tunnel](https://developers.cloudflare.com/cloudflare-one/connections/connect-networks/) | 无需改动 Daemon 监听模型，自动满足 iOS ATS 与 Android Network Security Config 对公信证书的严格要求。缺点是 Tailscale 模式要求手机额外开启 Tailscale VPN。 |
| **L2：App 内嵌私网节点（Phase 2+ 体验突破）** | **Tailscale `tsnet` / `libtailscale`**：将 WireGuard/Tailscale 节点作为库直接嵌入应用进程，不占用全局系统 VPN 槽位。[Tailscale tsnet](https://tailscale.com/kb/1244/tsnet) | 消除用户连 Metheus 时与公司 VPN / 分流 VPN 冲突的最大痛点。需权衡引入 Go 库的包体与功耗，作为可选连接模式。 |
| **L3：扫码配对（复用现有深链）** | 复用 Desktop 已有 `metheus://pair?service=<origin>&code=<code>` 协议（10 分钟有效、一次性兑换 32 字节设备 Token）。[main.rs](../../apps/metheus/src-tauri/src/main.rs#L70-L85) · [pairing.rs](../../apps/agent-daemon/src/api/pairing.rs#L202-L256) | Desktop Settings 或 Daemon CLI 生成含该 URI（及可选 `instanceId` 指纹）的二维码，手机扫码即完成配对。 |
| **L4：弱网漫游与 HTTP/3 (QUIC)** | **RFC 9000 QUIC Connection Migration** 允许 Wi-Fi↔5G 切换、IP 变更时保持 Connection ID 不断流。[RFC 9000 §9](https://www.rfc-editor.org/rfc/rfc9000.html#section-9) | 选用系统原生 `URLSession`（原生支持 HTTP/3）与 `OkHttp`（或 Cronet 扩展），配合开启 QUIC 的反向代理（Caddy / Cloudflare / Nginx），大幅降低通勤切网时的流式回复中断率。 |

**证书信任边界**：移动端严格继承桌面端“绝不静默放行不可信证书”的原则（[main.rs](../../apps/metheus/src-tauri/src/main.rs#L195-L263)），对私有部署引导使用 Tailscale Serve、ACME DNS-01 域名证书或系统显式安装的私有根 CA（原生网络栈自动识别）。

### 5.2 挑战 2：后台断联、零知识 E2EE 推送与锁屏审批闭环（最关键痛点）

**固有约束（已验证事实）**：
1. iOS 退后台数秒内冻结套接字、Android Doze 推迟后台网络；仅靠现有的在线 `/conversations/events` SSE 无法在锁屏/杀进程后送达 [bot-background-work.md](../specs/bot-background-work.md#device-notifications) 定义的 4 类 Device Notifications。
2. Apple APNs Token 认证绑定发布者 Apple Developer Team 的 `.p8` 私钥与 Bundle ID；Google FCM HTTP v1 绑定发布者 Firebase 服务账号私钥（[Apple APNs Token Auth](https://developer.apple.com/documentation/usernotifications/establishing-a-token-based-connection-to-apns) · [FCM HTTP v1](https://firebase.google.com/docs/cloud-messaging/http-server-ref)）。**发布者绝不能把私钥发给每个自托管用户的 Daemon。**

**远瞻解法：无状态零知识 E2EE Push Relay + Android UnifiedPush 并行**

```text
[自托管 Agent Daemon]
  │ 1. 用设备注册的 P-256 公钥按 RFC 8291 (aes128gcm) 加密推送载荷
  │    (含 botId, kind, 摘要, approvalId, expiry)
  ▼ HTTPS POST (仅含目标 pushToken/gateway + 密文 blob，无明文元数据)
[Metheus Push Relay (无状态、开源、可自建)]
  │ 2. 用发布者持有的 APNs .p8 / FCM 凭据透传密文
  ▼ APNs (mutable-content: 1) / FCM High-Priority Data Message
[iOS UNNotificationServiceExtension / Android FirebaseMessagingService]
  │ 3. 从 Keychain Access Group / Android Keystore 取私钥，用原生 CryptoKit / javax.crypto 本地解密
  ▼
[系统通知中心 / 锁屏可交互卡片 / Live Activity / Live Update]
  │ 4. 用户点击“批准 / 拒绝” (UNNotificationAction / Notification Action)
  │    高风险审批触发 Face ID / BiometricPrompt + CryptoObject
  ▼ 直连用户私网 Daemon: POST /bots/{bot}/approvals/{id}
[Agent Daemon 原子裁决并经 /conversations/events 同步其余设备]
```

关键工程要点：
- **端到端加密标准**：采用 **RFC 8291 (`aes128gcm`)**（Web Push 与 UnifiedPush 共同标准）。即便中继被完全攻破，攻击者也看不到任何 Bot 名、对话内容、工具参数或审批详情。[RFC 8291](https://www.rfc-editor.org/rfc/rfc8291.html) · [UnifiedPush Spec](https://unifiedpush.org/developers/spec/)
- **Android 零中继自托管路径**：Android 原生并行支持 **UnifiedPush**（用户可配自建 ntfy / Sunup Distributor，不经任何 Metheus 或 Google 服务器），复用同一套 RFC 8291 载荷格式。
- **iOS 本地解密极轻量**：APNs 携带 `mutable-content: 1` 唤醒 `UNNotificationServiceExtension`，原生 Swift + `CryptoKit` 仅消耗极少内存（远低于 ~24–30 MiB 扩展红线），毫秒级解密后填充展示内容与交互分类。[Apple UNNotificationServiceExtension](https://developer.apple.com/documentation/usernotifications/unnotificationserviceextension)
- **锁屏审批与安全分级**：利用 `UNNotificationAction` / `UNTextInputNotificationAction`（设 `authenticationRequired`）与 Android `NotificationCompat.Action` + `RemoteInput` 实现锁屏快捷确认或短语音/文字纠偏（[Apple Actionable Notifications](https://developer.apple.com/documentation/usernotifications/declaring-your-actionable-notification-types)）；高风险操作（`shell` 或未分类 MCP 写操作）强制拉起轻量审批页并触发 **Secure Enclave / `BiometricPrompt.CryptoObject`** 认证后提交，严格遵守 [mcp-and-cross-device-execution.md](../specs/mcp-and-cross-device-execution.md#mcp-tool-permissions-and-bot-approval-rules) 的一次性审批与配置 revision 绑定语义。
- **长任务进度面**：用 **iOS ActivityKit（Live Activities / Dynamic Island，支持 APNs 远程更新）** 与 **Android 16+ Live Updates（`Notification.ProgressStyle`）** 展示多步骤 Subagent 与 Scheduled Task 进度。[Apple ActivityKit](https://developer.apple.com/documentation/activitykit) · [Android Live Updates](https://developer.android.com/develop/ui/views/notifications/live-update)
- **与现有静默补拉一致**：与 `main` 上 `/conversations/events` 的 `caught_up` 边界保持一致——历史补拉严格静默，活跃前台阅读同一会话时抑制重复推送。

### 5.3 挑战 3：OAuth / MCP 授权与安全凭据

延续 [mcp-client-and-authorization.md](mcp-client-and-authorization.md#desktopmobile-与-daemon-的授权分工)：**Daemon 负责 OAuth 事务、PKCE、换 token、刷新与密封存储；移动端仅负责唤起系统安全浏览器并展示结果。**

1. **系统安全授权会话（遵循 [RFC 8252](https://www.rfc-editor.org/rfc/rfc8252.html)）**：iOS 使用 **`ASWebAuthenticationSession`**（[Apple 文档](https://developer.apple.com/documentation/authenticationservices/aswebauthenticationsession)），Android 使用 **Android Custom Tabs / Auth Tabs**（[Chrome Custom Tabs](https://developer.chrome.com/docs/android/custom-tabs)），禁止内嵌 WebView 登录第三方服务。
2. **回调路径**：首选 Daemon 侧固定公网/可达 HTTPS 回调（授权后由网页提示返回 App，App 监听授权事务）；次选通过 **iOS Universal Links**（`/.well-known/apple-app-site-association`）与 **Android App Links**（`/.well-known/assetlinks.json`）接管精确 HTTPS 回调 URI，再经已配对通道交回 `code`/`state`/`iss`（[Apple Universal Links](https://developer.apple.com/documentation/xcode/supporting-universal-links-in-your-app) · [Android App Links](https://developer.android.com/training/app-links/verify-android-applinks) · [agentDaemon.ts](../../apps/metheus/src/lib/agentDaemon.ts#L160)）。严禁在生产 OAuth 中使用无域名校验的自定义 Scheme。
3. **硬件级凭据信任根**：iOS 将配对 Token 与 E2EE 推送私钥存入共享 **Keychain Access Group**（设 `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly` 禁止 iCloud 同步），设备签名密钥交由 **Secure Enclave**（[Apple Secure Enclave](https://developer.apple.com/documentation/security/protecting-keys-with-the-secure-enclave)）；Android 存入 **Keystore（优先 StrongBox/TEE）**，敏感审批绑定 **`BiometricPrompt.CryptoObject`**（[Android Keystore](https://developer.android.com/privacy-and-security/keystore) · [Android Biometric Auth](https://developer.android.com/identity/sign-in/biometric-auth)）。

### 5.4 挑战 4：Offline-first 本地缓存与同步模型

基于当前 `main` 已实现的 `GET /conversations/events`（跨 Bot 全局同步）补齐移动端 Offline-first 闭环：

- **本地原生 SQLite 镜像**：iOS（GRDB / SQLite，存于 App Group 共享目录供主 App、NSE、Widget、Share Extension 共用）与 Android（Room）缓存 Bot 列表、最近消息、待审批队列、Scheduled Tasks 摘要、附件缩略图与同步游标 `last_event_id`，实现冷启动 **< 100ms 秒开**、地铁/飞行模式离线可读可写草稿。
- **增量消息分页**：在 Daemon 侧补齐 `GET /bots/{id}/messages?after=<msgId>&limit=<n>`，消除切换会话或重连时的全量历史拉取。
- **幂等离线发件箱（Idempotent Outbox）**：离线/弱网发消息或语音转写时，客户端生成 UUIDv7 `clientMessageId` 写入本地 Outbox 并乐观上屏；恢复连通后按序提交 `POST /bots/{id}/messages`（携带 `clientMessageId`），Daemon 在 SQLite 做唯一性去重，确保重连重试**零重复发送、零丢消息**。

---

## 六、未来 3–5 年（2027–2030）的远瞻视角：AI Agent 时代的手机形态

> **方法说明**：本节明确区分 **【2026 已落地事实】** 与 **【2027–2030 演进推演】**。未来 3–5 年，手机上的 AI Agent 客户端不是“缩小版桌面聊天窗”，而是**随时在线的个人数字团队指挥台与环境感知终端**。

### 1. OS 级意图与环境计算入口（Ambient OS Surfaces）
- **【2026 已落地事实】**：Apple `App Intents` 已统一 Siri、Shortcuts、Spotlight、Action Button、Interactive Widgets 与 iOS 18+ `ControlWidget`；`ActivityKit` 让实时任务常驻锁屏、Dynamic Island、StandBy 与 Apple Watch Smart Stack（[App Intents](https://developer.apple.com/documentation/appintents) · [ControlWidget](https://developer.apple.com/documentation/widgetkit/creating-controls-to-perform-actions-across-the-system) · [ActivityKit](https://developer.apple.com/documentation/activitykit)）。Android 16 推出 **`AppFunctions`**（向系统助手与端侧模型暴露强类型可调用工具）与 **`Live Updates`**（[AppFunctions](https://developer.android.com/ai/appfunctions) · [Live Updates](https://developer.android.com/develop/ui/views/notifications/live-update)）。
- **【2027–2030 演进推演】**：用户主动点开主 App 的频次会下降，而通过 OS 表面与 Bot 协作的频次将增长 5–10 倍——Action Button / 快捷磁贴一键对默认 Bot 语音下达任务；对 Siri / Android 助手口述直接经 App Intents / AppFunctions 静默入队到 Metheus Daemon；锁屏与桌面 Widgets 常驻待审批计数与活跃 Subagent 进度。

### 2. 语音优先、实时纠偏与穿戴/车载中枢
- **【2026 已落地事实】**：iOS 26 推出全端侧流式语音识别框架 **`SpeechAnalyzer` / `SpeechTranscriber`**（`AsyncSequence` 长音频流式识别）；Android 提供端侧 `SpeechRecognizer` 与 ML Kit GenAI（[Apple SpeechAnalyzer](https://developer.apple.com/documentation/speech/speechanalyzer) · [Google ML Kit GenAI](https://developers.google.com/ml-kit/genai)）。
- **【2027–2030 演进推演】**：Metheus 的 Bot 在执行长任务时天然支持经 Rig Inbox 接收追加指令并用 `redirect_work` 纠偏活跃 Subagent（[Agent Daemon 指南](../../apps/agent-daemon/README.md#control-ongoing-work-in-chat)）。通勤步行时通过耳机免提听取进展并随时插话纠偏；Share Sheet / 相机一秒投喂网页、PDF、白板照给指定 Bot；手机成为 Apple Watch / Wear OS / CarPlay / Android Auto 与 2027–2030 普及的轻量 AI 眼镜的本地加密与算力中枢。

### 3. 端 Daemon 混合推理（Hybrid On-Device AI + Agent Daemon）
- **【2026 已落地事实】**：Apple **`FoundationModels`** 框架已开放原生 Swift API（`SystemLanguageModel.default`、Guided Generation、Tool Calling，全端侧零云端成本）；Android 通过 **`AICore`** 管理 **Gemini Nano** 并经 **ML Kit GenAI** 开放摘要、改写与多模态理解（[Apple FoundationModels](https://developer.apple.com/documentation/foundationmodels) · [Android AICore](https://developer.android.com/ai/aicore)）。
- **【2027–2030 演进推演】**：端侧小模型不替代 Daemon 上的前沿大模型与长期记忆，而是精准补齐**离线、零延迟、高隐私预处理**空白：

| 职责分层 | 留在手机端侧（FoundationModels / Gemini Nano / SpeechAnalyzer） | 留在 Agent Daemon（前沿云端/自建模型 + Rig） |
| --- | --- | --- |
| **语音与捕获** | 离线流式 STT 转写、口语整理、拍照 OCR 与图像初筛 | 复杂多模态推理、跨文档综合分析 |
| **隐私与安全** | 本地 PII/敏感凭据脱敏预检、通知密文解密后的极简摘要 | 凭据密封存储、MCP OAuth 与工具权限裁决 |
| **离线与弱网** | 离线草稿意图分流（判断投给哪个 Bot）、本地缓存快速语义预检 | 全量 UserMemory、Observational Memory、Recall 与持久化写入 |
| **调度与执行** | 解析本地 OS 意图（App Intents / AppFunctions）打包结构化请求 | 复杂规划、Subagent 编排、Scheduled Tasks、远程 MCP 与跨设备路由 |

### 4. 手机作为 Metheus 的一等 Target Device
- **【2027–2030 演进推演】**：将现有 `/api/desktop-tools` 泛化为 **Device Tool & Capability Protocol**（`/api/device-tools`），手机向 Daemon 声明受控移动能力集：`mobile.clipboard.read`、`mobile.calendar.query/create`、`mobile.reminders.create`、`mobile.shortcut.run`（触发预授权的 iOS Shortcut / Android AppFunction）、`mobile.location.once`、`mobile.photos.pick`（拉起系统选择器挑选单张照片，不索取全相册权限）。
- 手机处于后台时，Daemon 经 E2EE Push 唤醒并弹出目标设备确认通知，经本地生物识别批准后建立一次性回传会话，严格守住“跨设备点名、仅目标设备能批准并执行”的安全边界（例如在 Mac 桌面让 Bot“把我刚在手机拍的白板照片整理成 Linear Issue”）。

### 5. UI 范式演进：从“聊天气泡”到“Async Agent Inbox + 实时审批流”
结合 Metheus 的持久化 Bot、后台 Scheduled Tasks、Subagents 与审批模型（[GLOSSARY](../../GLOSSARY.md)），移动端首屏应跳出单一聊天框，演进为四类核心视图：
1. **Async Agent Inbox（默认首屏）**：跨所有 Bot 的统一时间线，按优先级置顶 **Pending Approvals**（一滑/点击即批）、**Active Runs**（活跃 Subagent/定时任务进度卡）与 **New Findings**（后台新发现）。
2. **Conversation Stream（对话流 + SDUI/沙箱卡片）**：Markdown 流内嵌声明式卡片（审批、重试、定时任务、MCP 状态、第三方 UI 面板）与按需拉起的沙箱 WebView 面板。
3. **Voice Orb / Quick Capture（底部一触入口）**：流式语音对话与实时纠偏、拍照/粘贴快速分发。
4. **Device & Connect Apps Console（轻量管理面）**：管理配对设备、Bot 审批规则、MCP 授权与 Scheduled Tasks。

---

## 七、仓库契约布局与分阶段落地路线图

### 7.1 推荐的“强契约 + 纯原生”仓库组织（兼顾未来可选 Sans-I/O 演进）

```text
metheus/
├── contracts/                      [新增] 语言无关的跨端唯一事实源（CI 强校验防漂移）
│   ├── openapi.json                由 apps/agent-daemon 自动导出（REST + SSE 事件结构）
│   ├── design-tokens.json          颜色/暗黑模式/字号/间距/圆角，生成 Theme.swift & Theme.kt
│   ├── card-schema.json            SDUI 声明式卡片原语 + metheus-ui/v1 沙箱 WebView 桥接规范
│   └── test-vectors/               共享确定性测试向量（SSE 重连序列、Outbox 去重、RFC 8291 密文样例）
├── crates/
│   ├── daemon-instance/            (已有)
│   ├── logging/                    (已有)
│   └── metheus-client-core/        [按需延后] 仅当双端维护状态机确实痛时再抽的 Sans-I/O 纯逻辑内核
├── apps/
│   ├── agent-daemon/               核心 Daemon（导出 openapi.json，承载移动化协议增量）
│   ├── metheus/                    Desktop (Tauri v2)
│   ├── push-relay/                 [新增] 极简无状态开源 E2EE Push Relay (Rust/Axum)
│   ├── mobile-ios/                 [新增] 纯 Swift + SwiftUI（XcodeGen/Tuist 管理主 App + NSE + Widget + Share + AppIntents）
│   └── mobile-android/             [新增] 纯 Kotlin + Jetpack Compose（Gradle 管理主 App + FCM/UnifiedPush + AppFunctions + Live Updates）
```

### 7.2 分阶段演进路线图与 `apps/agent-daemon` 增量协议需求

| 阶段 | 核心交付目标 | 对当前 `main` 上 `apps/agent-daemon` 的增量协议需求 | 验证里程碑 |
| --- | --- | --- | --- |
| **Phase 0：Daemon 移动化契约与无状态中继**（3–4 周） | 1. 建立 `contracts/`（自动导出 `openapi.json`、`design-tokens.json`、`card-schema.json`、`test-vectors/`）。<br>2. Desktop Settings 增加“生成移动端配对二维码”界面（复用 `metheus://pair`）。<br>3. 落地极简无状态开源 `apps/push-relay` 原型。 | 1. **扩展现有 `/conversations/events`**：在已有的 `message` / `caught_up` / `device_notification` 基础上，补充跨 Bot 的审批状态变更与活跃工具/Run 摘要事件。<br>2. **待审批快照与增量分页**：新增 `GET /api/approvals?status=pending` 与 `GET /bots/{id}/messages?after=<msgId>&limit=<n>`。<br>3. **发送幂等键**：`POST /bots/{id}/messages` 支持可选 `clientMessageId`（UUIDv7）SQLite 去重。<br>4. **设备能力与推送订阅**：配对兑换扩展 `deviceType`（`desktop`\|`ios`\|`android`）与 `capabilities`；新增 `PUT/DELETE /api/devices/current/push-subscription`（存 gateway URL、push token、RFC 8291 `p256dh` 与 `auth`）。 | Rust 集成测试验证 `openapi.json` 导出无漂移、断网重发零重复消息、以及 RFC 8291 端到端密文往返通过共享测试向量。 |
| **Phase 1：单端纯原生 MVP — 随身指挥台与锁屏审批闭环**（6–10 周） | 1. 聚焦第一端（例如 **iOS 纯 SwiftUI + XcodeGen**）真机跑通全闭环：扫码配对（Tailscale Serve / HTTPS）、Offline-first SQLite、Async Agent Inbox、Conversation 聊天 + 第一层 SDUI 卡片、拍照/附件、Scheduled Tasks、MCP OAuth（`ASWebAuthenticationSession`）。<br>2. APNs E2EE 推送 + `UNNotificationServiceExtension` 原生 `CryptoKit` 解密 + 锁屏审批 + Secure Enclave 生物识别确认。 | 1. **后台 E2EE 推送派发**：在现有 `store/notifications.rs` 的 4 类事件触发时，对未处于前台活跃阅读的已订阅移动设备异步发送 RFC 8291 密文推送。<br>2. **OAuth 移动回调验证**：在 `config.toml` 的 `[mcp_oauth]` 验证公网 HTTPS 回调与 Universal Links 接力（衔接 [MCP 调研](mcp-client-and-authorization.md)）。 | 真实手机通过蜂窝网经 Tailscale Serve 连远程 Daemon：锁屏收到密文推送并本地解密，Face ID 批准一次 MCP 写操作，Desktop 实时同步已批准状态。 |
| **Phase 1.5：AI 对照补齐第二端**（4–6 周） | 以已定型的第一端为蓝本，依托 `contracts/` 四件套由 AI 对照生成 **Android 纯 Jetpack Compose**（含 Room 缓存、FCM + UnifiedPush 并行解密、`BiometricPrompt.CryptoObject`、Custom Tabs + App Links），全量通过同一批 `test-vectors/`。 | 无新增硬协议需求（复用 Phase 0–1 全部接口）。 | 双端在真机上通过同一批配对、离线重试、锁屏审批与 SDUI 卡片一致性验收。 |
| **Phase 2：OS 环境计算、语音纠偏与沙箱插件面板**（8–10 周） | 1. iOS Live Activities / Dynamic Island 与 Android 16+ Live Updates 实时追踪 Subagent 与定时任务。<br>2. Share Sheet 一键投喂、iOS App Intents / Action Button / ControlWidget 与 Android AppFunctions / Widgets。<br>3. 端侧流式语音（`SpeechAnalyzer` / `SpeechRecognizer`）与免提纠偏（`redirect_work`）。<br>4. 落地第二层插件容器：**沙箱 `WKWebView`/`WebView` + `metheus-ui/v1`**。<br>5. 评估可选集成 `libtailscale` 消除 VPN 冲突。 | 1. **Activity / Progress 推送令牌**：支持为长耗时 Run 登记短期进度推送 Token 并输出标准化阶段进度字段。<br>2. **捕获来源元数据**：消息提交支持来源标记（`share_sheet`、`voice_barge_in`、`os_intent`）。<br>3. **插件资产与 RPC 路由**：对接 [plugin-mechanism.md](plugin-mechanism.md) 的 `/plugins/{id}/assets/*` 与 `/plugins/{id}/rpc`。 | 锁屏动态岛/状态栏完整展示多步骤 Subagent 进度；步行免提语音打断纠偏并仅汇报纠偏后结果；同一 Web 插件面板在 Desktop / iOS / Android 均安全隔离运行。 |
| **Phase 3：端 Daemon 混合智能与一等 Target Device**（2027–2030） | 1. **手机成为一等 Target Device**：暴露受控移动能力（快捷指令/AppFunctions、日历/提醒、剪贴板、单次位置、选定照片）。<br>2. **Hybrid On-Device AI**：接入 Apple `FoundationModels` 与 Android `AICore` (Gemini Nano) 实现本地脱敏、离线分流与通知摘要。<br>3. **穿戴与车载延伸**：Apple Watch / Wear OS / CarPlay / AI 眼镜入口。<br>4. **（按需）抽离 Sans-I/O `crates/metheus-client-core`**（仅当双端同步逻辑确实复杂到同步维护疼痛时触发）。 | 1. **泛化设备工具通道**：将 `/api/desktop-tools` 演进为统一的 `/api/device-tools`，支持按能力集路由并区分“常驻在线执行”与“推送唤醒执行”。<br>2. **端侧预处理扩展字段**：支持客户端附带本地脱敏与意图预分类提示。 | 桌面端对话向 Bot 发出跨手机与云端 MCP 的联合任务，手机经推送唤醒并完成硬件级生物识别审批，安全执行后回传结果至同一 Conversation。 |

---

## 八、启动前决策检查清单

在启动 Phase 0 之前，确认以下 4 项前提即可直接进入规格与实施：

1. **首发第一端选择**：优先以 **iOS（SwiftUI + XcodeGen）** 还是 **Android（Jetpack Compose）** 作为第一端完成真机闭环与交互定型？
2. **E2EE Push Relay 托管定位**：是否由 Metheus 官方运行轻量、无状态、开源的默认 E2EE Push Relay（服务官方商店包的 APNs/FCM 投递），同时保留 `relayUrl` 自建配置与 Android UnifiedPush 零中继选项？
3. **官方分发与域名**：确定官方 App Bundle ID / Package Name 及托管 `apple-app-site-association` / `assetlinks.json` 的固定 HTTPS 域名（供 Universal Links / App Links 与推送证书绑定）。
4. **触发抽离 Sans-I/O 共享内核的门槛**：约定仅当“双端纯原生同步逻辑变更导致连续出现两端行为不一致 bug”时，才抽离 `crates/metheus-client-core`；在此之前严守“强契约 + 共享测试向量 + 纯原生工程零跨端债”原则。
