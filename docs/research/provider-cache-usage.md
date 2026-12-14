# Provider 报告的缓存用量与成本

[What do Providers actually report about prompt caching and cost?](https://github.com/x-metheus/metheus/issues/458) · 2026-12-14 核对官方文档与 Metheus `1d0f0c89`，未调用模型。以下只比较文本请求。记每次调用的完整输入为 I，缓存读取为 R，写入为 W，输出为 O。**未读缓存的输入 I−R 可能含另行定价的写入。**

## 各接口如何计数和收费

- **OpenAI**　[Responses](https://developers.openai.com/api/reference/resources/responses/methods/create/) 的 `usage.input_tokens` 是 I，`output_tokens` 是 O。`input_tokens_details` 下的 `cached_tokens` 是 R，支持并报告的 `cache_write_tokens` 是 W。[Chat Completions](https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create/) 对应 `prompt_tokens`、`completion_tokens` 和 `prompt_tokens_details` 下同名明细。读写都在 I 内。按[缓存计费示例](https://developers.openai.com/api/docs/guides/prompt-caching/)和[模型价表](https://developers.openai.com/api/docs/pricing/)，独立计价时普通输入为 I−R−W，写价替代普通输入价。支持多种有效期的 Responses 可用 `cache_write_tokens_details` 拆分 W，明细不能再加到 W 上。
- **Anthropic**　[Messages](https://platform.claude.com/docs/en/api/messages/create) 的 `usage.input_tokens` 只算普通输入，另加 `cache_read_input_tokens`（R）和 `cache_creation_input_tokens`（W）才得到 I。O 为 `output_tokens`。`cache_creation` 按有效期拆分写入。按[价表](https://platform.claude.com/docs/en/about-claude/pricing)，5 分钟和 1 小时写入分别按基础输入价的 1.25 倍和 2 倍收费，读取倍率随模型而变。同次调用可以既读旧前缀又写新增部分。
- **Gemini 2.5**　[generateContent](https://ai.google.dev/api/generate-content) 的 `usageMetadata.promptTokenCount` 已含 `cachedContentTokenCount`（R）。`candidatesTokenCount` 汇总候选输出，思考量另见 `thoughtsTokenCount`，[输出价包含思考](https://ai.google.dev/gemini-api/docs/pricing)。生成用量未列独立 W。[显式缓存对象](https://ai.google.dev/api/caching)的 `usageMetadata.totalTokenCount` 表示对象大小，不能每次引用都算一次写入。[显式缓存](https://ai.google.dev/gemini-api/docs/caching?generate-content=true#cost-efficiency)按读取量和存储量乘时长分别收费，额外输入按普通价计。

## 哪些冷暖条件可以确认

[OpenAI](https://developers.openai.com/api/docs/guides/prompt-caching/#prompt-cache-keys) 可固定前缀，`prompt_cache_key` 依模型影响路由或隔离计账。换键不能手动清空服务端缓存。[Anthropic](https://platform.claude.com/docs/en/build-with-claude/prompt-caching) 可用 `cache_control` 选断点和有效期，首个响应开始后缓存才可供后续请求使用。[Gemini 2.5](https://ai.google.dev/gemini-api/docs/caching?generate-content=true) 可创建、引用、删除显式对象并设有效期。不引用对象时仍有默认隐式缓存，无存储费，命中无保证。

因此，预热、换键和请求间隔描述实验操作。R 大于零能确认本次读取，明确的零只说明本次未读，前缀过短也可能如此。缺字段或整份用量缺失时，相应计数未知。即便首笔明确写入，也要看后续读取量才能确认复用。仅凭响应时延无法区分路由、前缀失配和过期。

在多轮交互中，同一前缀每次重发都会进入该次输入分母。按 token 计算的读取占比是读取总量除以输入总量，按请求计算的命中比例是读取量为正的调用数除以调用数。若只统计同时报告输入和读取的调用，这两个比例都只代表已知样本。输入总量为零时，读取占比无定义。

## 本地评测与合成算例

[memory-eval](https://github.com/x-metheus/metheus/blob/1d0f0c891c3107859eaa0f05b90193a8e1317980/tools/memory-eval/evaluate.py#L627-L686) 按 Chat 字段分别合计已知量并记覆盖次数。所有已返回用量都含 I 和 R 时可算 `uncached_tokens`。估价还要求所有上游尝试都有用量、输出和模型价格，只按 I−R、R、O 三项计费。[冷暖参数](https://github.com/x-metheus/metheus/blob/1d0f0c891c3107859eaa0f05b90193a8e1317980/tools/memory-eval/evaluate.py#L747-L810)仅标记实验条件。[转发层](https://github.com/x-metheus/metheus/blob/1d0f0c891c3107859eaa0f05b90193a8e1317980/tools/memory-eval/evaluate.py#L157-L199)可传递请求已有的缓存键和保留设置，也会筛选工具。因此本地请求的估算长度不能直接替代上游实际输入。

[reply-baseline 脚本回放](https://github.com/x-metheus/metheus/blob/1d0f0c891c3107859eaa0f05b90193a8e1317980/tools/reply-baseline/capture.py#L160-L188)只有估算量。[实测协议](https://github.com/x-metheus/metheus/blob/1d0f0c891c3107859eaa0f05b90193a8e1317980/tools/reply-baseline/README.md#L117-L121)按整次交互记录互斥输入、输出和 `cost_nusd`（十亿分之一美元），含追问和恢复，排除准备工作，不完整的合计留空。[汇总脚本](https://github.com/x-metheus/metheus/blob/1d0f0c891c3107859eaa0f05b90193a8e1317980/tools/reply-baseline/trials.py#L110-L147)按整行 R 的正值、零、空值分组，只加已知值，另报未知数。

假设两次调用的 (I, R, W, O) 为 (6000, 0, 4000, 100) 和 (10000, 4000, 0, 200)。读取占输入 4000/16000＝25%，命中调用占 1/2，整行归为命中。假设普通输入、读、写、输出每百万 token 分别为 1、0.1、1.25、4 美元，合计 (8000＋400＋5000＋1200)/百万＝0.0146 美元，三项算法得 0.0136 美元。差额来自把四千个写入 token 按普通输入计价。此处使用假定单价，不含外部存储和工具费用。

若第二次整份用量丢失，memory-eval 仍可报第一笔未读量 6000，覆盖 1/2，费用为空。若只缺第二次 R，未读量也为空。两种情况下 reply-baseline 的整行读取量均未知。
