# 连接器的 Logo 覆盖率

2026-12-15。目标是让新增官方连接器 尽量复用现有图标，同时保留彩色标志和离线显示。**统一从 Iconify 取图**：优先 `logos` 的独立图形，没有合适图形时使用 `simple-icons`。若只允许一个图标集，选后者，但它是单色的。[构建模块](../../apps/metheus/build/mcpLogos.ts) 在 Vite 启动和打包时读取本地服务目录与锁定的图标集，不请求 CDN。

## 覆盖率实测

[现有目录](../../crates/daemon-core/src/mcp/mcpCatalog.json) 的 13 个服务对应 12 个不同标志，Intercom 的美区和欧区共用一个。另选 24 个常见服务作为扩展样本，不代表已确定接入。统计品牌是否有对应 SVG，不把母公司标志算作产品命中，也不等于图形都适合方形展示。

| 来源（固定版本或提交） | 现有 12 个 | 扩展 24 个 | 未匹配的品牌 |
| --- | ---: | ---: | --- |
| [Iconify Simple Icons 1.2.107](https://www.npmjs.com/package/@iconify-json/simple-icons/v/1.2.107) | 11 | 24 | WorkIQ |
| [Iconify Logos 1.2.21](https://www.npmjs.com/package/@iconify-json/logos/v/1.2.21) | 11 | 22 | WorkIQ、Google Sheets、Google Docs |
| [Homarr Dashboard Icons](https://github.com/homarr-labs/dashboard-icons/blob/a3b1928ca23eb004d33577c7473474aeb0d58bef/metadata.json) | 9 | 24 | WorkIQ、HubSpot、Intercom |
| [selfh.st](https://github.com/selfhst/icons/blob/d1750d054c62e3a9cfc282754adc708b295d0204/index-consolidated.json) | 7 | 21 | WorkIQ、Asana、HubSpot、Intercom、Miro、Vercel、Zapier、Hugging Face |

扩展样本：Slack、Figma、GitLab、Jira、Confluence、Sentry、Supabase、Cloudflare、Vercel、Stripe、Shopify、Salesforce、Airtable、Zapier、Trello、Discord、Zoom、Google Sheets、Google Docs、Datadog、Hugging Face、PostgreSQL、Redis、MongoDB。

核对方法：比较两个 Iconify 包的 `icons.json`、Homarr 的 SVG 条目和 selfh.st 的 SVG 清单。忽略大小写、空格、连字符和下划线；检查 `-icon` 变体和厂商前缀（如 `google-gmail`、`atlassian-trello`）。Iconify 快照与独立的 [Simple Icons 16.41.0](https://www.npmjs.com/package/simple-icons/v/16.41.0) 收录不同，不能套用命中数。以上小样本不能推断整个 MCP 生态的覆盖率。

## 新增官方连接器

1. 用官方服务 ID 匹配，不从自定义 MCP 的名称或地址推断官方身份。保留显式例外，例如 `intercom-eu` → Intercom、`workiq` → Microsoft（厂商品牌替代）。
2. 构建时先尝试 `logos:<id>-icon` 和 `logos:<id>`，跳过宽高比超过 1.6 的横版文字标。再去掉 ID 中的连字符，匹配 `simple-icons`，按 `simple-icons` 包的颜色数据上色。例如 HubSpot 使用后者，避免在小尺寸下显示横版文字。
3. 两个图标集都没命中时，可把核对过来源和授权的服务商 SVG 放到 `apps/metheus/src/assets/mcp/<serviceId>.svg`。只打包目录中使用的图标。在 `apps/metheus` 运行 `bun test tests/mcp-store-language.test.tsx` 检查覆盖情况。新版本守护进程返回的未知服务和自定义连接器仍显示名称首字符。
4. [MCP Registry 的服务描述](https://static.modelcontextprotocol.io/schemas/2025-12-11/server.schema.json) 允许提供 `icons`，但不是必填项。缺失时可向服务方核对品牌素材，不能假设商店在用户连接前就能取得标志。图标集许可也不替代各品牌的商标使用规则。
