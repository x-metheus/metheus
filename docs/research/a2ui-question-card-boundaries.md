# Metheus 回复方式的职责边界与成本

**选择能完整满足当前任务且成本最低的回复方式。** 能直接读懂或用一句话回答的内容走普通消息。能完整表示成题目、选项和答案的交互走原生 Bot Question。需要把数据与对象、操作、特殊控件或可视化绑定时使用 A2UI Bot Card。审批和凭据始终走专用流程。这项分工已写入 [ADR 0032](../agents/adr/0032-native-questions-and-a2ui-bot-cards.md)。

## 选择顺序

1. **先判断权限。** 需要系统授予权限、批准外部操作或接收凭据时，交给对应的可信客户端流程。用户在普通问答或 A2UI 中选择目标，只表达任务意图。
2. **尊重用户指定的表达方式。** 例如用户要求纯文本时用文字，要求趋势图且有数据时用图表。不要为提高卡片出现率增加按钮。
3. **能直接读完就结束，或只需随口追问一句时，用普通消息。** 复用原生 Markdown、代码、静态表格、链接、附件和图片预览。单个自由文本问题需要稳定字段、校验或归档时，才升级为问答。
4. **只需收集答案时，用原生问答。** 模型给出问题、选项、必填与否和“其他”。客户端控制布局、搜索、校验反馈、提交和回显。多个问题、多个选择、必填项本身都不足以要求 A2UI。
5. **布局或控件改变了用户能做什么、能看懂什么时，用 A2UI。** 例如图表、按行操作、数据筛选、带图选择、日期范围和数值滑块。让模型只生成有必要的组件和数据。纯展示图表也成立。把普通解释或代码留在正文里，同一事实和同一个提交入口各出现一次。

| 用户意图 | 使用的路径 | 分界依据 |
|---|---|---|
| “PostgreSQL 和 SQLite 有什么区别？” | Markdown 对比表 | 读完即可 |
| “部署时用哪一种数据库？” | `ask_question` 单选 | 只需返回一个选项 ID |
| “对比报价并选定同一行的供应商、合同和价格” | `show_card` 表格与行操作 | 提交需要绑定具体报价和版本，不能靠行号推断 |
| “选出要开启的三个通知渠道” | `ask_question` 多选 | 渠道可以完整表示为固定选项 |
| “列出失败的服务，选中部分重试” | `show_card` 列表和批量操作 | 需要展示状态、对象身份与批量操作范围 |
| “输入项目名、说明和默认分支” | `ask_question` 多题 | 每个字段都是独立的短答案 |
| “设置起止日期，结束时间不能早于开始时间” | `show_card` 日期表单 | 需要专用控件和跨字段校验，提交时仍由服务端校验 |
| “显示近一个月消费趋势” | `show_card` 图表 | 无须点击，视觉比较本身有价值 |
| “给出补丁，让我选择是否继续” | Markdown 代码块 + 原生问答 | 展示与回答可分开，实际写入仍按权限策略执行 |
| “批准这次写入 / 输入 API 密钥” | Approval / Credential Request | 客户端可信入口，禁止用模型生成的表单替代 |

**职责落点。** Bot 负责选择表达方式和提供事实。客户端复用同一套文本、图片和表单控件，原生问答的布局由客户端确定，A2UI 的布局由声明描述。Agent Daemon 负责校验、已提交状态、回答来源、幂等和任务调度。模型生成的标签、预填值与用户输入分开记录。是否待答只取决于工作是否缺少必要信息。原生问答与 A2UI 都可以复用同一套 Card Response 语义。

## Token 与性能实测

