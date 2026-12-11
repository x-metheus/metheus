# MCP support in Metheus

This list records MCP connections users can make in Connect Apps and the deployment modes verified for each official app. Update it when an app is enabled, removed, or its supported authorization or deployment modes change. [MCP App Store specification](specs/mcp-and-cross-device-execution.md#settings-and-connection-ownership)

## Available connections

| Connection | Transport and authorization | Where it works |
| --- | --- | --- |
| **Custom MCP** | Streamable HTTP with anonymous access or an `Authorization: Bearer` credential. | Local or remote Agent Daemon when the endpoint is reachable from the daemon host. [Connect Apps setup](../apps/agent-daemon/README.md#connect-apps) |

Official apps currently appear in the bundled catalog with authorization unavailable. This section will list each official app once its connection is enabled. [Bundled catalog](../crates/daemon-core/src/mcp/mcpCatalog.json) · [Catalog implementation](../crates/daemon-core/src/mcp/catalog.rs)

## Phase one

| Official app | MCP endpoint | Planned authorization | Status |
| --- | --- | --- | --- |
| **Notion** | `https://mcp.notion.com/mcp` | Authorization code with PKCE and provider-supported client registration. | Planned. Verify account identity and token rotation through the shared flow, then verify each callback mode offered. [Notion client guide](https://developers.notion.com/guides/mcp/build-mcp-client) |
| **Linear** | `https://mcp.linear.app/mcp` | Authorization code with PKCE and provider-supported client registration. | Planned. Verify each callback mode offered and workspace identity. Verify grant isolation separately before offering multiple workspaces. [Linear MCP guide](https://linear.app/docs/mcp) |
| **GitHub** | `https://api.githubcopilot.com/mcp/` | Authorization code with PKCE and a pre-registered GitHub App or OAuth App. | Planned. Verify a Metheus registration, the shared token exchange, account identity, and tool permissions. [GitHub host integration guide](https://github.com/github/github-mcp-server/blob/main/docs/host-integration.md) |

### Verification status

The controlled OAuth and MCP tests cover same-host loopback, Desktop relay over a paired connection, and the Daemon's HTTPS callback route with simulated reverse-proxy forwarding. The Linux development App was also exercised against the controlled service for connection, reconnect, and disconnect. Real provider accounts and deployment callbacks for Notion, Linear, and GitHub still require validation. The default catalog keeps their authorization unavailable. [Phase-one functional validation](https://github.com/x-metheus/metheus/issues/67)

## Adding support

Official apps use the shared `rmcp` client and OAuth flow. App entries can supply standard settings such as the MCP URL, OAuth registration, redirect URI and scopes. Apps that only offer static credentials can use a supported shared credential mode. A connection path that requires provider-specific code remains unavailable. [Authorization design](research/mcp-client-and-authorization.md#官方-mcp-授权规则)

Before listing an official app as available, verify authorization, account identity, tool discovery, a call from Chat, reconnect, and removal with an approved test account. Verify refresh for OAuth grants and record which local or remote setup passed. Include the provider's MCP documentation and any required OAuth registration or callback setup in the listing. [Official app acceptance criteria](https://github.com/x-metheus/metheus/issues/59)
