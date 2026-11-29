import type { McpApp, McpAppUpdate } from "./agentDaemon.ts";

type Connection = Pick<McpAppUpdate, "endpoint" | "authentication"> & { account: string };
export type McpAppDraft = Omit<McpAppUpdate, "account" | "credential"> & Connection & { credential: string };

export function changeMcpConnection(draft: McpAppDraft, change: Partial<Connection>): McpAppDraft {
  return { ...draft, ...change, credential: "" };
}

export function mcpAppUpdate({ name, description, endpoint, account, authentication, credential, readPermission, writePermission }: McpAppDraft): McpAppUpdate {
  const token = credential.trim();
  return {
    name: name.trim(), description: description.trim(), endpoint: endpoint.trim(), account: account.trim() || null,
    authentication, readPermission, writePermission,
    ...(authentication === "bearer" && token ? { credential: token } : {}),
  };
}

export function filterMcpApps(apps: McpApp[], search: string, connectedOnly: boolean): McpApp[] {
  const query = search.trim().toLowerCase();
  return apps.filter(app => (!connectedOnly || app.status === "connected") && [
    app.name, app.description, app.account, app.endpoint, "Custom MCP",
  ].some(value => value?.toLowerCase().includes(query)));
}