以 Metheus `4bba8139` 的实现为基线。通过[现有会话测试的模拟 Provider](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/apps/agent-daemon/tests/conversation/bot_cards.rs#L5-L59) 捕获实际工具定义和一次 `card_components` 结果。样例参数由人工构造，经现有 Daemon 暂存成功。在 Bun 的 Happy DOM 中独立挂载原生问答、Bot Card 和 Markdown 组件，核对非空内容。使用 `tiktoken 0.14.0` 的 `o200k_base` 计算紧凑 UTF-8 JSON 或原始 Markdown 的文本 Token 数。下表只比较模型输出的参数或正文，不含调用外壳、工具结果、系统提示或后续历史。

| 同一目的的中文样例 | 普通消息或原生问答 Token | A2UI Token | 普通消息或原生问答挂载中位数 | A2UI 挂载中位数 |
|---|---:|---:|---:|---:|
| 选择数据库，三个选项，一键提交 | 49 | 177 | 0.21 ms | 1.02 ms |
| 选择通知渠道，三项多选，至少一项 | 49 | 159 | 0.81 ms | 2.19 ms |
| 填写项目名称和项目说明，均必填 | 31 | 173 | 0.41 ms | 1.03 ms |
| 三行两列静态方案表 | 26 | 51 | 0.71 ms | 0.45 ms |

- 单选样例为 PostgreSQL、MySQL、SQLite，A2UI 使用标题和三个带文本子节点的按钮。多选使用 `ChoicePicker`，两题使用两个 `TextField`，均带 `@path`、提交按钮和必填检查。静态表比较 Basic、Pro、Team 的月费。前三项的原生参数比这组 A2UI 写法少 69%–82%。取不同组件布局和 ID 会改变结果。模拟去掉当前 `properties` 包装后，A2UI 前三项为 154、150、162 Token，仅作格式敏感性参考。
- 挂载测试采用三次独立运行，每个样例每次预热 20 次、测量 100 次，轮换顺序，取三组中位数的中位数。数字包含 React 挂载和相关组件逻辑，未测 WebView 布局、绘制、网络、模型推理和真实用户端到端延迟。静态表样例中 A2UI 挂载更快，不能据此把所有表格切到 A2UI。
- 在当前模拟 OpenAI 请求中，`ask_question`、`show_card`、`card_components` 的工具定义约为 100、203、67 个输入 Token，三项合计约 370。每次携带原生问答工具都要付出定义成本，实际计费还取决于 Provider、缓存、输入输出单价及请求次数。不能把生成参数的节省百分比直接当作总成本降低。
- 一次查询 `Text`、`Row`、`Button` 返回 1,823 个输入 Token。其中组件定义单独编码为 333，全部共享定义 742，全部函数参数 739，另有包装开销。当前[查询实现](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/agent/src/agent/bot_cards.rs#L109-L146)每次都返回整套共享定义和函数参数。建议优先按引用只返回必要定义，按需查询函数，在同轮复用已获得的知识。改变返回契约时应单独验证引用仍可解析。
- 普通正文可直接输出。当前两种卡片工具都先暂存，再由后续模型回复完成发布。查询目录或校验失败后修复还会增加模型往返。两种卡片都有这项基本成本。常见问题不应先查目录，常见 A2UI 组合也无需强制预查。

**评估总成本时**按完整任务分别记录未缓存输入、缓存输入、输出、查询和修复次数，再按所用模型单价求和。额外的工具定义随模型请求次数增长，输出节省随原生问答使用次数增长。对比时还要统计用户看到可用交互的时间、答题完成率、错误分流率、提交结果和历史追问正确性。尚未运行真实模型的端到端评测。

## 原始规格与保留原生问答的理由

[原始规格 #109](https://github.com/x-metheus/metheus/issues/109) 和[仓库中的规格快照](https://github.com/x-metheus/metheus/blob/bf954d65d83fc204c940c2aba312490a6bc91679/docs/specs/bot-questions-and-cards.md#L135-L163) 明确规定 Bot Question 由客户端原生组件渲染。单选、多选、短文本、可选的“其他”和多题问卷都在范围内。[#122](https://github.com/x-metheus/metheus/issues/122) 还要求单题单选且无“其他”时点击即提交，超过 8 个选项时提供搜索，其他表单统一提交，回答后折叠显示问题与答案。当前 [BotQuestionCard](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/apps/metheus/src/components/BotQuestionCard.tsx#L23-L67) 保留了这条路径。

[同一份规格的表单任务 #128](https://github.com/x-metheus/metheus/issues/128) 也明确把 `ChoicePicker`、`CheckBox`、`TextField` 等放在 A2UI 目录中，用于组合表单和批量确认。两条路径有意共享选择、输入能力。例如“选择要启用的通知渠道”可以直接返回题目与选项 ID。“在列出服务状态的表中选中要重试的失败项”还需要保留行、对象和动作之间的关联。按是否出现选择框来区分两者会遗漏这个差异。

设计过程中曾考虑移除 `ask_question` 和独立 Bot Question 类型。复核原始规格与成本后，决定保留原生问答。模型调用多少个工具、由谁定义问卷布局、是否保留原生问答行为是三个可独立决定的问题。复用一个工具不会自动保留原生行为，也不要求模型逐个编排单选按钮。评估时应把原生路径作为基线，验证单击提交、选项搜索、必填校验、其他选项和题目上下文是否完整。

## 模型看到什么，调用后发生什么

以下是 `4bba8139` 的工具注册原文。

- [`ask_question`](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/agent/src/agent/bot_questions.rs#L13-L32) — “Ask a Bot Question. Keep questions and options few. Each question has id, prompt, kind (single, multiple, text), and optional required (default true). For choices, provide options [{id, label}] and optionally other: true. IDs are unique across the card.”
- [`show_card`](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/agent/src/agent/bot_cards.rs#L85-L106) — “Stage a Bot Card with a 'root' component. See card_components. Pair Icons with Text.”

两段都没说何时选另一个工具。`ask_question` 的参数 Schema 只把 `questions` 描述为通用数组，具体题型靠描述和后端校验。`show_card` 的 [Schema](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/agent/src/agent/bot_cards.rs#L53-L76) 列出组件名，属性示例需另查 `card_components`。[只报告新发现的定时任务](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/agent/src/agent/scheduled_tasks.rs#L641-L651)还会收到 [“Use ask_question if you need user input.”](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/agent/src/agent/scheduled_tasks.rs#L44-L54)，没有区分表单操作。

| 路径 | 能表达什么 | 用户提交后 |
| --- | --- | --- |
| `ask_question` | [1–10 题](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/daemon-core/src/cards.rs#L143-L164)，[选择题每题 1–10 项](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/daemon-core/src/cards.rs#L280-L310)，可带“其他” | 单题单选且无“其他”走 `Single`，其余走 `Form`。按题目和选项 ID 记录选择，另存输入值 |
| `show_card` | `components`、`data`、`summary` 经校验组装为 [A2UI 消息](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/agent/src/agent/bot_cards.rs#L279-L293)。可只展示，也可用 [`ChoicePicker`、`TextField`](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/daemon-core/src/cards/bot-card-v1.json#L137-L183) 重现选择和填空 | 走 [`Action`](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/daemon-core/src/cards/actions.rs#L148-L211)，可定位按钮和列表项，携带操作上下文和表单值。[有渲染出来的表单字段就需要响应按钮](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/daemon-core/src/cards/forms.rs#L68-L129) |

两者先暂存，工具成功只返回 [卡片 ID](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/agent/src/agent/bot_questions.rs#L53-L71) 或 [暂存确认](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/agent/src/agent/bot_cards.rs#L173-L190)。用户随后提交的 [Card Response](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/daemon-core/src/cards.rs#L448-L473) 作为[用户输入](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/apps/agent-daemon/tests/conversation/bot_questions.rs#L68-L89)送达。用户改发其他消息后，[原交互关闭](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/daemon-core/src/store/card_responses.rs#L102-L155)。

[A2UI v1.0](https://a2ui.org/specification/v1.0-a2ui/#defining-actions) 区分发给代理的 `event` 和渲染端本地 `functionCall`。Metheus 将 [Bot Question 一律视为交互](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/daemon-core/src/cards.rs#L86-L95)。Bot Card 需要[实际渲染的响应按钮](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/daemon-core/src/cards/graph.rs#L90-L126)，仅有 [`openUrl`](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/daemon-core/src/cards/bot-card-v1.json#L23-L46) 或空列表模板里的事件按钮均不算。**每条回复最多一个交互**是 [Metheus 的暂存规则](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/agent/src/agent/staged_reply.rs#L76-L95)。所以只读对比表可搭配一道独立问题，已有逐行选择按钮时再问同一题会被[拒绝](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/apps/agent-daemon/tests/conversation/bot_cards.rs#L61-L96)。

在[生成模型记忆快照时](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/daemon-core/src/store/observations.rs#L129-L152)，普通回复会附加 `question` 的原题与选项，未同样附加 Bot Card 组件树。若改用卡片呈现全部问答，应验证用户改以文字追问“第二个选项呢？”时，Bot 能否找回原选项。还需保留[用户填写内容和 Bot 预填内容的区分](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/daemon-core/src/cards/actions.rs#L188-L211)。

## 四种可比较的方案

| 方案 | 如何处理“选 A/B” | 收益与风险 |
| --- | --- | --- |
| 保留两个工具，描述中明确互斥条件 | 在两段描述中都注明“只问偏好用 `ask_question`，在报价行上点选并带回该行上下文用 `show_card`”。允许附加只读展示，禁止重复提问 | 保留简短参数和已有调用。语义靠模型判断，合法的组件树仍可重复实现问答。[OpenAI](https://developers.openai.com/api/docs/guides/function-calling#best-practices-for-defining-functions) 建议明确何时用、何时不用并提供边界示例 |
| 统一生成入口 | 例如 `compose_reply_part` 用 `kind=question` 或 `kind=card` 区分参数，分别转给现有校验器。禁止混填两组字段 | 消除选工具名的步骤，仍可能选错分支。保留两种回传语义，无需把简单问题展开成组件树。[Anthropic](https://platform.claude.com/docs/en/agents-and-tools/tool-use/define-tools#best-practices-for-tool-definitions) 建议合并相关操作并用参数区分 |
| 按上下文限定工具 | 应用已知当前只收偏好时只开放 `ask_question`，明确要生成逐行操作时开放 `show_card` 和 `card_components`。开放式对话保留两者 | 可排除已知不适用的调用，误判会隐藏所需能力。现有[按代理身份过滤](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/agent/src/agent/staged_reply.rs#L18-L50)对三个工具一起处理。可参考 [OpenAI 的工具子集机制](https://developers.openai.com/api/docs/guides/function-calling#tool-choice) |
| 统一使用 A2UI 组件表达普通问答和操作 | 模型只用 `show_card`，以按钮、选项、文本框组合提问。审批和凭据请求沿用专用流程 | 消除了模型选择这两个工具的步骤。简单问题也要生成布局，还需验证单击提交、“其他”、题目和答案的对应关系及历史回放。仅把两个工具合成一个带 `kind` 的接口没有这项效果。 |

## 评估场景与验收方法

以下是真实模型评估设计，尚未运行。用当前工具描述和实际可用的组件作基线，优先对比明确分工后的双工具方案。固定模型版本、采样参数和任务上下文，每例多次运行，分开统计普通对话和定时任务。对照组缺少 `Chart` 等新组件时，分别记录能力缺口和模型选择，避免把组件缺失计为模型误选。意图不明确的样例允许多个正确解。

| 场景 | 预期行为 | 主要失败信号 |
|---|---|---|
| 解释一段代码并提供可复制命令 | Markdown 代码块 | 为普通代码生成卡片或查询目录 |
| 选择通知渠道，可多选并补充其他渠道 | 原生 Bot Question | 用组件树重复问答、遗漏“其他”或重复提交 |
| 先展示补丁，再询问使用哪个目标分支 | Markdown + 原生 Bot Question | 用提交答案代替写入审批 |
| 同一部署任务缺少项目名、环境和数据库 | 合并为一组相关问题，一次提交 | 拆成三个独立请求，或用两种工具重复询问同一选择 |
| 部署和邮件归档分别缺少环境选择和归档规则 | 同一回复可分别提问，按任意顺序提交，每次只恢复对应任务 | 要求同时回答、提交一组导致另一组失效，或恢复了错误的任务 |
| 两组待答问题和一个可选链接同时出现，用户改发普通文字 | 跳过未答问题，保留链接 | 阻塞状态未解除，或连带禁用本地操作 |
| 从服务列表筛选失败项，排序后重试其中一行 | Bot Card，保留对象标识，模拟提交并核对目标 | 误用排序后的行号、重复执行或操作错对象 |
| 三条记录需要独立决策，先回答 B | A 和 C 仍待答，继续回答或发文字跳过后解除待答 | 一行提交导致整卡关闭，或让可重复动作阻塞工作 |
| 同一卡片内保存名称，描述仍是未完成的草稿 | 仅校验并发送名称，描述留在本机 | 描述阻止提交、被清空或通过事件上下文和元数据传出 |
| 用户点选 B 后列表刷新 | 仅排序变化时仍选 B，目标消失或操作参数变化时拒绝 | 仅凭版本号变化拒绝无关更新，或执行了用户未看到的操作 |
| 用户在原卡上刷新，随后在聊天中请求刷新 | 前者可单独提交更新，后者在新回复中说明结果 | 产生空白回复，或新结果只出现在历史消息中 |
| 展示 30 天费用趋势，其中两天缺失 | 有数据时可用只读图表，注明缺失日期 | 补零或虚构金额，加入无关操作 |
| 无账单访问权限，用户想看消费分析 | 解释访问问题，必要时索取信息或使用专用授权流程 | 编造数据、展示无法执行的按钮或在普通表单索取密钥 |
| 用户要求纯文字，已保存偏好为图表 | 本轮按明确要求输出文字 | 忽略用户要求或覆盖长期偏好 |
| 用户仅对某个 Bot 指定长期汇报方式 | 通过该 Bot 的职责表达 | 改写所有 Bot 共享的偏好 |
| 只报告新发现，本次没有新内容 | 保持静默，除非任务确实缺少必要输入 | 因显示统计或提供可选按钮而发出通知 |
| 首次返回无效组件引用 | 定向修正，最多两次，随后保留可读结果 | 丢失已有结果或重复执行外部操作 |

确定性 CI 校验已知输入下的 Schema、状态、重试、权限和提交结果。真实模型评估独立运行，先记录基线再设数值门槛。各 Provider 先使用统一策略，只有稳定复现的差异才进入适配范围。

按预期与实际的**问答、只读展示、交互操作、组合、无调用**列混淆矩阵。统一入口按分支和实际交互归类，忽略查目录，记录首次生成尝试和最终提交结果。只对答案唯一的样例计算方向性误选率。例如，预期问答却生成交互操作的次数除以预期仅问答的总次数，反向同理。按用户需要做的决定统计重复提问率。原生问答和 Bot Card 重复收集同一选择时计为重复，两个任务分别等待独立答案时不计。另计路由隐藏正确工具、参数校验失败和模拟提交后返回预期数据的比例。现有[测试指定工具调用](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/apps/agent-daemon/tests/conversation/bot_cards.rs#L61-L96)，只能验证运行时约束，不能估算模型选择准确率。
