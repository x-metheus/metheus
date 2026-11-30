import { agentDaemon, type McpApp, type McpAppUpdate } from "./agentDaemon.ts";
import { getShell } from "./shell.ts";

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

export async function authorizeMcpApp(daemon: string, app: McpApp, connection: string | undefined, signal: AbortSignal): Promise<void> {
  const shell = getShell();
  const usesRelay = app.official?.authorizationMode === "loopback" && new URL(daemon).protocol === "https:";
  const relay = usesRelay ? shell.mcpOAuth : undefined;
  if (usesRelay && !relay) throw new Error("The desktop authorization callback is unavailable.");
  let listener: Awaited<ReturnType<NonNullable<typeof relay>["prepare"]>> | undefined;
  let attempt: string | undefined;
  let complete = false;
  const cancelListener = () => { if (listener) void relay?.cancel(listener.id).catch(() => undefined); };
  signal.addEventListener("abort", cancelListener, { once: true });
  try {
    listener = await relay?.prepare();
    signal.throwIfAborted();
    const start = await agentDaemon.startMcpAuthorization(daemon, app.id, connection, listener?.redirectUri, signal);
    attempt = start.id;
    signal.throwIfAborted();
    try {
      await shell.browser.open(start.authorizationUrl);
    } catch {
      throw new Error("Could not open the system browser for MCP authorization.");
    }
    if (listener && relay) {
      const query = await relay.receive(listener.id);
      await agentDaemon.submitMcpAuthorizationCallback(daemon, attempt, query, signal);
    }
    for (;;) {
      const result = await agentDaemon.mcpAuthorization(daemon, attempt, signal);
      if (result.status === "connected") {
        complete = true;
        return;
      }
      if (result.status !== "pending") throw new Error(result.message ?? "Authorization did not complete.");
      await new Promise(resolve => setTimeout(resolve, 1000));
      signal.throwIfAborted();
    }
  } finally {
    signal.removeEventListener("abort", cancelListener);
    cancelListener();
    if (attempt && !complete) void agentDaemon.cancelMcpAuthorization(daemon, attempt).catch(() => undefined);
  }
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
