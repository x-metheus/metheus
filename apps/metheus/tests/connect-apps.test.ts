import { expect, spyOn, test } from "bun:test";
import { agentDaemon, type McpApp } from "../src/lib/agentDaemon.ts";
import { changeMcpConnection, filterMcpApps, mcpAppUpdate, type McpAppDraft } from "../src/lib/mcpApps.ts";
import type { Shell } from "../src/lib/shell.ts";

const draft: McpAppDraft = {
  name: "Docs", description: "Team documents", endpoint: "https://docs.example/mcp", account: "Editorial",
  authentication: "bearer", credential: "", readPermission: "automatic_review", writePermission: "requires_approval",
};
const app: McpApp = {
  ...mcpAppUpdate(draft), id: "docs/fixture", status: "connected", hasCredential: true,
  tools: [{ name: "search_docs", readOnly: false }],
};

test("Connect Apps searches app metadata and filters by connection status", () => {
  const unavailable = { ...app, id: "other", account: "Design", status: "unavailable" } as const;
  expect(filterMcpApps([app, unavailable], " editorial ", false)).toEqual([app]);
  expect(filterMcpApps([app, unavailable], "team documents", false)).toEqual([app, unavailable]);
  expect(filterMcpApps([app, unavailable], "team documents", true)).toEqual([app]);
  const official = { ...unavailable, name: "Linear", account: null, official: {
    serviceId: "linear", documentationUrl: "https://linear.app/docs/mcp", category: "Project management",
  }, connections: [{ id: "design", account: "Design", status: unavailable.status, tools: [] }] };
  expect(filterMcpApps([app, official], "official", false)).toEqual([official]);
  expect(filterMcpApps([app, official], "", false, "Project management")).toEqual([official]);
  expect(filterMcpApps([app, official], "", true, "Project management")).toEqual([]);
  expect(filterMcpApps([app, official], "Design", false)).toEqual([official]);
});

test("the editor sends only a bearer token entered for the current endpoint and account", () => {
  const entered = { ...draft, credential: "fixture-token" };
  expect(mcpAppUpdate(draft)).not.toHaveProperty("credential");
  expect(mcpAppUpdate(entered).credential).toBe("fixture-token");

  const changedEndpoint = changeMcpConnection(entered, { endpoint: " https://new.example/mcp " });
  expect(mcpAppUpdate(changedEndpoint)).toEqual({ ...mcpAppUpdate(draft), endpoint: "https://new.example/mcp" });
  expect(mcpAppUpdate({ ...changedEndpoint, credential: "new-token" }).credential).toBe("new-token");
  expect(mcpAppUpdate(changeMcpConnection(entered, { account: "Design" }))).not.toHaveProperty("credential");
  expect(mcpAppUpdate(changeMcpConnection(entered, { authentication: "none" }))).not.toHaveProperty("credential");
  expect(mcpAppUpdate({ ...draft, account: " " }).account).toBeNull();
});

test("MCP Settings CRUD uses the selected daemon and its device pairing", async () => {
  const daemon = "https://daemon.example";
  const signal = new AbortController().signal;
  let selectedDaemon = daemon;
  const originalShell = globalThis.__METHEUS_SHELL__;
  globalThis.__METHEUS_SHELL__ = {
    service: { baseUrl: () => selectedDaemon, deviceToken: () => "fixture-pairing" },
  } as Shell;
  const fetcher = spyOn(globalThis, "fetch");
  const unavailable: McpApp = { ...app, status: "unavailable" };
  const oauth = { id: "flow/fixture", url: "https://linear.app/oauth/authorize" };
  fetcher.mockResolvedValueOnce(Response.json([app]))
    .mockResolvedValueOnce(Response.json(app, { status: 201 }))
    .mockResolvedValueOnce(Response.json(unavailable))
    .mockResolvedValueOnce(Response.json(app))
    .mockResolvedValueOnce(new Response(null, { status: 204 }))
    .mockResolvedValueOnce(Response.json(oauth))
    .mockResolvedValueOnce(Response.json({ status: "connected" }))
    .mockResolvedValueOnce(Response.json(app));
  fetcher.mockResolvedValueOnce(Response.json(oauth))
    .mockResolvedValueOnce(Response.json(app))
    .mockResolvedValueOnce(new Response(null, { status: 204 }));

  try {
    expect(await agentDaemon.mcpApps(daemon, signal)).toEqual([app]);
    expect(await agentDaemon.createMcpApp(daemon, mcpAppUpdate(draft))).toEqual(app);
    expect(await agentDaemon.mcpApp(daemon, app.id, signal)).toEqual(unavailable);
    expect(await agentDaemon.saveMcpApp(daemon, app.id, mcpAppUpdate({ ...draft, credential: "explicit-token" }))).toEqual(app);
    await agentDaemon.removeMcpApp(daemon, app.id);
    expect(await agentDaemon.startMcpOAuth(daemon, app.id)).toEqual(oauth);
    expect(await agentDaemon.mcpOAuthStatus(daemon, app.id, oauth.id, signal)).toEqual({ status: "connected" });
    const permissions = { readPermission: "blocked", writePermission: "automatic_review" } as const;
    expect(await agentDaemon.saveMcpPermissions(daemon, app.id, permissions)).toEqual(app);
    const connection = "account/fixture";
    expect(await agentDaemon.startMcpOAuth(daemon, app.id, connection)).toEqual(oauth);
    expect(await agentDaemon.refreshMcpConnection(daemon, app.id, connection)).toEqual(app);
    await agentDaemon.removeMcpConnection(daemon, app.id, connection);

    selectedDaemon = "https://another-daemon.example";
    await expect(agentDaemon.removeMcpApp(daemon, app.id)).rejects.toThrow("The daemon connection changed");

    const settingsPath = `${daemon}/settings/mcp`;
    const appPath = `${settingsPath}/docs%2Ffixture`;
    const connectionPath = `${appPath}/connections/account%2Ffixture`;
    const calls = fetcher.mock.calls.map(([url, options]) => ({
      url, method: options?.method ?? "GET", body: options?.body,
      authorization: new Headers(options?.headers).get("authorization"), signal: options?.signal,
    }));
    expect(calls.map(({ url, method }) => [url, method])).toEqual([
      [settingsPath, "GET"], [settingsPath, "POST"], [appPath, "GET"], [appPath, "PUT"], [appPath, "DELETE"],
      [`${appPath}/oauth`, "POST"], [`${appPath}/oauth/flow%2Ffixture`, "GET"], [appPath, "PATCH"],
      [`${appPath}/oauth`, "POST"], [`${connectionPath}/refresh`, "POST"], [connectionPath, "DELETE"],
    ]);
    expect(calls.every(call => call.authorization === "Bearer fixture-pairing")).toBe(true);
    expect(calls[0]?.signal).toBe(signal);
    expect(calls[2]?.signal).toBe(signal);
    expect(JSON.parse(String(calls[1]?.body))).not.toHaveProperty("credential");
    expect(JSON.parse(String(calls[3]?.body))).toHaveProperty("credential", "explicit-token");
    expect(JSON.parse(String(calls[5]?.body))).toEqual({ callbackUrl: `${daemon}/api/plugins/oauth/callback` });
    expect(calls[6]?.signal).toBe(signal);
    expect(JSON.parse(String(calls[7]?.body))).toEqual(permissions);
    expect(JSON.parse(String(calls[8]?.body))).toEqual({ callbackUrl: `${daemon}/api/plugins/oauth/callback`, connectionId: connection });
  } finally {
    fetcher.mockRestore();
    globalThis.__METHEUS_SHELL__ = originalShell;
  }
});
