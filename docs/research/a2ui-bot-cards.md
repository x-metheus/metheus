# Metheus Bot Cards 与 A2UI 1.0

**结论**　Bot Cards 使用 A2UI 1.0 消息和 Metheus 自定义目录。官方允许完全替换 Basic Catalog。Metheus 预设了 18 个组件，由 Bot 按需组合。现有客户端能加载这套目录，但本地目录文件无法直接通过官方 v1.0 Schema 校验。

本文的源码和实验基线为 Metheus `4bba8139`。后续实现目标见 [ADR 0032](../agents/adr/0032-native-questions-and-a2ui-bot-cards.md)。

## 版本与目录选择

- [前端依赖](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/apps/metheus/package.json#L18-L19)把 `@a2ui/react` 和 `@a2ui/web_core` 固定在 `0.17.0`。[渲染器](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/apps/metheus/src/components/BotCard.tsx#L2-L5)使用 `/v1_0` 的消息校验器。[官方版本表](https://a2ui.org/specification/versions.json)将 `1.0` 列为当前协议。[本地目录](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/daemon-core/src/cards/bot-card-v1.json#L1-L4)的 `protocolVersion: "1.0"` 决定消息版本，`catalogVersion: 1` 供[本地兼容性检查](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/apps/metheus/src/lib/botCardGraph.ts#L100-L102)使用。
- [官方目录指南](https://a2ui.org/concepts/catalogs/#the-basic-catalog)允许沿用、换肤、组合或替换 [Basic Catalog](https://github.com/a2ui-project/a2ui/blob/fa271470695c5b585f2e396ed78c5b9f172a5905/catalogs/basic/v1/catalog.json)。Metheus 的 `https://metheus.app/bot-card/v1` 是目录标识符，无需联网解析。按名称比较，18 个组件中有 15 个与 Basic Catalog 同名，本地增加了 `Badge`、`Metric`、`Table`，未提供 `Video`、`AudioPlayer`、`Modal`。[前端注册了 13 个基础函数](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/apps/metheus/src/components/BotCard.tsx#L184-L264)。另有 `openUrl`，仅作为[按钮动作](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/daemon-core/src/cards/bot-card-v1.json#L37-L50)由[客户端点击处理程序](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/apps/metheus/src/components/BotCard.tsx#L112-L125)执行。
- [协议要求](https://a2ui.org/specification/v1.0-a2ui/#mixable-catalogs-and-component-resolution-logic)组件 `@catalogId` 或函数 `catalogId` 优先，其次使用 `createSurface.catalogId`。两者都缺失时解析失败，即使渲染器只声明了一个支持的目录。混用的目录必须采用同一协议版本。

## 如果直接切换到官方 Basic Catalog

[官方允许](https://a2ui.org/concepts/catalogs/#the-basic-catalog)保留应用的视觉样式，也允许在同一界面使用多个符合规范的目录。选择只使用 Basic Catalog 会限制可用组件。遵循协议本身并不要求这种限制。

以 [Bot Card 测试数据](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/apps/agent-daemon/tests/fixtures/bot-cards.json)中 8 个没有预期错误的样例为例，按[生成端](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/agent/src/agent/bot_cards.rs#L230-L295)展开组件属性，构造三条消息并将 `catalogId` 换为官方 Basic Catalog 的 ID。用下文同一版本的 `agent_to_renderer.json`、`common_types.json` 和官方目录进行 Draft 2020-12 校验，开启日期和时间格式检查。6 个样例通过。`display summary` 用到 `Metric` 和 `Badge`，`comparison tabs` 用到 `Table`，这两例的 `updateComponents` 均未通过。这个结果只描述样例的消息结构，不代表生产使用比例、渲染效果或交互兼容性。

若只使用 Basic Catalog，需重新组合这两类布局。若保留三个组件，可以采用[多目录机制](https://a2ui.org/specification/v1.0-a2ui/#mixable-catalogs-and-component-resolution-logic)，由双方支持的扩展目录提供这些组件，并在组件上指定 `@catalogId`。只替换 ID 无法让旧数据符合新目录。根据 [ADR 0032](../agents/adr/0032-native-questions-and-a2ui-bot-cards.md)，未发布阶段直接切换格式，不提供旧数据读取或转换。

另做了一次临时验证。将 `Badge`、`Metric`、`Table` 的属性定义单独放入扩展目录，补充 `component` 判别字段、标准动态类型引用及 `$defs.anyComponent`、`$defs.anyFunction`。该目录通过官方 `catalog_definition.json` 校验。在项目锁定的 `@a2ui/web_core@0.17.0` 中，将 `basicCatalog` 与扩展目录一起传入 `MessageProcessor`，仅给这三个组件标注 `@catalogId`，8 个样例的 `processMessagesWithErrors` 均返回空错误列表。实验只覆盖 SDK 消息处理，未接入应用的 React 渲染、交互回传和历史回放。完整协议验收还应覆盖[动作回传](https://a2ui.org/specification/v1.0-a2ui/#action)、[传输约定](https://a2ui.org/specification/v1.0-a2ui/#the-transport-contract)和[官方一致性测试](https://github.com/a2ui-project/a2ui/blob/fa271470695c5b585f2e396ed78c5b9f172a5905/conformance/README.md)。

## 普通消息与 A2UI 的分工

两条路径都由客户端渲染。[普通回复](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/apps/metheus/src/components/AgentConversation.tsx#L264-L277)使用 `AssistantMarkdown`。它已经提供[代码高亮和复制](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/apps/metheus/src/components/AssistantMarkdown.tsx#L19-L31)、[可横向滚动的表格](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/apps/metheus/src/components/AssistantMarkdown.tsx#L49-L91)及[图片和附件展示](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/apps/metheus/src/components/AssistantMarkdown.tsx#L165-L192)。Bot 也可以用 [`attach_images`](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/agent/src/agent/reply_images.rs#L31-L52) 附加工作区图片。[Bot Card 的 `Text`](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/apps/metheus/src/components/BotCard.tsx#L184-L188) 复用了同一个 Markdown 组件。因此代码高亮和复制可以由客户端统一提供，普通代码示例无需生成 A2UI。

判断是否使用卡片时，先看普通消息能否完成任务。解释一段代码、分享一张图片、列出三行静态对比数据都可以直接回复。让用户从配图结果中逐项选择、按列排序后对某行操作，或用图表查看趋势时，组件、数据和操作之间的关系有助于理解或完成任务。代码与操作也可以在同一条回复中分开呈现，例如正文给出补丁，附加卡片让用户选择下一步。

[官方目录指南](https://a2ui.org/concepts/catalogs/#the-basic-catalog)允许自定义目录。[SDK 的 `derive`](https://github.com/a2ui-project/a2ui/blob/fa271470695c5b585f2e396ed78c5b9f172a5905/typescript/core/web_core/README.md#catalog-serialization) 可以复用官方组件定义并指定独立的目录 ID。用项目锁定的 `@a2ui/web_core@0.17.0` 从 `basicCatalog` 排除 `Video`、`AudioPlayer`、`Modal`，保留其余 15 个组件。在临时实验中，`MessageProcessor` 处理包含一个 `Button` 和一个 `Text` 的选择操作时没有返回错误。此实验仅验证消息处理，没有改变产品目录或验证完整的渲染与回传。

## Bot 如何使用预设组件

[工具定义](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/agent/src/agent/bot_cards.rs#L53-L146)把 18 个组件名作为 `show_card` 的枚举提供给模型。`card_components` 可按名称查询属性 Schema、示例、共享定义和函数参数。模型提供 `components`、`data` 和 `summary`，自行决定如何组合布局。`List` 的[重复项模板](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/daemon-core/src/cards/bot-card-v1.json#L107-L116)可按数组渲染子树。工具没有要求模型从预设的整张卡片中选一种。

## 消息生命周期

[官方协议](https://github.com/a2ui-project/a2ui/blob/fa271470695c5b585f2e396ed78c5b9f172a5905/specification/v1_0/docs/a2ui_protocol.md#L174-L287)要求先有可更新的 surface。`createSurface` 可内联组件和初始数据，也可分批发送。`updateComponents` 按 ID 新增或更新扁平组件，子节点通过 ID 引用，[组件树必须有且仅有一个 `root`](https://a2ui.org/specification/v1.0-a2ui/#ui-composition-the-adjacency-list-model)。`updateDataModel` 替换指定路径的值，省略路径或使用 `/` 表示整体替换。`deleteSurface` 移除该界面及其状态。

[Metheus 生成端](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/agent/src/agent/bot_cards.rs#L280-L296)与[渲染端](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/apps/metheus/src/components/BotCard.tsx#L308-L329)约定每张卡恰好三条同一 `surfaceId` 的消息，依次为 `createSurface`（指定本地目录）、`updateComponents`、`updateDataModel`（`path: "/"`）。按钮通过[本地提交结构](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/daemon-core/src/cards/actions.rs#L21-L28)回传选择和表单值。通用协议另有 [renderer → agent 的 `action`、`error` 和函数消息](https://github.com/a2ui-project/a2ui/blob/fa271470695c5b585f2e396ed78c5b9f172a5905/specification/v1_0/json/renderer_to_agent.json)。

### 双向消息与草稿边界

[官方函数路由规则](https://github.com/a2ui-project/a2ui/blob/fa271470695c5b585f2e396ed78c5b9f172a5905/specification/v1_0/docs/a2ui_protocol.md#L1474-L1495)规定，渲染器接受的调用如果缺少本地实现，会回退到 `callAgentFunction`。Metheus 首期只开放客户端已实现的注册函数。若仍收到远程调用，Daemon 按原 `functionCallId` 返回 `agentFunctionResponse`，未知函数返回 `UNKNOWN_FUNCTION`，无效参数返回 `INVALID_FUNCTION_CALL`。这类消息不构成用户回答。

[协议的数据同步规则](https://github.com/a2ui-project/a2ui/blob/fa271470695c5b585f2e396ed78c5b9f172a5905/specification/v1_0/docs/a2ui_protocol.md#L1097-L1102)说明，开启 `sendDataModel` 会随每条消息附上整份模型。当前[客户端字段收集](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/apps/metheus/src/components/BotCard.tsx#L137-L148)和 [Daemon 校验](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/daemon-core/src/cards/forms.rs#L132-L156)都包含列表外的公共字段。独立决策组需要同时关闭全量回传、限定动作对应的字段和记录，防止事件上下文或绑定表达式带出其他草稿。

## 校验与安全边界

- **标准目录要求**　[消息 Schema](https://github.com/a2ui-project/a2ui/blob/fa271470695c5b585f2e396ed78c5b9f172a5905/specification/v1_0/json/agent_to_renderer.json#L64-L84)组合 `ComponentCommon` 和目录的 `$defs.anyComponent`，[公共类型](https://github.com/a2ui-project/a2ui/blob/fa271470695c5b585f2e396ed78c5b9f172a5905/specification/v1_0/json/common_types.json#L263)引用 `$defs.anyFunction`。[目录 Schema](https://github.com/a2ui-project/a2ui/blob/fa271470695c5b585f2e396ed78c5b9f172a5905/specification/v1_0/json/catalog_definition.json#L6-L83)要求已提供的 `$defs` 含这两项，且禁止未知顶层字段。本地 JSON 缺少这两项，另含 `catalogVersion`。本地子节点引用也采用自定义类型，而[规范要求](https://a2ui.org/specification/v1.0-a2ui/#validator-compliance-when-defining-catalogs)引用 `common_types.json` 中的 `ComponentId` 和 `ChildList`。该文件可供项目内部加载，原样交给官方 Schema 校验会失败。
- **官方建议**　[提示、生成、校验循环](https://a2ui.org/specification/v1.0-a2ui/#usage-pattern-the-prompt-generate-validate-loop)建议在提示中提供目录，生成后验证，必要时把错误反馈给模型。消息必须符合所选目录，提示方式和重试策略由应用决定。Metheus 按需提供组件示例，并将[生成错误和属性参考](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/agent/src/agent/bot_cards.rs#L200-L248)反馈给模型。可进一步提供列表、对比表和表单的完整组装示例，帮助模型选择合适的组件并正确连接 `root` 和数据。
- **安全要求与本地限制**　[规范禁止联网获取未获准的外部 `$ref`](https://github.com/a2ui-project/a2ui/blob/fa271470695c5b585f2e396ed78c5b9f172a5905/specification/v1_0/docs/a2ui_protocol.md#L586-L601)。实现[远程函数调用](https://github.com/a2ui-project/a2ui/blob/fa271470695c5b585f2e396ed78c5b9f172a5905/specification/v1_0/docs/a2ui_protocol.md#L322-L329)时必须校验注册状态、调用权限、用户手势和参数。Metheus 的三条消息不含远程调用。[生成端](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/agent/src/agent/bot_cards.rs#L207-L296)校验属性、ID、引用、绑定和表单，[组件图](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/daemon-core/src/cards/graph.rs#L8-L10)限制深度与展开规模，[前端](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/apps/metheus/src/components/BotCard.tsx#L308-L370)再次校验消息、组件和 HTTPS 图片地址。每卡 200 个组件、64 KiB 等[上限](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/crates/agent/src/agent/bot_cards.rs#L23-L26)由项目设定。

## 实测结果

在 Metheus `4bba8139` 上，使用上文链接的 A2UI `fa271470` 版本进行对照。

- **本地可用性**　按客户端的 `Catalog.fromJson` 加载方式验证，18 个组件均有前端实现，19 个属性示例全部通过各自的校验器。执行 `bun test ./tests/conversation-sync.test.ts` 通过 93 项测试，其中包含 [34 个 Bot Card 用例](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/apps/metheus/tests/conversation-sync.test.ts#L1179)。
- **目录互操作性**　使用 Python `jsonschema.Draft202012Validator` 和官方 `catalog_definition.json`，Basic Catalog 通过，本地目录未通过。除上述 `$defs` 和顶层字段外，13 个函数仅描述 `args` 内部参数，缺少[标准函数调用结构与返回类型](https://github.com/a2ui-project/a2ui/blob/fa271470695c5b585f2e396ed78c5b9f172a5905/specification/v1_0/docs/a2ui_protocol.md#L607-L643)。再将官方 `agent_to_renderer.json` 的 `catalog.json` 引用指向本地目录，最小 `Text` 卡片的 `createSurface` 与 `updateDataModel` 通过，`updateComponents` 无法解析 `#/$defs/anyComponent`。若需要通用工具支持，建议由同一份定义生成标准目录，并在 CI 中同时校验目录和样例消息。
- **无障碍**　[规范](https://a2ui.org/specification/v1.0-a2ui/#catalog-agnostic-accessibility-requirements)要求将显式 `@accessibility` 属性映射到平台并允许覆盖默认语义。当前[表单控件](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/apps/metheus/src/components/BotCardForm.tsx#L50-L69)已有标签和错误提示。实测给 `Text` 添加 `"@accessibility": {"label": "Greeting"}` 后，SDK 消息校验通过，但[客户端组件属性校验](https://github.com/x-metheus/metheus/blob/4bba8139fdf5329d73c20f21e6d746eab58dec2a/apps/metheus/src/components/BotCard.tsx#L308-L330)拒绝这个字段。建议在消息层保留这些属性并映射到对应的 ARIA 属性。
