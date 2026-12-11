# Agent Daemon 的外部 MCP 连接与授权

调研日期 2026-11-30。本文提出接入设计。证据来自仓库、官方文档和公开 OAuth 元数据。厂商的授权、工具调用、刷新和撤销仍需用获准的账号实测。

## 建议

1. 用 MCP 官方 Rust SDK `rmcp` 替换 daemon 手写的 MCP 协议实现。首批覆盖 Streamable HTTP、匿名、bearer 和标准 OAuth。`Agent Daemon` 继续独立持有每条 **MCP Connection** 的凭据和连接状态，沿用现有账号路由、工具权限和写入重试规则。[官方 SDK 列表](https://modelcontextprotocol.io/docs/sdk) · [当前 daemon 的 MCP 模块](../../crates/daemon-core/src/mcp.rs) · [ADR 0018](../agents/adr/0018-route-tools-through-agent-daemon.md)
2. Desktop 和未来 Mobile 负责发起授权、打开系统浏览器和显示结果。daemon 负责 OAuth 事务、换 token、刷新、身份验证和 MCP 调用。同机 Desktop 先支持服务商接受的 loopback 回调。远程 daemon 和未来 Mobile 优先使用可由浏览器访问、且经服务商注册或批准的 HTTPS 回调。Desktop 可在服务商允许 loopback 时，通过已配对连接交回短期授权码来连接私有 daemon。[MCP OAuth 安全要求](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization/security-considerations) · [RFC 8252](https://www.rfc-editor.org/rfc/rfc8252.html#section-7) · [ADR 0017](../agents/adr/0017-rig-agent-daemon.md)
3. 第一阶段为 **Notion、Linear、GitHub**。用 Notion 和 Linear 验证通用注册，再用 GitHub 验证预注册 OAuth。实际可连接的应用、已验证的部署方式和第一阶段状态集中维护在 [MCP 支持清单](../mcp-support.md)。[官方 MCP 验收](https://github.com/x-metheus/metheus/issues/59) · [多账号验收](https://github.com/x-metheus/metheus/issues/60)

## 官方 MCP 授权规则

| 服务商对该 MCP 端点的支持 | 官方条目采用的方式 |
| --- | --- |
| 支持 OAuth | 使用服务商支持的 OAuth 流程。需要应用预注册、回调白名单或客户端准入时，在 Connect Apps 显示相应的设置要求。当前部署缺少可用回调时，引导配置受支持的回调。 |
| 仅支持静态凭据 | 使用服务商文档指定的 API key、PAT 或其他静态凭据。采用 daemon 已支持的通用凭据方式。Bearer 复用 Custom MCP 的凭据存储与 transport。 |
| 允许匿名 | 直接连接。 |

只接入共用 `rmcp` 和标准 OAuth 流程能覆盖的应用。端点、OAuth client 注册信息、回调和 scopes 可以按应用配置。需要厂商专用 SDK、OAuth adapter、身份查询或协议桥接的连接留在待评估状态。授权方式以服务商对该 MCP 端点的文档和验证结果为准。连接测试覆盖同时支持 OAuth 和静态凭据时选择 OAuth、OAuth 缺少配置时显示设置要求，以及仅支持静态凭据时使用其指定的认证方式。[官方条目验收](https://github.com/x-metheus/metheus/issues/59) · [MCP 授权规范](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization)

### 通用接入需要验证的差异

MCP 传输、授权和账号识别分别验收。成功用 OAuth token 调用 `tools/list`，可以证明授权后的 MCP 通信可用。要安全地重新授权，还需要能验证新 grant 与原连接属于同一账号及适用的 workspace。端点、注册类型、client ID、回调和 scopes 属于通用配置。额外调用厂商私有 API 或按服务商编写身份解析，属于专用实现。[MCP 授权规范](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization) · [多账号规格](../specs/mcp-and-cross-device-execution.md#mcp-runtime-and-account-routing)

- **Notion** 说明授权码换取 token 时可返回 `user_id` 和 `workspace_id`。`rmcp` 会保留 token 响应的附加字段。先验证这些字段能否满足共享流程的身份校验。 [Notion 身份说明](https://developers.notion.com/guides/mcp/build-mcp-client#identify-the-connected-workspace) · [`rmcp` token 响应](https://docs.rs/rmcp/3.12.0/rmcp/transport/auth/type.OAuthTokenResponse.html)
- **Linear** 的旧实现通过额外的 GraphQL 查询读取用户与 workspace ID。这证明旧实现采用过专用身份查询。新接入是否也需要查询，要以当前 OAuth 与 MCP 的实际响应为准。 [历史身份查询](https://github.com/x-metheus/metheus/blob/469573d244a1fef7561c523c3740c0ea62472d4e/apps/agent-daemon/src/mcp/official.rs#L496-L561) · [Linear MCP 指南](https://linear.app/docs/mcp)
- **GitHub** 在 OAuth 指南中通过 `GET /user` 重新确认授权账号，GitHub MCP 也提供 `get_me` 工具。它们说明了账号身份的来源。仍需验证共用流程能否满足 Metheus 的身份要求。 [GitHub OAuth 身份校验](https://docs.github.com/en/apps/oauth-apps/building-oauth-apps/authorizing-oauth-apps#3-use-the-access-token-to-access-the-api) · [GitHub MCP 工具](https://github.com/github/github-mcp-server#tools)

## 实施前的仓库状态

- Custom MCP 当前支持 daemon 可达的 Streamable HTTP、匿名和 `Authorization: Bearer`。`mcp/http.rs` 手写 JSON-RPC、`initialize`、SSE 响应解析、分页和旧版会话管理，声明 `2025-11-25`、`2025-06-18`、`2025-03-26`。它会解析 Streamable HTTP 的 SSE 响应。独立的旧版 HTTP+SSE 以及 stdio 均需要新增 transport 接入。[手写 HTTP 实现](https://github.com/x-metheus/metheus/blob/c32ae03a136e83a37e2e9da37994008390e755a4/apps/agent-daemon/src/mcp/http.rs) · [Connect Apps 指南](../../apps/agent-daemon/README.md#connect-apps) · [现有 Custom MCP 验收](https://github.com/x-metheus/metheus/issues/57)
- `c32ae03` 移除了 `apps/site`、Linear OAuth broker 及新授权入口。内置目录保留，未授权的官方条目显示不可用。仓库也保留已有连接的存储和迁移、账号选择、移除、审批和重试逻辑。#59 的 broker 叙述描述当时的可选方案。当前 `Cargo.lock` 没有 `rmcp` 或 `rig-rmcp`，Rig 锁定为 `0.47.1`。[移除 broker 的提交](https://github.com/x-metheus/metheus/commit/c32ae03a136e83a37e2e9da37994008390e755a4) · [官方目录](../../crates/daemon-core/src/mcp/mcpCatalog.json) · [原目录实现](https://github.com/x-metheus/metheus/blob/c32ae03a136e83a37e2e9da37994008390e755a4/apps/agent-daemon/src/mcp/official.rs) · [存储实现](../../crates/daemon-core/src/store/mcp.rs) · [实施前的依赖锁](https://github.com/x-metheus/metheus/blob/c32ae03a136e83a37e2e9da37994008390e755a4/Cargo.lock)
- Daemon 当前监听 IPv4 loopback，Desktop 的远程配对要求 HTTPS。远程 OAuth 回调是浏览器发起的另一条连接。配对地址能否同时作为回调地址，取决于浏览器网络可达性、证书信任、反代路由和服务商注册规则。[Daemon 配对指南](../../apps/agent-daemon/README.md#desktop-connection) · [Desktop 连接实现](../../apps/metheus/src-tauri/src/agent_daemon.rs) · [MCP OAuth 安全要求](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization/security-considerations)

## 外部 MCP 可接入范围

| 连接方式 | 授权与部署 |
| --- | --- |
| **Streamable HTTP** | 首选远程 transport。服务可以允许匿名，或者要求预发凭据、OAuth 用户授权、企业或机器身份。JSON 与 SSE 都可能是同一个 HTTP 端点的响应格式。`2026-07-28` 用逐请求协议版本和 `server/discover`，移除了旧式 `initialize` 握手和协议级 session。旧版仍可能返回 `MCP-Session-Id`。 [当前 HTTP 规范](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http) · [旧版会话规范](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports#session-management) |
| **旧 HTTP+SSE** | `2024-11-05` 使用 SSE 端点接收消息，并由服务端提供独立的 POST 端点。已弃用。只在确认有实际依赖时考虑兼容。 [旧 HTTP+SSE 规范](https://modelcontextprotocol.io/specification/2024-11-05/basic/transports#http-with-sse) · [HTTP 兼容说明](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http#http-sse-transport-2024-11-05) |
| **stdio** | MCP client 启动并管理同机子进程。服务通常从启动参数、环境或本机 CLI 登录取凭据。远程 daemon 启动的是远程机器上的子进程。当前产品规格将 stdio 放在首发范围之外。 [MCP 授权规范](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization) · [官方 Filesystem 示例](https://github.com/modelcontextprotocol/servers/tree/main/src/filesystem) · [产品规格](../specs/mcp-and-cross-device-execution.md#mcp-runtime-and-account-routing) |

官方 MCP Registry 可用于补充目录发现。向用户开放某个 **MCP App Store** 条目时，仍需验证服务商背书、可用的 transport、认证及账号身份获取方式。[MCP Registry 聚合文档](https://modelcontextprotocol.io/registry/registry-aggregators) · [MCP App Store 规格](../specs/mcp-and-cross-device-execution.md#settings-and-connection-ownership)

### 已在目录中的服务

| 服务与端点 | 官方文档支持的方式 | Metheus 接入判断 |
| --- | --- | --- |
| **Notion** `https://mcp.notion.com/mcp` | Streamable HTTP。Authorization Code + PKCE，支持刷新。公开元数据声明 CIMD 和 DCR。Business / Enterprise 的 workspace owner 可另发 MCP 专用 bearer token。 | 官方条目使用 OAuth。验证生产 HTTPS 回调，以及共享授权流程能否从 token 响应取到稳定的 `user_id` 和 `workspace_id`。 [客户端指南](https://developers.notion.com/guides/mcp/build-mcp-client) · [MCP 专用 Token](https://developers.notion.com/guides/mcp/get-started-with-mcp) · [授权元数据](https://mcp.notion.com/.well-known/oauth-authorization-server) |
| **GitHub** `https://api.githubcopilot.com/mcp/` | Streamable HTTP，支持 PAT 和 GitHub OAuth token。GitHub App 或 OAuth App 需要预注册，远程 MCP 指南明确说明不支持 DCR。GitHub 也发布了 Device Authorization Endpoint。 | 官方条目验证预注册的 Authorization Code + PKCE 流程、账号身份、组织审批和实际 MCP 工具权限。 [GitHub host 指南](https://github.com/github/github-mcp-server/blob/main/docs/host-integration.md) · [授权元数据](https://github.com/.well-known/oauth-authorization-server/login/oauth) · [GitHub Device Flow](https://docs.github.com/en/apps/oauth-apps/building-oauth-apps/authorizing-oauth-apps#device-flow) |
| **Intercom** US `https://mcp.intercom.com/mcp`，EU `https://mcp.eu.intercom.com/mcp` | Streamable HTTP。OAuth/DCR 或官方 API token bearer。OAuth 的 `localhost`、`127.0.0.1` 回调允许任意端口，其他回调 URI 需加入白名单。部分功能仅走 OAuth。 | 本机回调候选。远程 HTTPS 回调先确认白名单。区域随连接保存，按该区域授权。 [Intercom MCP 指南](https://developers.intercom.com/docs/guides/mcp) · [US 授权元数据](https://mcp.intercom.com/.well-known/oauth-authorization-server) |
| **Asana** `https://mcp.asana.com/v2/mcp` | 远程 HTTP，Asana MCP app 预注册，配置 client ID、secret、回调和 workspace 分发，支持刷新。 | 加载运营者注册的凭据，按 Asana 的 MCP resource 和授权规则验证。普通 Asana API app token 与 MCP app token 有各自的用途。 [Asana 集成指南](https://developers.asana.com/docs/integrating-with-asanas-mcp-server) |
| **Google Workspace** Drive、Gmail、Calendar 在各自 `https://…googleapis.com/mcp/v1` | 远程 HTTP。先在 Google Cloud 项目启用相关服务和 API，再配置适用于 AI agent 的 OAuth client、回调、consent 和 scopes。Workspace 管理员策略也可影响授权。 | 同一 provider 可对应多个独立 MCP resource。先验证一个服务的原生或 web client 配置和离线刷新，再逐个开通。 [Google Workspace 配置指南](https://developers.google.com/workspace/guides/configure-mcp-servers) · [内置端点](../../crates/daemon-core/src/mcp/mcpCatalog.json) |
| **Microsoft WorkIQ** `https://workiq.svc.cloud.microsoft/mcp` | 官方插件配置声明 HTTP、指定 OAuth public client ID 和本机回调端口。微软文档区分插件配置验证与 live tenant 授权及工具使用。 | 先确认 Metheus 自己的 client registration、tenant 条件和远程回调。官方插件的配置只能证明该插件的接入路径。 [WorkIQ 官方插件](https://github.com/microsoft/work-iq/tree/main/plugins/workiq) · [插件 OAuth 配置](https://github.com/microsoft/work-iq/blob/main/plugins/workiq/.mcp.json) |
| **Dropbox** `https://mcp.dropbox.com/mcp` | 远程 HTTP、Dropbox OAuth。DCR 限受信客户端。其他客户端的官方指南要求自建 Dropbox app，配置 scopes、redirect URI 和 app 凭据，并说明手动生成的 token 为短期。 | 除非获准使用 DCR，按自备注册路径验收。 [Dropbox MCP 指南](https://help.dropbox.com/integrations/connect-dropbox-mcp-server) |
| **HubSpot** `https://mcp.hubspot.com/` | Streamable HTTP。先注册 MCP connector，配置 client ID、secret 和 redirect URI，使用 OAuth + PKCE。 | 适合显式配置已注册 connector。先验证账户、权限和刷新。 [HubSpot MCP 集成指南](https://developers.hubspot.com/docs/apps/developer-platform/build-apps/integrate-with-the-remote-hubspot-mcp-server) |
| **Miro** `https://mcp.miro.com/` | 远程 HTTP + 浏览器 OAuth。官方还文档化了 MCP 授权的可选 OIDC 身份能力。 | 先验证 Metheus 注册、回调支持及稳定账号与 workspace 标识，再开放。 [Miro 连接指南](https://developers.miro.com/docs/connecting-to-miro-mcp) · [Miro MCP OIDC](https://developers.miro.com/docs/oidc-support-for-miro-mcp) |

### 可扩充的代表服务

| 服务 | 连接方式与接入条件 |
| --- | --- |
| **Linear** `https://mcp.linear.app/mcp` | Streamable HTTP，支持 OAuth 和直接 OAuth bearer token / Linear API key。官方文档描述 DCR 和独立 workspace 授权，公开元数据还声明 CIMD。`/sse` 已弃用。有 `/mcp/readonly` 和 OAuth `read` scope。适合验证通用接入，回调及真实多账户行为仍待实测。 [Linear MCP 文档](https://linear.app/docs/mcp) · [授权元数据](https://mcp.linear.app/.well-known/oauth-authorization-server) |
| **Figma** `https://mcp.figma.com/mcp`，桌面 `http://127.0.0.1:3845/mcp` | 远程 HTTP 需要登录，官方目前限制为其目录批准的客户端，新客户端需申请。桌面 HTTP 由符合账号条件的 Figma Desktop 在本机启用，官方配置未要求客户端附加 token。桌面路径受 daemon 主机可达性约束。 [远程端点](https://developers.figma.com/docs/figma-mcp-server/remote-server-installation/) · [桌面端点](https://developers.figma.com/docs/figma-mcp-server/local-server-installation/) |
| **Atlassian** `https://mcp.atlassian.com/v2/mcp` | 远程 HTTP 和 OAuth 2.1，公开元数据声明 CIMD 和 DCR。另支持个人 API token 的 HTTP Basic，以及 service account API key 的 Bearer。工具权限取决于凭据类型和站点策略。API token 指南有 Basic 和 Bearer 示例，v2 迁移指南的 CLI 示例仍标记为 v1 专用。v2 首先验证 OAuth，再实测 token 路径。 [OAuth 指南](https://support.atlassian.com/atlassian-ai-gateway/docs/configure-oauth-2-1/) · [API token 指南](https://support.atlassian.com/atlassian-ai-gateway/docs/configure-authentication-via-api-token/) · [v2 迁移指南](https://support.atlassian.com/atlassian-ai-gateway/docs/how-to-upgrade-from-atlassian-mcp-v1-to-atlassian-mcp-v2/) · [授权元数据](https://auth.atlassian.com/.well-known/oauth-authorization-server/VCeDsk8ZHncYF1g234fKtc4lNipbBhu3) |
| **Slack** `https://mcp.slack.com/mcp` | Streamable HTTP。官方要求通过 Marketplace 或内部 Slack app 预注册，使用 confidential OAuth、client secret 和已登记的 HTTPS 回调。适合部署者自带 Slack app 配置。 [Slack MCP 授权](https://docs.slack.dev/ai/slack-mcp-server/#authentication) · [Slack OAuth 回调](https://docs.slack.dev/authentication/installing-with-oauth/#redirect-urls) |
| **Sentry** `https://mcp.sentry.dev/mcp` | 远程 HTTP 通常用 OAuth，公开元数据声明 CIMD 和 DCR。官方源码还文档化了直接传 API token 的 `Authorization: Sentry-Bearer`，需要受控的自定义 header 支持。官方 CLI 也提供使用本机 CLI 登录的 stdio。Sentry 源码明确允许无端口的 loopback 注册匹配动态端口，可作为本机 OAuth 回调的另一候选。 [Sentry MCP](https://mcp.sentry.dev/) · [授权元数据](https://mcp.sentry.dev/.well-known/oauth-authorization-server) · [API token 说明](https://github.com/getsentry/sentry-mcp#remote-with-an-explicit-sentry-token) · [回调匹配实现](https://github.com/getsentry/toolkit/blob/main/packages/mcp-cloudflare/src/server/lib/redirect-uri.ts#L26-L56) |

## Desktop、Mobile 与 daemon 的授权分工

**配对**授予设备访问选定 daemon 的权限。**MCP 授权**授予 daemon 以特定账号或 workspace 使用第三方 MCP 的权限。每条 **MCP Connection** 持有自己的授权、能力缓存和运行中的 transport。客户端只是授权交互入口。配对 token 只发给 daemon，MCP access token 只发给对应 MCP resource，refresh token 只发给绑定的授权服务器。[ADR 0017](../agents/adr/0017-rig-agent-daemon.md) · [MCP access token 与 refresh token 规范](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization#access-token-usage) · [多账号调研](mcp-multi-account.md)

| 部署场景 | 推荐回调路径 | 前置条件 |
| --- | --- | --- |
| **Desktop 与 daemon 同机** | daemon 在本机接收 OAuth 回调，Desktop 打开系统浏览器。 | 服务商接受原生 loopback，使用已注册的 host、端口和 path。可用动态端口时按服务商规则注册并启动监听。浏览器回到本机只代表收到了回调，最终连接结果由 daemon 确认。 |
| **Desktop 与远程 daemon** | 首选 daemon 所在部署的固定 HTTPS 回调，经反代转给 daemon。支持 loopback 的服务也可由 Desktop 原生进程接收回调，再沿已配对的 daemon 连接提交一次性 `code`、`state` 和授权响应中的 `iss`。 | HTTPS 路径需要浏览器可达、可信证书和服务商接受的精确 URI。Desktop 接力需客户端先监听并注册本机 URI，daemon 保留 PKCE verifier 并绑定发起设备。远程主机的 loopback 地址不会指向用户的浏览器所在机器。 |
| **Mobile 连接任意 daemon** | 优先由系统授权会话打开浏览器，走部署的 HTTPS 回调，用户返回 App 后读取同一事务结果。若服务商允许相应的精确 HTTPS URI，也可由 iOS Universal Link 或 Android App Link 将回调交给 App，再沿已配对连接交回 daemon。 | App link 需要域名归属验证及服务商注册。手机的 `localhost` 指向手机。没有可用 HTTPS 回调的部署需要先完成回调配置。 |

以上路径都可让 daemon 换取和保存 token。Native loopback 用系统浏览器，RFC 8252 推荐 loopback IP 字面量。MCP 要求回调为本机地址或 HTTPS，并精确注册。普通 OAuth consent 页面也可以在手机浏览器打开，回调仍须匹配原先发起的事务与注册地址。[RFC 8252 §7–8](https://www.rfc-editor.org/rfc/rfc8252.html#section-7) · [MCP redirect 要求](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization/security-considerations#open-redirection)

### 一次授权事务

1. 已配对设备从 Settings 发起连接或重新授权。daemon 绑定服务、endpoint、授权服务器 issuer、canonical resource、目标 connection 与配置 revision、发起设备和回调方式。先查已有注册，再按授权服务器声明使用 CIMD 或 DCR，或者请求运营者提供注册信息。CIMD 是通过公开 HTTPS JSON 声明 client ID 和回调的方式。DCR 是动态注册，已在 `2026-07-28` 弃用，仍可作为兼容路径。CIMD 静态文件可独立于 OAuth 回调和换 token 的部署。[授权服务器发现](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization/authorization-server-discovery) · [Client Registration](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization/client-registration)
2. daemon 生成随机、短期且一次性的 `state` 和 PKCE `S256` verifier。客户端只取得事务 ID 和浏览器授权 URL。回调校验该事务、过期时间和精确 redirect URI。授权响应有 `iss` 时必须与预期 issuer 一致，声明支持 `iss` 的服务缺少该字段时拒绝。应用接力时还要校验配对设备。HTTPS 回调由 `state` 关联已有事务。回调路径避免把 code、state 和 URL query 写入访问日志或转发给第三方页面。[MCP 授权响应校验](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization#authorization-response-validation) · [OAuth 安全最佳实践](https://www.rfc-editor.org/rfc/rfc9700.html#section-4.2)
3. daemon 用原来的 verifier、redirect URI 和 canonical `resource` 换 token。从共用授权流程取得的可信信息中，确认稳定 account ID 及适用的 workspace ID。若需要额外的服务商专用身份查询才能满足连接验收，对应连接方式留待评估。重新授权时在覆盖旧授权前比对身份，发现不匹配就报告并保留旧连接。显示名和 email 用于展示，允许缺省。只有完成身份和 MCP 探测后才发布已连接状态。断开和换 endpoint 应使有关授权与审批失效。[MCP resource 参数](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization#resource-parameter-implementation) · [Notion 身份说明](https://developers.notion.com/guides/mcp/build-mcp-client#identify-the-connected-workspace) · [多账号规格](../specs/mcp-and-cross-device-execution.md#mcp-runtime-and-account-routing)
4. daemon 通过现有实例密钥加密持久化 token、注册凭据及刷新所需字段。每条连接单独协调刷新和原子保存轮换 token。Notion 每次 refresh 都会轮换 refresh token，复用旧 token 可能撤销整个 grant。常规刷新延续同一个 grant 和 connection revision。撤销、endpoint 变更和人工重新授权按连接版本规则处理。向设备同步授权结果和公开连接状态。需重新授权时让用户从 Settings 发起，待恢复的写入仍按原审批和显式重试规则走。[MCP refresh 规范](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization#refresh-tokens) · [Notion token 轮换](https://developers.notion.com/guides/mcp/build-mcp-client#refresh-token-rotation) · [现有凭据存储](../../crates/daemon-core/src/store/mcp.rs) · [现有 dispatch](../../crates/daemon-core/src/mcp.rs)

对于只能使用固定 HTTPS redirect 或要求 confidential client 的服务，可先由部署者注册并在 daemon 安装自己的 client secret。若产品以后需要给任意无公网入口的 daemon 提供统一的固定回调，再评估一个只负责交还一次性授权结果的 relay，或由可信部署托管必须保密的 client secret 与换 token。后者会扩大凭据托管范围。两种都是独立部署决策，首批可用原生或部署者管理的回调验证。[MCP 预注册规范](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization/client-registration#pre-registration) · [RFC 8252 客户端类型](https://www.rfc-editor.org/rfc/rfc8252.html#section-8.4) · [GitHub 对分发 client secret 的说明](https://github.com/github/github-mcp-server/blob/main/docs/host-integration.md#oauth-support-on-github)

## 官方 crate 覆盖范围

`rmcp` 是 Tier 1 官方 Rust SDK。调研使用 docs.rs 显示的 `3.12.0`，它的 reqwest 依赖版本范围可与 daemon 当前锁定的 `0.13.5` 共用。首批选 client-only features，关闭默认 features，再启用 `client`、`transport-streamable-http-client-reqwest`、`reqwest` 和 `auth`。SDK 协议端角色依然只是 client。OAuth 回调是普通 HTTP 路由，可由 Axum 或原生回调接收器承接。独立的最小 Cargo 项目已通过 `cargo check`，依赖树确认这组 features 未启用 `rmcp/server`。[MCP SDK 列表](https://modelcontextprotocol.io/docs/sdk) · [`rmcp` 3.12.0 features](https://docs.rs/crate/rmcp/3.12.0/features) · [`rmcp` manifest](https://docs.rs/crate/rmcp/3.12.0/source/Cargo.toml) · [Metheus lockfile](../../Cargo.lock)

| 能力 | 实现位置 |
| --- | --- |
| 版本发现与旧握手、JSON-RPC、Streamable HTTP、SSE 响应、`tools/list` 分页与 `tools/call` | SDK 提供 Streamable HTTP transport 和 `Peer<RoleClient>`，支持 `2026-07-28` 及旧版生命周期。默认 `ServiceExt::serve` 使用旧握手，接入应显式选择 `ClientLifecycleMode::Auto` 并验证两代服务。stdio 可通过可选的 `transport-child-process` 后续接入。旧两端点 HTTP+SSE 的独立 transport 已从 SDK 移除。 [ClientServiceExt](https://docs.rs/rmcp/3.12.0/rmcp/service/trait.ClientServiceExt.html) · [Client transport](https://docs.rs/rmcp/3.12.0/rmcp/transport/streamable_http_client/index.html) · [ProtocolVersion](https://docs.rs/rmcp/3.12.0/rmcp/model/struct.ProtocolVersion.html) · [旧 SSE transport 移除](https://github.com/modelcontextprotocol/rust-sdk/pull/562) |
| OAuth 发现、PKCE、client registration、换 token、刷新 | `AuthorizationManager` 和 `AuthorizationRequest` 提供元数据发现、预注册/CIMD/DCR、授权 URL、回调校验、换 token 与刷新。`CredentialStore`、`StateStore` 和 `OAuthHttpClient` 是接入 daemon 存储和网络配置的接口。第一阶段使用共享的 Authorization Code + PKCE 流程。 [AuthorizationManager](https://docs.rs/rmcp/3.12.0/rmcp/transport/auth/struct.AuthorizationManager.html) · [AuthorizationRequest](https://docs.rs/rmcp/3.12.0/rmcp/transport/auth/struct.AuthorizationRequest.html) · [CredentialStore](https://docs.rs/rmcp/3.12.0/rmcp/transport/auth/trait.CredentialStore.html) · [StateStore](https://docs.rs/rmcp/3.12.0/rmcp/transport/auth/trait.StateStore.html) |
| 产品授权生命周期、账号、权限、写入结果 | Daemon 保持 Settings、回调事务绑定、后台凭据、身份校验、审批、结果状态和重试逻辑。SDK 的旧 session `404` 恢复默认可以重发 POST，`AuthClient` 也可在有效凭据收到 `401` 后刷新并重发一次。迁移首版关闭 session 自动重发，对写入和未分类调用在发送前取得有效 token，使用可控制重发的 transport 路径。严格保留当前的超时、限长、敏感字段遮蔽和 endpoint / redirect 安全行为，验证流恢复不会产生额外的 `tools/call` POST。 [Transport config 源码](https://docs.rs/crate/rmcp/3.12.0/source/src/transport/streamable_http_client.rs) · [AuthClient transport 源码](https://docs.rs/crate/rmcp/3.12.0/source/src/transport/common/auth/streamable_http_client.rs) · [HTTP 客户端](../../crates/daemon-core/src/mcp/client/http.rs) |

为 OAuth 发现配置出站策略。验证 metadata URL、issuer、token endpoint 和重定向目标，在发送凭据前约束目标。公网服务的 metadata 请求拒绝自动访问 loopback、链路本地或私网地址，部署者显式设定可信的私有 MCP 和 issuer 时按部署配置处理。[MCP SSRF 防护](https://modelcontextprotocol.io/docs/2026-07-28/tutorials/security/security_best_practices#server-side-request-forgery-ssrf) · [OAuthHttpClient](https://docs.rs/rmcp/3.12.0/rmcp/transport/auth/trait.OAuthHttpClient.html)

通用兼容问题优先验证 `rmcp` 的配置能力或上游修复。旧 HTTP+SSE、专用登录和身份协议均按共享客户端能否直接支持来判断。`rig-rmcp` 可将工具映射为 Rig 动态工具。Metheus 使用现有 `mcp_call` 入口维持账号选择、审批和调用记录。[Rig `0.47.1` API](https://docs.rs/rig-rmcp/0.47.1/rig_rmcp/) · [现有注册接口](../../crates/daemon-core/src/mcp.rs)

## Daemon 的 MCP 模块布局

目前 `src/mcp.rs` 同时维护连接注册表、账号选择、审批与重试、Rig 工具注册。新增 OAuth 时按职责提取实现，继续使用 `src/mcp.rs` 和 `src/mcp/` 的组织方式。`Registry` 是 Settings 和 Bot 工具操作 **MCP Connection** 的共同入口。[当前 Registry 与工具注册](../../crates/daemon-core/src/mcp.rs) · [Settings routes](../../apps/agent-daemon/src/api/mcp.rs) · [MCP 持久化](../../crates/daemon-core/src/store/mcp.rs)

第一阶段的目标目录如下。`catalog.rs` 接替 `official.rs` 中的目录加载，`client.rs` 随 `rmcp` 接入接替手写的 `http.rs`。保留内置目录数据的现有路径。

```text
apps/agent-daemon/src/
├── mcp.rs                  模块声明和 crate 内入口
├── mcp/
│   ├── catalog.rs          读取官方目录和通用接入配置
│   ├── mcpCatalog.json     官方应用的目录数据
│   ├── registry.rs         Registry、连接状态、账号选择和工具元数据
│   ├── authorization.rs   通用 OAuth 事务、回调校验、换取和刷新凭据
│   ├── client.rs          rmcp 连接、空闲回收、工具发现和调用
│   ├── tools.rs            Rig 的 mcp_list、mcp_call、审批和显式重试
│   └── registration.rs     Chat 中确认和注册 Custom MCP
├── api/mcp.rs              Settings 路由、OAuth 回调接收和错误响应
└── store/mcp.rs            SQLite、凭据密封、迁移和事务
```

- **Settings 授权。** `api/mcp.rs` 接收已配对设备的授权请求或浏览器回调，`Registry` 调用通用授权模块验证事务，核对连接身份并通过 Store 保存结果。API 只处理 HTTP 输入输出。`authorization.rs` 管理 OAuth 状态，`store/mcp.rs` 管理持久化和凭据密封。[Settings routes](../../apps/agent-daemon/src/api/mcp.rs) · [现有凭据存储](../../crates/daemon-core/src/store/mcp.rs)
- **Bot 调用。** 工具入口通过 `Registry` 选定账号与连接版本，再执行现有权限检查及审批。审批后重新检查连接并将结果记入原有的工作记录。`client.rs` 使用 SDK 发送请求并返回结果或传输错误，写入结果未知和显式重试由工具调用流程决定。SDK 类型留在 MCP 内部，Settings 与 Rig 使用现有领域类型。[现有调用与重试](../../crates/daemon-core/src/mcp.rs) · [审批与写入验收](https://github.com/x-metheus/metheus/issues/57)
- **新增应用。** Notion、Linear、GitHub 共用上述文件。新增兼容应用时更新目录和 OAuth 配置，通过验证后更新支持清单。目录中的服务商分组只用于组织数据。[内置目录](../../crates/daemon-core/src/mcp/mcpCatalog.json) · [MCP 支持清单](../mcp-support.md)

## 实现与验证顺序

1. **整理模块并替换协议层。** 先通过现有 Settings 和 Bot 调用入口验证模块迁移，随后用 `rmcp` 替换手写协议。 通过现有 Custom MCP 测试和一个 `2026-07-28` fixture 验证旧版 session、新版逐请求协议、匿名、bearer、分页、idle 释放、审批后删改授权失效。用服务端收到的 POST 数量验证断流、超时、`401` 与旧版 session `404` 下写入调用的重发策略。现有 SSE 断流测试可作为回归基准。 [协议测试](../../crates/daemon-core/src/mcp/client/tests.rs) · [现有 Conversation MCP 测试](../../apps/agent-daemon/tests/conversation/mcp.rs)
2. **验证通用 OAuth。** 用受控 OAuth fixture 穿过 Settings 接口，验证一次性 state、错误 issuer、错误配对设备、并发 refresh、重启恢复、scope 不足、撤销和错误身份重新授权。随后用获准的 Notion、Linear 和 GitHub 账号分别验证通用授权流程、回调、刷新、工具发现、Chat 调用及断开。管理员白名单、CIMD 声明和 DCR 端点各自需要验证到实际授权成功。 [#59 的验收要求](https://github.com/x-metheus/metheus/issues/59)
3. **验证远程和多账号。** 用本地 Desktop、Desktop 到远程 daemon 的已配对连接分别发起授权。对每个开放的远程回调方式，在真实浏览器中验证成功、拒绝与返回状态。交替用两个独立 workspace 调用，再独立验证两个用户身份。检查刷新和移除其中一条后另一条仍可用，以及 token 从未进入 Chat、审批、日志或客户端状态。Mobile 通过同一 Settings 接口接入后，按实际平台验证系统浏览器到 App 的回跳。 [#60 的验收要求](https://github.com/x-metheus/metheus/issues/60) · [多账号验证计划](mcp-multi-account.md)
