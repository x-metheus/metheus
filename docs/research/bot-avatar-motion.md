# Metheus Bot 独立头像包与 Logo 动效调研

**建议**　默认 Bot 用[提供的双眼正面图](../assets/metheus-front-reference.svg)，应用保留[单眼侧面 Logo](../../apps/metheus/src/components/MetheusLogo.tsx)。建议共用时钟和品牌色，各自控制触发条件。由 Metheus 将会话事实归纳为八种持续姿态和一次完成动作，独立头像包只负责呈现。**等结果时看向一旁，等用户时正视并停住**。前者无需干预，后者应指向具体操作。

[打开离线动效样稿](./bot-avatar-motion.html)（下载后用浏览器打开）。点“演示一轮”观察状态切换，途中可以改姿态、换外观，或单独触发侧面 Logo。“只看表情”固定身体，便于比较眼神、眨眼和口型。“只看形体”固定表情，保留旋转、挤压、伸展、缩放和位移。再次点击当前模式可恢复完整动作。再次选择同一姿态可重播入场动作。样稿内置 DiceBear 13 款示例，种子均为 `Mia`。默认正面取自附件。样稿用模拟事件，不连接真实会话。

调研基线为 [Metheus `1d0f0c89`](https://github.com/x-metheus/metheus/tree/1d0f0c891c3107859eaa0f05b90193a8e1317980)、[Rig 0.47.1](../../Cargo.lock#L6201-L6304) 和 DiceBear 11.2.0。下文区分已核实的行为与设计建议。动作参数是首轮试验值，尚未在 Tauri 上测量帧率。Grok 官网两篇文章经搜索索引中的官方原文核对，直连时返回 403。本次仅增补调研和演示材料，保留原应用代码、协议与已发布的品牌资产。

## 从 Rig 到用户看到的状态

[ADR 0017](../agents/adr/0017-rig-agent-daemon.md)把持久工作交给独立的 Agent Daemon。桌面断开后任务可以继续。当前入口是 [AgentDesktop 选中的会话](../../apps/metheus/src/components/AgentDesktop.tsx#L383-L385) → [会话快照和增量合并](../../apps/metheus/src/lib/conversationSession.ts#L207-L282) → [AgentConversation 活动提示](../../apps/metheus/src/components/AgentConversation.tsx#L60-L73)。头像应复用这条路径，避免再次订阅事件流。

### 已核实的边界

| 层次 | 一手依据与含义 |
| --- | --- |
| Rig 执行 | [Metheus 锁定的各 crate](../../crates/agent/Cargo.toml#L26-L30) 和 [插件装配](../../crates/agent/src/agent/runtime.rs#L130-L160) 使用 ECS 与 Harness。[`TurnOutcome`](https://github.com/0xPlaygrounds/rig/blob/f4d73dacdfabb3d9daa3f1de091efa490a84c601/crates/rig-ecs/src/agent.rs#L883-L910) 有 `Answered`、`Failed`、`Stopped`。`Settled` 标记这一轮结束。[`Waiting`](https://github.com/0xPlaygrounds/rig/blob/f4d73dacdfabb3d9daa3f1de091efa490a84c601/crates/rig-ecs/src/stage.rs#L601-L621) 可表示同一回复中的调用因互斥而等候前序调用。它不能作为请求用户操作的依据。 |
| 模型输出 | [Rig 流事件](https://github.com/0xPlaygrounds/rig/blob/f4d73dacdfabb3d9daa3f1de091efa490a84c601/crates/rig-core/src/streaming/event.rs#L83-L126) 区分 `Text`、`Reasoning`、`Arguments` 等。[Metheus 的转发逻辑](../../crates/agent/src/agent/conversation.rs#L1086-L1119) 筛选根 Bot 当前模型步骤的非空 `Text`，按 `turnId + segment` 发布临时片段。它能证明有可见文本，无法证明模型正在推理或某个工具正在运行。 |
| 工作与委派 | [工作结算](../../crates/daemon-core/src/store/work.rs#L728-L795) 在尚有委派时可以将工作保留为 `waiting`。[委派测试](../../crates/daemon-core/src/store/work/tests.rs#L507-L550) 覆盖了这个场景。多个输入还可[合并处理](../../crates/daemon-core/src/store/work.rs#L510-L538)。[客户端 `Work`](../../apps/metheus/src/lib/generated/daemonApi.ts#L719-L724) 以 `messageId` 标识，没有可与片段直接关联的 `turnId`。 |
| 回合与结果 | [结束处理](../../crates/agent/src/agent/conversation.rs#L1221-L1329) 允许中途已有回复、末步无正文，也单独处理[用户取消电脑协助](../../crates/agent/src/agent/bot_computer/help.rs#L76-L88)。`Answered` 仍可能是空回复失败。`committed` 可以只关闭一段，`settled` 也可能与另一轮的输出并存，见[多段并发测试](../../apps/metheus/tests/conversation-sync.test.ts#L902-L928)。 |
| 活动短语 | [`set_status`](../../crates/agent/src/agent/activity_status.rs#L18-L38) 提供可本地化的描述性文本。[词汇表](../../GLOSSARY.md)和[服务端测试](../../apps/agent-daemon/tests/conversation/activity_status.rs#L27-L102)明确它是临时数据。它随工作进入等待后仍可保留，[只有所属回合能更新或清除](../../crates/daemon-core/src/store/events.rs#L548-L615)。继续展示原文，不解析关键词、语言、标点或输出速度来驱动动作。 |

### 建议的投影顺序与动作

先按连接范围和 Bot 隔离，再对当前会话做一次聚合。以[最新快照合并且事件流已连接](../../apps/metheus/src/lib/conversationSession.ts#L582-L621)为同步依据。下表从上往下取首个匹配项。一直保留原有审批、问题、错误及重试入口。头像显示最值得注意的一件事，其他并发事实仍由对应消息说明。

| 条件 | 画面语义 | 双眼正面头像的动作建议 |
| --- | --- | --- |
| 没有可信快照、正在连接、离线，或遇到无法解释的唯一工作状态 | `unknown` 状态未同步 | 整体缩至 78%，双眼缩小，淡化并静止。连接情况由宿主文字表达，避免暗示任务停止或出错。 |
| `waitingForUser` 为真，或存在仍需回答的阻塞问题 | `attention` 等你处理 | 从侧倾回正，向前放大、回弹，然后保持在 112%，直视用户。在图形外保留“需要审批”等具体提示。 |
| 当前仍有可见的临时回复段 | `replying` 正在回复 | 身体拉长，随书写方向左右移位和旋转，双眼短扫，周期约 1.8 s。口型独立开合，每组动作后短暂停顿。片段追加不重播。 |
| 任一工作 `running` | `working` 正在处理 | 圆眼平视，嘴角微微上扬。视线左右短扫，身体轻轻前倾，内焰以约 1.45 s 周期缓慢起伏。无文本时也用此状态。 |
| 仅剩委派等待或等待与排队并存 | `waiting` 等结果 | 缩至 91%，眼神看向左上方，向左歪头慢摇，周期约 3.8 s。没有感叹号、催促或“请确认”。 |
| 有可执行的 `queued` 工作 | `queued` 已排队 | 向下挤压并横向撑开，回弹后保持蓄力姿态。未配置模型提供方的队列排除在外。 |
| 无上述活跃工作，当前队列缺提供方，或当前工作有未解决的 `interrupted`、`failed` 或写入错误 | `blocked` 受阻 | 短促摇头后缩小、压扁、侧倾停住，眼尾下垂。错误图标放在头像外。文案区分配置、可重试中断与失败。历史失败不覆盖后续工作。 |
| 连接已同步且无上述信号 | `idle` 待命 | 缓慢呼吸，低频眨眼。列表默认静帧，聚焦时才短暂回应。 |

判定细节来自[客户端返回值](../../apps/metheus/src/lib/conversationSession.ts#L725-L750)、[阻塞问题筛选](../../apps/metheus/src/lib/conversationSession.ts#L436-L467)、[工作错误映射](../../apps/metheus/src/lib/conversationSession.ts#L290-L301)、[提供方缺失判定](../../apps/metheus/src/lib/agentDaemon.ts#L151-L153)和[队列原因](../../crates/daemon-core/src/store/timeline.rs#L594-L599)。实现时有四处容易误判。

1. `waitingForUser` 覆盖原生桌面同意、电脑协助或等交还、审批和已放入时间线的凭据请求。它未囊括所有问题。复用 `timeline` 与 `pending` 中的判定，原生问题看 `outcome === 'pending' && card.blocking`，Bot Card 看任一决策组 `blocking && available`。非阻塞选项可操作，但不抢占工作姿态。保留[原有活动提示隐藏规则](../../apps/metheus/tests/conversation-sync.test.ts#L128-L175)。
2. `replying` 表示当前存在待确认的可见文本，不能据此断言还在产生新 token。[快照](../../apps/metheus/src/lib/generated/daemonApi.ts#L168-L176)与[断线恢复](../../apps/agent-daemon/src/api/events.rs#L67-L100)都能带回片段。只读取现有合并结果，交给会话层处理丢弃、迟到、游标和旧回合清空。长时间没有新片段可停在书写姿态，不推断卡死。
3. `blocked` 只跟随当前上下文。以现有 `turnError`、当前重试目标或本次活跃工作转入失败为依据，重试、新工作或问题消除时清除。不要对全部历史 `work` 做一次 `some(failed)`。单个工具失败仍可能[被后续步骤恢复](../../crates/agent/src/agent/tool_observability.rs#L28-L43)。
4. **完成是一次动作 `done`**。仅在连续在线、亲眼观察到同一批活跃 `messageId` 的工作全部转为 `completed`、无其他工作或待处理请求时，在大头像上蓄力、跃起转一圈、落地回弹，约 1.1 s 后回到待命。按本地工作批次去重。切换 Bot、快照重建、回放、取消、失败、状态不明均不补播。[取消测试](../../apps/agent-daemon/tests/conversation/help.rs#L420-L457)也会收到 `settled`。若无法排除取消或无从确认关联，就省略。中途提交、片段清空和 `settled` 单独出现时均不触发。该动作仅表示本轮结束，不宣称用户目标已达成。

**示例**　用户发来任务 → `queued` → `working` → `replying` → 中途回复落盘，仍有工作 → `working` → 等待子代理报告 → `waiting` → 收到审批 → `attention` → 用户批准后重新计算，仍等报告就回 `waiting` → 最后一个工作完成且没有未答问题 → `done` 一次 → `idle`。如果审批时断线，先显示静态身份图，重连从快照恢复，避免重演这段过程。

### 何时值得扩展协议

第一版不需要新增 Rig 插件。若以后确实要区分“请求模型”和“执行工具”，可利用已有的[模型请求观察点](../../crates/agent/src/agent/conversation.rs#L868-L905)、[工具 Started 与结算记录](../../crates/agent/src/agent/tool_observability.rs#L35-L114)做**额外的结构化投影**。模型请求的建立不等于开始执行，精确计时应取对应调用的 `Started`，按 effect 去重，结算、被替代或取消时移除。多个并发调用用集合计数，过滤 `set_status` 等展示性调用，区分根 Bot 和子代理。只向宿主提供带版本的阶段快照及同口径增量，例如 `model`、`tool`、`delegated`，缺失时回到 `working`。不发送推理正文、工具参数、凭据、日志或内部实体 ID。模型阶段可配向上凝视，工具阶段可配更集中的前倾。现有客户端没有这些精确信号。

## 独立包如何划界

### 现有约束

- **身份稳定性**。[创建 Bot](../../crates/daemon-core/src/store.rs#L520-L528) 时生成随机 UUID，[改名](../../crates/daemon-core/src/store.rs#L551-L590) 保留 ID，[重启测试](../../apps/agent-daemon/tests/duties/scenarios.rs#L188-L207)覆盖改名后的读取。创建前的预览还拿不到 Bot ID。
- **用户选色**。[Bot 资料](../../apps/metheus/src/lib/generated/daemonApi.ts#L66-L71) 没有头像字段，[更新接口](../../apps/agent-daemon/src/api.rs#L279-L304) 拒绝未知字段。[桌面偏好](../../apps/metheus/src/lib/appUiStore.ts#L167-L183) 有按 daemon 地址在本地保存选择的先例。若用户在设备 A 手动换色，设备 B 无法从 Bot ID 推算出这个选择。创建和编辑接口需要接收头像配置。
- **包管理**。当前 [桌面](../../apps/metheus/package.json#L1-L15) 和 [发布工具](../../tools/release/package.json#L1-L8) 都是私有 ESM 包，各自使用 Bun 锁文件。仓库没有根级 JavaScript workspace。独立构建、桌面接入和对外发布是可以分别决定的事项。
- **样式定义**。[DiceBear Definition Schema 3.2.0](https://www.dicebear.com/create-styles/definition-schema/) 可声明部件变体、命名色组、对比度约束和关键帧。`minContrast` 在没有合格候选时仍会选取最接近的颜色。若要求每套配色都达到指定对比度，需要额外验证。该格式描述节点的动画时间线，工作状态优先级和中断恢复仍由使用方定义。当前样稿中的固定 `Mia` 模板没有验证任意变体的兼容性。

### 已确认的首版范围

- **独立包**。在 `packages/avatar/` 独立构建和测试，包名暂定 `@metheus/avatar`。首版只提供 React 接口，桌面通过本地依赖使用，支持离线运行，暂不发布 npm。品牌资源与状态适配放在 `apps/metheus/src/avatar/`。无需依赖 Tauri、Rig、Metheus、宿主样式或 daemon。原生 DOM 接口与 Web Component 留到有实际调用方时再评估。
- **自有定义格式**。采用版本化 JSON Schema，参考 DiceBear 的部件、变体、命名色组和动画时间线。普通角色由 JSON 和 SVG 定义，覆盖局部支点、部件连接、表情、动作、状态与转场。首版只使用仓库内维护的角色与动作。取舍见 [ADR 0039](../agents/adr/0039-separate-avatar-definitions-from-agent-state.md)。
- **角色与品牌**。保留下表 13 款 DiceBear 风格，允许加入原创角色。非 Logo 角色支持组合部件变体，所有变体都要能表现相同的工作状态，具体动作按角色编排。Metheus 正面头像与侧面 Logo 使用相同的定义格式和引擎，品牌资源单独维护，品牌亮相与 Bot 工作状态独立触发。
- **颜色**。每款非 Logo 角色至少 8 套设计配色，首批 13 款共至少 104 个样式与配色组合。按角色定义主体、次要色、强调色、五官、阴影、高光及可选背景，保证五官可辨。Logo 沿用品牌色。当前 HTML 样稿只展示每款一个固定样本，尚未实现多配色和造型生成。

### 已确认的生成与动画规则

- **身份生成**。给定相同的样式、定义版本、种子和显式选择，必须得到相同的外观。按部件独立取随机数。只增加尾巴选项时，眼型和毛色应保持不变。显式指定的调色板和部件优先，其次按种子选择，最后使用样式默认值。换状态不重新取色或换造型。
- **配色生成**。先选择一套设计好的调色板，再在其允许的组合内取色。阴影和高光跟随主体色，保证五官与主体的对比度。切换深浅主题保留角色身份。品牌资源不参与随机配色。
- **角色定义**。支持单文件 JSON，或按样式、配色、表情、动作、状态和 SVG 部件分文件创作。构建时将自有源文件合并为独立定义。手工编排全部 13 款定义。保留适合的 CC0 图形，按动作需求重新绘制部件。构建和运行均不依赖 DiceBear。每款至少提供三个可变化部件，每个部件至少三个变体。极简风格可用眼距、轮廓比例等替代，生成前检查组合兼容性。
- **部件关系**。每个部件可声明父部件、局部支点、连接点、初始变换、绘制顺序、跟随幅度和弹簧参数。Sprouts 的枝叶可以滞后摆动，茎根与盆沿的连接位置必须持续重合。
- **动作组合**。基础动作库提供关键帧、弹簧、周期运动、程序化表情和路径插值。角色可调整目标部件、振幅、频率、相位与缓动。React 管理挂载和输入，SVG 引擎使用 `requestAnimationFrame` 采样和更新部件。
- **角色性格**。沉静、好奇、俏皮、专注、慵懒和活泼等气质调节反应速度、幅度、弹性和眨眼频率。样式提供默认性格，调用方可覆盖。性格不改变工作语义，也不改变 Bot 的行为或职责。
- **自主动作**。眨眼间隔、目光停留、呼吸和部件摆动在限定范围内变化。行为随机序列与身份生成分开，避免不同 Bot 同步重复动作。Playground 可固定行为种子，按相同时间回放。
- **交互**。视线跟随、悬停和按压由宿主按需启用，默认关闭。用户待处理、受阻和未同步时，交互不得覆盖工作信号。
- **自然衔接**。身体、表情、次级动作、自主行为和一次性动作分层过渡。在任意一帧切换状态时，从当前姿态、速度和仍适用的运动相位接续。普通过渡目标 200–350 ms，待用户处理时 120–200 ms 内建立明确反馈。只合并短暂的普通动作，状态文字立即更新。验证 `working → replying → working` 时呼吸不中断、视线没有跳变，`replying → attention` 时收住口型并回正，`done → working` 时中断庆祝并回到工作姿态。连续收到相同状态不重启动作。父子连接点、固定底色和身份配色在整个过渡期间保持稳定。
- **Playground**。与 React 组件共用渲染引擎。支持切换样式、配色、变体与种子，随机生成和锁定部件，回放状态流程，单独查看表情、身体或部件，检查支点、连接和轨迹，暂停、慢放及逐帧检查，对比主题与尺寸，检查内置定义和组合冲突。

### Metheus 中的选择与展示

- **创建和修改**。创建时默认预览一个自动生成的头像，用户可以重新随机、选角色、改色或选用品牌头像。编辑 Bot 时也可预览、保存、取消或展开部件选择。头像由用户设置，Bot 自身没有修改头像的操作。
- **跨设备**。头像配置作为 Bot 资料由 Agent Daemon 持久化，供连接同一 daemon 的设备复用。保存造型、配色和视觉性格等选择。工作状态、临时情绪和动作进度只在展示时使用。性格只影响视觉表现。现有造型可直接优化，也可独立添加新造型。当前没有历史头像数据，无需迁移或兼容逻辑。
- **多处展示**。同一 Bot 只在左侧栏和聊天区联动工作状态，其他位置不要求同步。输出期间的临时头像只做尺寸适配，输出结束后消失，具体交互与布局由用户另行设计。

#### 现有界面与尺寸基准

宿主可传入任意像素尺寸，以下数值用于预览，布局可调整。当前占位按 16 px 根字号换算。小尺寸适当放大眼睛、收紧留白，简化纹理、阴影和细小装饰，必要时替换局部 SVG。保留主要轮廓、配色和身份特征。

| 场景 | 现有实现 | 预览尺寸 |
| --- | --- | --- |
| 左侧栏 | [Bot 行](../../apps/metheus/src/components/AgentDesktop.tsx#L469-L472)使用[32 px 行高和 16 px 图标](../../apps/metheus/src/components/ui/sidebar.tsx#L486-L495) | 16、24 px |
| 右侧抽屉 | [当前 Bot 屏幕抽屉](../../apps/metheus/src/components/ScheduledTasks.tsx#L52-L60)宽度受父容器限制，尚无头像 | 48 px |
| 输出期间 | [当前活动提示](../../apps/metheus/src/components/AgentConversation.tsx#L162-L170)的 [Marker](../../apps/metheus/src/components/ui/marker.tsx#L43-L49) 使用 16 px 图标，未来临时头像的布局另行设计 | 16、24 px |
| 聊天顶部 | [标题栏](../../apps/metheus/src/components/AgentDesktop.tsx#L352-L358)最小高度 64 px，尚无头像 | 32 px |
| 头像选择器 | 用户检查完整造型、配色和动作细节 | 96 px |

**创建前预览的约束**。[现有创建请求](../../apps/metheus/src/lib/agentDaemon.ts#L305-L306)只提交名称，[后端入库时](../../crates/daemon-core/src/store.rs#L520-L534)才分配 ID。建议新建时先生成独立的头像种子，保存用户最终预览的配置，避免收到新 ID 时重新生成。后续可在[创建并选中 Bot 的测试](../../apps/metheus/tests/helpers/provider-onboarding.ts#L125-L133)验证预览和保存后的身份一致。

### 工作状态、情绪与一次性动作

包支持 `idle`、`queued`、`thinking`、`working`、`reading`、`writing`、`replying`、`searching`、`executing`、`waiting`、`attention`、`blocked`、`sleeping` 和 `unknown`。相近状态可复用动作。Metheus 只映射上文有事件依据的八种持续姿态，其他状态可在 Playground 预览。

工作状态决定当前任务姿态，情绪调节表情，一次性动作播放后回到当前姿态。默认从状态推导表情。待用户处理和受阻等重要信号优先，避免庆祝动作遮盖它们。

### React 使用示例

```tsx
// 仅用于讨论。名称、身份字段与事件传递方式尚未定案。
type Frame = {
  pose: AvatarState
  emotion?: AvatarEmotion
  cue?: { kind: AvatarAction, id: string }
}

<Avatar definition={cats} identity={identity} frame={frame} size={32} />
```

建议把身份和当前动作分开传递。普通更新只传新的姿态，例如 `{ pose: 'waiting' }`。若可确认完成，再传 `{ pose: 'idle', cue: { kind: 'done', id: 'batch-7' } }`。

- **应用适配层**在 Metheus 内，输入为合并好的会话、同步状态和上一批工作记录，输出为 `Frame`。包本身只管画面。同一 `pose` 更新保持相位，同一 `cue.id` 只播一次。新姿态可打断旧动作。React 卸载时解除观察器、帧订阅和事件，重复挂载时遵守相同约定。独立使用者可用任何来源的状态，省略 `cue` 即可。
- **身份与工作分开**。[当前 Bot 资料](../../apps/metheus/src/lib/generated/daemonApi.ts#L66-L72)没有头像配置。选用品牌正面头像时不随 Bot ID 改形或变色。生成式头像使用已选造型和配色，改名不换脸。
- **所有皮肤采用统一规则**。画布固定，动作只施加到角色及其部件。默认使用透明背景。Pixelbot 和 Initial Face 只有五官，单独加一层静止底色形成脸部轮廓。旋转、挤压、伸展、缩放和位移遵循各自的支点。头像上不叠加状态角标。由姿态和表情传达状态，宿主在头像外呈现文字和操作入口。主预览与缩略图使用相同的前景和底色规则，禁止直接变换整张图片。
- **Metheus 接入位置**。[侧栏](../../apps/metheus/src/components/AgentDesktop.tsx#L447-L474)当前显示对话图标或凭据告警，[按钮样式](../../apps/metheus/src/components/ui/sidebar.tsx#L486)限制内部 SVG 大小。接入时保留凭据优先级、可访问名称和跳转目标。未订阅的 Bot 只画静态身份，不能假定其空闲，也不为每一行打开会话流。要让全列表实时变化，需要另做轻量汇总。[现有活动标记](../../apps/metheus/src/components/AgentConversation.tsx#L145-L172)在待用户时会隐藏，不能作为唯一的 `attention` 提示位置。
- **离线和主题**。[桌面 CSP](../../apps/metheus/src-tauri/tauri.conf.json#L16)允许本地、`data:`、`blob:` 图片，限制连接来源。首选本地生成，不改变 CSP。包接收显式前景、背景和强调色。宿主处理翻译、提示和操作。已有文字时 SVG 用 `aria-hidden`，独立使用时由 `label` 提供可访问名称，避免每个片段触发读屏播报。

## 双眼正面与单眼侧面

**Bot 头像**　[附件原图](../assets/metheus-front-reference.svg)为 1024 × 1024。保留向左弯的焰尖、圆润的黑色头部、`#FF3301` 内焰和 `(404,630)`、`(620,630)` 两个半径 45 的圆眼。静止时保留整幅构图。界面内去掉白底，主体与眼睛跟随前景和底色。将头部、内焰和眼睛放在同一个变换组里，轮廓先传达动作。组内再改变双眼间距、眼高、倾角、视线和弧度，内焰沿自身底端伸缩。完成时双眼弯成笑弧，随身体一起跃起旋转。侧面与正面轮廓差异较大，首版不做两图之间的变形过渡。

原图缩至 16 px 时单眼直径只有 1.41 px，因此列表优先保留静帧与外部提示。24–32 px 可缩短位移，以一次挤压回弹表达完成。较大的聚焦头像才使用整圈旋转。样稿的四个尺寸样本均保持静止，便于检查辨识度。

### Metheus 火焰角色的动作参数

下表是[样稿](./bot-avatar-motion.html)中 `targetAt` 的目标值，时间从进入姿态算起。实际显示值由阻尼平滑，短峰值会略小并稍有延迟。右倾为正，向下为正，位移使用 1024 × 1024 画布单位。`roll` 控制旋转，`zoom` 控制等比缩放，`stretch` 单独控制纵向拉伸。用 `scaleX = zoom / √stretch`、`scaleY = zoom × stretch`，下压时身体自然变宽。`bodyTransform` 通过补偿纵向位移，让挤压时底部贴地，整体缩放和旋转围绕身体中心。可参考 [SVG 变换顺序](https://developer.mozilla.org/en-US/docs/Web/SVG/Reference/Attribute/transform)。

| 姿态 | 整体动作与节奏 |
| --- | --- |
| 待命 | 4.7 s 一次呼吸，纵向幅度 ±1.8%，主体不旋转。 |
| 排队 | 前 260 ms 压至 0.69，向左转约 6°，回弹后保持 `stretch = 0.85`、`zoom = 0.96`。 |
| 工作中 | 以右倾 7° 为中心往复 ±6°，1.45 s 内有两次挤压伸展，同时等比缩放 ±3.2%。 |
| 回复中 | 左右旋转 ±8°，横移 ±46，1.8 s 往返一次。每 450 ms 轻微拉伸一次。 |
| 等结果 | 左倾 16°，围绕该角度缓摆 ±4°，轻微上下浮动。 |
| 等你处理 | 回正，前 340 ms 放大目标短暂到 121.5%，随后保持 112%。纵向先伸展再压缩一次，停止循环。 |
| 受阻 | 520 ms 内左右摇头并横移，随后停在右倾 10°、`zoom = 0.88`、`stretch = 0.79`。 |
| 完成 | 前 220 ms 下压蓄力，180–680 ms 顺时针旋转 360°。腾空时上移最多 144 并缩至 87%，落地挤压至 0.82 后回弹。下一姿态接管时把角度归到最接近 0° 的等价角，避免反转一整圈。 |
| 未同步 | 缩小至 78%，不透明度降至 58%，不循环。 |

持续状态只在变化时切换目标。整圈旋转仅用于 Metheus 大头像的一次完成反馈，不随每个工具、文本片段或连接重试重复播放。静态模式直接显示各状态的代表姿态。

### 眼睛和嘴巴的独立动作

[样稿](./bot-avatar-motion.html)让 14 款头像共用表情时序，由各自的局部坐标和轮廓决定具体画法。`targetAt` 按时间采样视线、闭眼程度、张口程度、收圆程度和嘴角弧度。`eyeTrack` 和 `mouthTrack` 在换肤时绑定部件。Metheus 正面的双眼由 `eye` 直接绘制。表情可独立于身体运动，避免嘴巴随内焰的大小变化。

- **待命与工作**。待命时先移开视线，稍停再收回，偶尔微笑。工作时视线在几个位置间短扫。Metheus 正面保持接近待命的圆眼和眼距，配合浅笑，避免眼角向内压低产生皱眉感。持续动作中穿插一次眨眼和一次双眨，单次约 160–200 ms。等用户和受阻只在进入时短暂反应，然后保持姿态。未同步保持静止。
- **回复中**。每 1.52 s 安排四次不同幅度的开合，宽口、圆口、小开口和收尾交替，最后约 260 ms 闭口。该节奏仅表示文字回复活动，与文本分段、语音和音素无关。实际接入时，长时间无新片段应停止口型循环。
- **眼型适配**。Cats、Dogs、Moods 和 Voxel Art 的瞳孔相对眼白移动。Clay、Critters、Sprouts 的弧线眼睛可以睁成圆眼。其他款式保留各自的点状、折线或像素轮廓。闭眼程度单独控制，不改动外框。
- **口型适配**。Metheus 正面、Gaze 和 Gaze 3D 的待命静帧保持无嘴造型，表情激活时才出现口型。Pixelbot 和两款 Voxel 用像素格表现开合。Initial Face 先收起字母，再显出口型。其余角色按面部坐标绘制曲线，动作结束时恢复原有五官。品牌侧标继续保持原有单眼设计。

### 独立的侧面 Logo

保留 [MetheusLogo 原始 SVG](../../apps/metheus/src/components/MetheusLogo.tsx#L3-L10) 的 `viewBox="88 88 848 848"`、`#FF3301` 内焰、`currentColor` 主体和圆眼 `(723.5, 649.4, r=39.6)`。单眼直径仅占画宽 9.34%，16 px 时约 1.5 px，32 px 时约 3 px，因此小尺寸不靠移动眼睛传达状态。现有[引导页](../../apps/metheus/src/components/OnboardingShell.tsx#L12-L22)和[导航栏](../../apps/metheus/src/components/AgentDesktop.tsx#L447-L454)可分别选用以下模式。

| Logo 模式 | 触发与时序 | 停止条件 |
| --- | --- | --- |
| `still` | 导航栏常驻、减少动态效果。保留原图，眼色由宿主背景传入 | 无循环，无帧订阅 |
| `intro` | 首次引导约 720 ms。先左倾 14°、挤压至 82%，再右转舒展、放大约 5.5%，落定前再轻压一次。前 260 ms 睁眼，亮带沿橙色路径扫过一次 | 回到原图，重复渲染不重播 |
| `focus` | 可交互的品牌入口获得焦点或被按下时约 520 ms。整体向前转 5° 并放大 6.5%，眼睛向前移动约 0.6 个半径再回位 | 无交互的标志不绑点击，不添加无意义的焦点 |
| `connecting` | 可选应用连接提示。仅内焰透明度在 0.56–1 之间缓变，周期 2.4 s，外形不动 | 连上、失败或停止重试即复原，错误交由应用文案表达 |

品牌控制器不接收 `Frame`。多个 Bot 同时工作时，Logo 仍代表应用。颜色与尺寸做成显式选项，原有 `MetheusLogo({ className })` 可保留为静态默认包装。无需给单眼标志添加第二只眼或改变原始轮廓。

## 外部实现的取舍

| 来源 | 可以借鉴的机制 | 在 Metheus 中的取舍 |
| --- | --- | --- |
| [Grok 官方设计文章](https://grok.com/news/designing-grok-bot) | 作者从辨认身份、当前动作、信息量三个问题出发，以简化的轮廓和眼神表达 `idle / thinking / working / waiting / blocked / done`，详情按需显示。 | 借鉴小尺寸优先与身份稳定。区分“等结果”和“等你”，保留现有明确文字。六个设计词不作为 Rig 枚举。 |
| [ArvinYin1 动画解剖](https://github.com/ArvinYin1/grokbot-animation-anatomy/blob/debd41625da89b4c4fde43b3b1f0add6dc113c02/README.md) · [交互编辑器](https://grokbot.yin.wiki/editor.html) | 作者把程序化 SVG、关键帧、视线、眨眼、状态切换和弹簧拆成可独立检查的轨道。其 53 个状态是作者分析的特定版本。 | 学习分轨和逐帧验证。README 标有 MIT，也明确说明提取的设计和数据属于原权利人、仅供研究。自行绘制路径与动作，不引入播放器移植、提取数据或角色素材。 |
| [Aora Bot](https://github.com/sam70361/aora-bot/blob/0e11900d463180e4d54b319b6b819713fbf43739/README.md) · [姿态表](https://github.com/sam70361/aora-bot/blob/0e11900d463180e4d54b319b6b819713fbf43739/packages/engine/src/motion/states.ts) · [多会话仲裁](https://github.com/sam70361/aora-bot/blob/0e11900d463180e4d54b319b6b819713fbf43739/packages/engine/src/agent/arbiter.ts) | 独立引擎、Web Component、React 分层。区分持续条件与一次事件，提供 `working / writing / waiting / alerting` 等可选姿态。 | 需要现成角色时优先试作可选适配器。复用姿态，保留自己的工作优先级。当前主线声明代码和角色按 [MIT](https://github.com/sam70361/aora-bot/blob/0e11900d463180e4d54b319b6b819713fbf43739/LICENSE) 分发，保留声明，旧 Emotion Ball 分支和商标另看规则。 |
| [Open Bot Avatar](https://github.com/DominikScholz/open-bot-avatar/blob/e10afe49d46da8ffcc6545f5d6e8ba1de4ea8c5d/README.md) · [几何契约](https://github.com/DominikScholz/open-bot-avatar/blob/e10afe49d46da8ffcc6545f5d6e8ba1de4ea8c5d/docs/avatar-contract.md) | MIT。定义只存单色路径和眼对，默认 Canvas，支持静态 SVG、系统减弱动效和六种稳定状态，自定义姿态接口仍标为实验性。 | 适合探索统一的立体角色系列。现有 Logo 的双色与单眼无法由默认契约直接表达。额外材质需要 WebGL2，建议先验证小尺寸平面效果。 |
| [Jeremy Perret 的 bloub 测量笔记](https://github.com/jeremy-prt/bloub/blob/b4bb3c1b5f93c7b87a2e8d620f667c4093d97749/docs/measurements.md) · [iduu 的 Web Component](https://github.com/iduu/grokbot-animation/blob/6c27d9640c37e02e1eab0c4f7d98fa01196c66b8/README.md) · [SkyWT 的独立分析](https://skywt.cn/blog/grok-bot-avatar-animation-analysis) | 分别展示逐帧测量、`setState` 与重播控制、小尺寸动作分组。这些结果分别对应各作者研究的样本。 | 用同一时间点截图比较自己的动作，区分小尺寸与完整版本。只参考作者的方法和观察。iduu 明示第三方参考素材未获开源授权。 |

## DiceBear 动态头像

**结论**　这 13 款均可在本地生成带 CSS 循环动画的 SVG，用 `<img>` 播放。DiceBear 负责生成图像，应用负责把 Bot 状态映射到动作。`Avatar` 在构造时完成渲染，公开接口提供 SVG、数据 URI 和已解析的选项，没有播放到指定帧、触发单次动作或切换业务状态的控制器。[官方动画目录](https://www.dicebear.com/animated-avatars/) · [Avatar 实现](https://github.com/dicebear/dicebear/blob/v11.2.0/src/js/core/src/Avatar.ts#L15-L65)

### 13 款样式与动作

按[官方动画目录](https://www.dicebear.com/animated-avatars/)和 [11.2.0 样式包导出表](https://github.com/dicebear/styles/blob/v11.2.0/package.json)核对。原清单的 `modes` 暂按 [Moods](https://www.dicebear.com/styles/moods/) 处理，包内标识是 `moods`。下表名称链接到官方预览，标识链接到对应版本的 JSON 定义。动作名用于拼接选项，例如 `tilt` → `tiltAnimation`。

| 官方名称 | 样式标识 | 可独立开关的动作 |
| --- | --- | --- |
| [Cats](https://www.dicebear.com/styles/cats/) | [`cats`](https://github.com/dicebear/styles/blob/v11.2.0/src/cats.json) | `tilt`、`wag` |
| [Clay](https://www.dicebear.com/styles/clay/) | [`clay`](https://github.com/dicebear/styles/blob/v11.2.0/src/clay.json) | `jiggle`、`peek`、`squash` |
| [Critters](https://www.dicebear.com/styles/critters/) | [`critters`](https://github.com/dicebear/styles/blob/v11.2.0/src/critters.json) | `blink`、`bob`、`sway` |
| [Dogs](https://www.dicebear.com/styles/dogs/) | [`dogs`](https://github.com/dicebear/styles/blob/v11.2.0/src/dogs.json) | `tilt`、`wag` |
| [Gaze](https://www.dicebear.com/styles/gaze/) | [`gaze`](https://github.com/dicebear/styles/blob/v11.2.0/src/gaze.json) | `blink`、`hop`、`look` |
| [Gaze 3D](https://www.dicebear.com/styles/gaze-3d/) | [`gaze-3d`](https://github.com/dicebear/styles/blob/v11.2.0/src/gaze-3d.json) | `blink`、`hop`、`hover`、`look`、`turn` |
| [Initial Face](https://www.dicebear.com/styles/initial-face/) | [`initial-face`](https://github.com/dicebear/styles/blob/v11.2.0/src/initial-face.json) | `blink` |
| [Moods](https://www.dicebear.com/styles/moods/) | [`moods`](https://github.com/dicebear/styles/blob/v11.2.0/src/moods.json) | `blink` |
| [Pixelbot](https://www.dicebear.com/styles/pixelbot/) | [`pixelbot`](https://github.com/dicebear/styles/blob/v11.2.0/src/pixelbot.json) | `blink`、`smile` |
| [Sprouts](https://www.dicebear.com/styles/sprouts/) | [`sprouts`](https://github.com/dicebear/styles/blob/v11.2.0/src/sprouts.json) | `blink`、`sway` |
| [Thumbs](https://www.dicebear.com/styles/thumbs/) | [`thumbs`](https://github.com/dicebear/styles/blob/v11.2.0/src/thumbs.json) | `blink`、`glance`、`sway` |
| [Voxel Art](https://www.dicebear.com/styles/voxel-art/) | [`voxel-art`](https://github.com/dicebear/styles/blob/v11.2.0/src/voxel-art.json) | `blink`、`stretch` |
| [Voxel Bot](https://www.dicebear.com/styles/voxel-bot/) | [`voxel-bot`](https://github.com/dicebear/styles/blob/v11.2.0/src/voxel-bot.json) | `blink`、`lift`、`stretch` |

### 运行方式与限制

- `animation` 默认 `false`。单项开关优先于总开关，可仅设 `blinkAnimation: true`。`animationSpeed` 为 0.1–10 倍，`animationDelay` 为 −3600 至 3600 秒，两者均可给定数值或按种子取值的区间，也可用 `blinkAnimationSpeed`、`blinkAnimationDelay` 单独覆盖。[选项说明](https://www.dicebear.com/customize/options/) · [开关解析](https://github.com/dicebear/dicebear/blob/v11.2.0/src/js/core/src/Resolver.ts#L71-L109)
- SVG 自带样式，无需播放脚本。`animationRespectReducedMotion` 默认 `true`，仅在 `prefers-reduced-motion: no-preference` 时应用动画。PNG 等栅格格式只输出静止画面。[渲染实现](https://github.com/dicebear/dicebear/blob/v11.2.0/src/js/core/src/Renderer.ts#L984-L1004) · [输出格式](https://www.dicebear.com/integrations/http-api/#animations)
- JavaScript 可复用 `Style`，用 `Avatar.toString()` 保存 SVG 文件，或将 `toDataUri()` 赋给 `<img src>`。图片的可访问名称用 `alt`。同页内联多个 SVG 时，可设 `idRandomization: true` 避免 ID、动画类名和关键帧名称冲突。[官方 JavaScript 接入文档](https://www.dicebear.com/integrations/javascript/)
- **发布包实测**　使用 [@dicebear/core 11.2.0](https://www.npmjs.com/package/@dicebear/core/v/11.2.0) 和 [@dicebear/styles 11.2.0](https://www.npmjs.com/package/@dicebear/styles/v/11.2.0)，固定 `seed: 'Mia'`，13 款默认输出均无 `@keyframes`，开启总开关后均有关键帧和减少动态效果的媒体查询。另对 `'Mia'` 和字符串 `'0'` 至 `'29'` 逐个单开表中动作，统计带 `@keyframes` 的输出。[Clay 的 `jiggle`、`peek`](https://github.com/dicebear/styles/blob/v11.2.0/src/clay.json) 分别是 23/31、27/31，[Critters 的 `sway`](https://github.com/dicebear/styles/blob/v11.2.0/src/critters.json) 是 28/31，其余开关均为 31/31。样本仅用于确认动作可能缺失。例如 [Clay](https://github.com/dicebear/styles/blob/v11.2.0/src/clay.json) 的 `'Mia'` 选中 `gumdrop` 身体和 `happy` 眼睛，单开 `jiggle` 或 `peek` 均无关键帧。[Critters](https://github.com/dicebear/styles/blob/v11.2.0/src/critters.json) 的 `'0'` 单开 `sway` 也无关键帧。检查对象为生成的 SVG，未实测目标 WebView 的播放效果。

### 离线分发与署名

- **作品**　这 13 款均由 DiceBear 创作，逐款标为 CC0 1.0。可复制、修改、随应用离线分发和商用，无强制署名要求。CC0 不授予商标权，也不得暗示作者背书。其他样式需单独核对。[版本许可清单](https://github.com/dicebear/styles/blob/v11.2.0/LICENSE.md) · [官方许可分类](https://www.dicebear.com/licenses/) · [CC0 中文说明](https://creativecommons.org/publicdomain/zero/1.0/deed.zh-hans)
- **软件**　若随应用分发核心库或其重要部分，须保留 MIT 版权及许可声明。只分发这 13 款预生成的头像时，作品按上述 CC0 条款处理。[核心库 MIT 原文](https://github.com/dicebear/dicebear/blob/v11.2.0/src/js/core/LICENSE) · [软件与作品的许可范围](https://www.dicebear.com/licenses/#software)
- **托管服务**　官方公共 HTTP API 免费范围限非商业使用，且有请求限制。官方建议商业使用者自托管或使用本地库。[HTTP API 使用条款](https://www.dicebear.com/integrations/http-api/#fair-use-rate-limits)

### 所有头像共用的前景和部件规范

[离线样稿](./bot-avatar-motion.html)采用上表各款 11.2.0 的 `Mia` 静态输出。移除铺底的矩形、场景、画布裁切和装饰层，保留角色本身的色块、五官、局部阴影与遮罩。展开部件引用，用 `data-part` 标出可动部件，`data-pivot` 记录局部支点。同一外观每次挂载时为遮罩与裁切引用添加独立前缀。外框只负责固定构图，状态变化由 `paintParts` 更新局部变换，不重建图片，不同时播放另一套 CSS 循环。

| 角色 | 去底和构图处理 | 动作支点 |
| --- | --- | --- |
| Metheus 正面 | 仅保留角色，正面参考图中的白色底板不参与渲染 | 主体压缩回弹，眼睛随视线变化，内焰单独伸缩。品牌侧面单独调度 |
| Cats、Dogs | 去掉 `scene` 和 `toy`，保留爪子、胡须、毛色及花纹 | 胸部轻微呼吸，头部以颈部为轴，尾巴绕尾根摆动。Dogs 另有耳朵动作 |
| Sprouts | 移除紫色底板，保留完整盆底、植株及其局部阴影 | 花盆绕盆底倾斜、挤压，五官跟着盆身。按变换后的盆沿重算茎根位置，枝叶独立摆动 |
| Clay、Critters、Moods | 移除底色和画布裁切，保留角色轮廓 | 身体从底部伸缩，眼、嘴独立，Critters 的耳朵有额外摆幅 |
| Gaze、Gaze 3D | 保留球体、侧面及眼部明暗层 | 球体围绕中心转动，眼睛在局部坐标内移动和眨眼 |
| Initial Face | 浅黄绿色圆底 `#e2f299` 搭配深色五官 `#28321b`，深浅主题共用 | 圆底固定，眼神和字母口型独立变化 |
| Pixelbot | 深青色圆角方底 `#152f38` 搭配薄荷绿像素，省去全幅网格 | 方底固定，眼睛和嘴巴各自绕中央支点运动 |
| Thumbs | 去掉底色，将原先依赖画布裁切的下沿收圆 | 躯干以底端为轴，脸部相对躯干倾斜 |
| Voxel Art、Voxel Bot | 去掉底色和地面投影，保留立体明暗 | 脚部固定，上身轻压，头部从颈部转动，五官单独响应 |

所有外观复用同一组状态时序。`lean` 限制有连接关系的部件转角，`sway` 控制尾巴、耳朵、植株等的附加摆动。完成时花盆和动物用蓄力、弹起和回落回应，避免绕颈部翻转一整圈。无论外观如何，用户操作入口和文字提示都要保留。

**适用范围**　当前固定模板覆盖上述 13 款的 `Mia` 外观。若开放任意种子，应按样式、版本和具体部件变体确认依附关系与支点。禁止用统一的颜色阈值或删除所有矩形的方式去底，以免损坏角色。未知变体先回退到已验证的透明静帧。

## 动效连续性与验证建议

**本次检查**　原始样本共 26 份 DiceBear SVG，检查过静态和动态版本的关键帧及授权元数据。现有样稿保存 13 款角色前景，额外为两款纯五官头像绘制固定底色。按完整动作、只看表情、只看形体三种模式，遍历 14 款外观和 9 个姿态／动作的 378 种组合。核对眼睛和嘴巴的图层、重复挂载的 ID、遮罩引用和静帧复现，每组另取六个时刻检查变换数值。逐款比较眨眼与注视、宽口与圆口，并在两秒内采样 60 次回复口型。对 378 份静帧 SVG 在内存中重新解析，确认没有整图嵌入，只有 Pixelbot 和 Initial Face 保留指定底色，局部引用均可解析。按 60 Hz 和 120 Hz 的模拟时钟检查压缩、腾空、转满一圈后回正、旋转中途切换与连续快速打断。另检查手动切换打断演示、完成转入待用户、Logo 独立切换和静态开关。模拟时钟仅验证轨迹，不代表实际帧率。样稿分别调度头像和品牌帧，便于单独试播。生产包可统一调度。以下为后续验证目标。

- **时间与打断**。用一个共享的 [`requestAnimationFrame` 时钟](https://developer.mozilla.org/en-US/docs/Web/API/Window/requestAnimationFrame)，按时间戳采样，避免高刷屏变快。各自的 SVG 按角色部件分组，提示层由宿主独立呈现。姿态过渡从当前值和速度继续，用临界阻尼收敛，起始可取角频率 27 s⁻¹，约 180 ms 走完 95%。新状态直接改目标，不排队播放旧片段。眨眼与身体动作分别控制。减少重复写属性，不把逐帧值传回 React。
- **避免闪烁**。试用 120 ms 的排队/忙碌进入延迟，工作中的短暂阶段变化合并在 100 ms 内。工作事实和文字即时更新。待用户、阻塞、切换身份及断线立即打断。隐藏窗口、屏幕外和静帧停止订阅。恢复时按最新状态重建，丢弃过期的一次动作。[MDN](https://developer.mozilla.org/en-US/docs/Web/API/Window/requestAnimationFrame)说明后台页的回调可能暂停，不能用累计帧数判断工作耗时。
- **无障碍**。默认跟随 [`prefers-reduced-motion`](https://www.w3.org/WAI/WCAG22/Techniques/css/C39)，同时提供全局关闭动效的开关。对与正文并列、自动持续超过五秒的非必要运动提供暂停、停止或隐藏机制，见 [WCAG 2.2.2](https://www.w3.org/WAI/WCAG22/Understanding/pause-stop-hide.html)。关闭后保留不同静态姿态和状态文字。不要仅靠色相、速度或悬停传达是否要操作。

| 后续验证 | 可观察的通过条件 |
| --- | --- |
| 状态回放 | 用[现有会话测试](../../apps/metheus/tests/conversation-sync.test.ts#L816-L928)、[审批测试](../../apps/metheus/tests/conversation-approvals.test.ts#L41-L74)及[中途提交测试](../../apps/agent-daemon/tests/conversation/activity_status.rs#L102-L225)构造输入。旧片段、新回复、委派、取消、重试、断线重连都不误播完成。两项审批只解决一项时仍然等用户。 |
| 动画与身份 | 固定种子与时钟，保存 0、80、180、460、720 ms 的姿态。每 80 ms 连续切换，位置与速度连续且最后状态正确。改名、切页、修改动效偏好不会换脸。Bot 待命静帧与品牌静帧分别叠加原 SVG，浅色、深色下的轮廓、橙色和眼位均重合。 |
| 可读性 | 在浅色、深色和灰度下比较 16、24、32、96 px。关闭动画并隐藏辅助描述后，请观察者判断“还在工作、等结果、轮到我、受阻”。记录混淆项，再调整姿态与表情。 |
| 性能与独立性 | 在实际桌面 WebView 记录 1 个活跃头像、20 个可见列表项、100 个离屏项的帧时与 CPU。以 60 Hz 的 16.7 ms 帧预算为基准，首轮目标是头像更新 p95 低于 2 ms，离屏和全部静止时无持续帧回调。在空白 React 应用中离线加载、卸载再挂载，验证无外网、无残留订阅，默认入口不拉入未选用的角色或品牌资源。 |

**先验证的选择**　先让同一套会话样本驱动双眼正面头像和仅能眨眼的皮肤，再单独验证品牌亮相。两者都能清楚区分“等结果”和“需要你”后，再扩充外观。只有在用户确实需要区分模型和工具阶段时才增加 daemon 信号。

## Grok Bot 补充资料与验证场景

- **官方产品设计**　[Grok 设计团队](https://grok.com/news/designing-grok-bot)发现，用户追问执行细节，主要想确认工作仍在推进、方向正确。产品用动作表示活跃，悬停时展示当前操作。建议在 Metheus 侧栏同时测试悬停和键盘聚焦。若只知道本轮仍在进行，就显示“处理中”，需要审批时始终显示操作入口。
- **官方原型实践**　[John Bai 的设计手记](https://grok.com/guides/bot/designing-grok-bot-with-grok-bot)介绍了如何用产品实际使用的动画规格调试宣传片，边回放边调整视线停留、弹簧和位移。建议让调参页直接加载头像包，用同一段状态回放比较两组参数。品牌亮相单独回放，检查连续切换会话时是否误播。
- **独立复现**　[nasawz 的 Flutter 控件](https://github.com/nasawz/GrokBot/blob/bb7b634b029a6c99121cb74954020ddfc8c07acf/README.md#L109-L119)把持久状态交给组件属性，短动作交给控制器。[重置逻辑](https://github.com/nasawz/GrokBot/blob/bb7b634b029a6c99121cb74954020ddfc8c07acf/lib/src/grokbot.dart#L316-L332)取消眨眼和旋转，恢复指定表情或当前状态的首选表情。可借鉴这一分工，测试眨眼中收到审批请求时，打断后仍显示“需要你”。仅参考控制方式，图形和动作数据自行制作。
