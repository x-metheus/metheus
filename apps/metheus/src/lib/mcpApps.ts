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

export function mcpCategory(app: McpApp): string {
  return app.official?.category ?? "Custom";
}

export function filterMcpApps(apps: McpApp[], search: string, connectedOnly: boolean, category = ""): McpApp[] {
  const query = search.trim().toLowerCase();
  return apps.filter(app => (!connectedOnly || app.status === "connected") && (!category || mcpCategory(app) === category) && [
    app.name, app.description, app.account, app.endpoint, mcpCategory(app), app.official ? "Official MCP" : "Custom MCP",
    ...(app.connections ?? []).map(connection => connection.account),
  ].some(value => value?.toLowerCase().includes(query)));
}
