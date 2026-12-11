# Multiple authorized accounts behind one MCP catalog entry

## Finding

One official MCP App Store entry can represent several independently authorized connections to the same provider endpoint. The catalog entry identifies the service. The Agent Daemon selects a connection for each upstream call and keeps its authorization and transport state isolated. Linear documents separate authentication for different workspaces. [Linear MCP FAQ](https://linear.app/docs/mcp#faq)

## Daemon catalog

- The Agent Daemon loads the official MCP directory from its [bundled catalog](../../crates/daemon-core/src/mcp/mcpCatalog.json).

## MCP authorization and transport

MCP sends an access token as a bearer credential on every authorized HTTP request. The client discovers the authorization server through protected-resource metadata, sends the canonical `resource` in both authorization and token requests, and uses PKCE. The resource server validates the token’s audience. A common endpoint therefore can receive requests from several separately authorized client contexts. Account selection, labels and aggregation are host behavior. The current `2026-07-28` Streamable HTTP revision removed protocol-level sessions. With older stateful revisions such as `2025-11-25`, initialize a transport per connection and keep any returned `MCP-Session-Id` with that connection’s credentials. Always isolate credentials and capability state even when the provider issues no session ID. [MCP versioning](https://modelcontextprotocol.io/specification/versioning) · [MCP authorization](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization) · [Current Streamable HTTP](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http) · [2025-11-25 session management](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports#session-management)

## Provider evidence

| Provider | What first-party documentation establishes | What remains to validate |
| --- | --- | --- |
| **Linear** | Linear explicitly shows two configurations with separate auth directories, each authenticated against `https://mcp.linear.app/mcp`. A workspace needs its own OAuth context, and reconnecting within an existing context keeps its workspace. Native setup supports dynamic client registration. The same endpoint also accepts Linear OAuth bearer tokens. Consent can narrow team data and a `read` grant limits access to reads. [Linear MCP guide and FAQ](https://linear.app/docs/mcp) | Verify two simultaneous connections in the Metheus runtime, how to obtain stable workspace identity and how refresh behaves for each connection. The documented pair is two workspaces. A pair of distinct Linear user identities, especially in one workspace, is a separate case. |
| **GitHub** | The remote server accepts GitHub OAuth bearer tokens. OAuth Apps can force the account picker with `prompt=select_account`. [Remote MCP host guide](https://github.com/github/github-mcp-server/blob/main/docs/host-integration.md) · [GitHub OAuth App authorization](https://docs.github.com/en/apps/oauth-apps/building-oauth-apps/authorizing-oauth-apps) | Verify identity, repository visibility and applicable SSO restrictions independently for two grants. |
| **Asana** | V2 uses a pre-registered MCP app and workspace distribution settings. MCP tools act under the authorizing user's permissions. [Asana MCP integration](https://developers.asana.com/docs/integrating-with-asanas-mcp-server) · [Asana OAuth token exchange](https://developers.asana.com/docs/oauth#token-exchange-endpoint) | Verify account selection, workspace visibility and independent token renewal. |

## Routing under one service entry

These are product behaviors the Agent Daemon could implement using the independent connections described above. [MCP authorization](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization) · [Linear MCP guide and FAQ](https://linear.app/docs/mcp)

| Surface | Proposed behavior |
| --- | --- |
| **Unified entry** | Show one service in the MCP App Store with named connections underneath. Keep connection IDs distinct from catalog IDs and endpoint URLs. Cache tool capabilities per connection because grants and provider policy can differ. |
| **Default connection** | Dispatch an unqualified read to a configured default where allowed. An explicit account or workspace selection takes precedence. If the selected connection needs authorization, report its state and leave the selection intact. |
| **Fan-out reads** | Offer an explicit all-connections mode for operations known to be reads. Execute through each selected connection, retain account and workspace provenance, and report per-connection failures and pagination. Treat provider object IDs as scoped until their identity across connections is established. |
| **Writes** | Resolve a write to one connection before execution. A result from a prior read can carry its connection forward when that resolves the target unambiguously. Ask for a selection when the target is ambiguous. A failed write stays tied to the original connection, including on retry. |

## Verification boundary

Linear’s documentation describes isolated workspace contexts. Product behavior would need to be verified through the selected provider’s authorization flow. [Linear MCP FAQ](https://linear.app/docs/mcp#faq)

An authorized end-to-end check would connect A and then B, compare each connection’s reported identity and visible resources, and interleave tool calls against the same endpoint. It would verify that B’s authorization, refresh, reconnect or revocation leaves A usable wherever provider grant semantics permit. A sandbox write to B should show B’s identity and produce no change in A. Repeat the identity check after reconnect and verify that a missing or expired target never causes a write through another connection.
