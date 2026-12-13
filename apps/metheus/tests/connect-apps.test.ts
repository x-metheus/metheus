import { expect, spyOn, test } from "bun:test";
import { agentDaemon, type McpApp } from "../src/lib/agentDaemon.ts";
import { authorizeMcpApp, changeMcpConnection, filterMcpApps, mcpAppUpdate, type McpAppDraft } from "../src/lib/mcpApps.ts";
import { renderProblem } from "../src/lib/problems.ts";
import { installNativeFixture } from "./helpers/native-daemon.ts";

const draft: McpAppDraft = {
  name: "Docs", description: "Team documents", endpoint: "https://docs.example/mcp", account: "Editorial",
  authentication: "bearer", credential: "", permission: "requires_approval",
};
const app: McpApp = {
  ...mcpAppUpdate(draft), id: "docs/fixture", status: "connected", hasCredential: true, connectionCount: 1,
  tools: [{ name: "search_docs", readOnly: false }],
};
const official: McpApp = {
  ...app, id: "asana/fixture", name: "Asana", description: "Tasks and projects", endpoint: "https://mcp.asana.com/v2/mcp",
  account: null, authentication: "oauth", hasCredential: true, status: "unavailable", tools: [],
  official: {
    serviceId: "asana", documentationUrl: "https://developers.asana.com/docs/integrating-with-asanas-mcp-server",
    category: "Project management", authorizationMode: "direct",
  },
  connections: [{
    id: "account/fixture", account: "Design", status: "unavailable", tools: [],
    identity: {
      accountId: "account-1", accountName: "Morgan", accountEmail: "morgan@example.com",
      workspaceId: "workspace-1", workspaceName: "Design",
    },
  }],
};

test("Connect Apps searches app metadata and filters by connection status", () => {
  const unavailable = { ...app, id: "other", account: "Design", status: "unavailable" } as const;
  expect(filterMcpApps([app, unavailable], " editorial ", false)).toEqual([app]);
  expect(filterMcpApps([app, unavailable], "team documents", false)).toEqual([app, unavailable]);
  expect(filterMcpApps([app, unavailable], "team documents", true)).toEqual([app]);
  expect(filterMcpApps([app, official], "official", false)).toEqual([official]);
  expect(filterMcpApps([app, official], "", false, "Project management")).toEqual([official]);
  expect(filterMcpApps([app, official], "", true, "Project management")).toEqual([]);
  expect(filterMcpApps([app, official], "Design", false)).toEqual([official]);
  expect(filterMcpApps([app, official], "プロジェクト管理", false, "", "ja")).toEqual([official]);
  expect(filterMcpApps([app, official], "認可時に選択したワークスペース", false, "", "ja")).toEqual([official]);
  expect(filterMcpApps([app, official], "Project management", false, "", "ja")).toEqual([official]);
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

test("an expired authorization explains how to start again", async () => {
  const daemon = "https://daemon.example";
  const restoreNative = installNativeFixture({
    protocol: { version: 9, minDaemonVersion: 9 },
    baseUrl: daemon,
    handlers: { open_browser: () => null },
  });
  const fetcher = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(Response.json({ id: "attempt", authorizationUrl: "https://provider.example/authorize" }))
    .mockResolvedValueOnce(Response.json({ status: "failed", problem: { code: "mcp_authorization_expired", message: "Operator diagnostic" } }))
    .mockResolvedValueOnce(new Response(null, { status: 204 }));
  try {
    const problem = await authorizeMcpApp({ expectedOrigin: daemon, connectionGeneration: "0" }, official, undefined, new AbortController().signal);
    expect(problem?.code).toBe("mcp_authorization_expired");
    expect(renderProblem("en", problem!).text).toBe("Authorization expired. Start again and finish in the browser before it expires.");
  } finally {
    fetcher.mockRestore();
    restoreNative();
  }
});

test("OAuth cleanup after a same-origin re-pair is rejected with its original generation", async () => {
  const scope = { expectedOrigin: "https://daemon.example", connectionGeneration: "0" };
  const bootstrap = { connectionGeneration: "0" };
  const controller = new AbortController();
  const cancelled = Promise.withResolvers<unknown>();
  const contacted: string[] = [];
  const restore = installNativeFixture({
    baseUrl: scope.expectedOrigin, bootstrap,
    handlers: {
      open_browser: () => {
        bootstrap.connectionGeneration = "1";
        controller.abort();
      },
      daemon_json_request: ({ scope: sent, request }) => {
        const { method } = request as { method: string };
        if (method === "DELETE") cancelled.resolve(sent);
        if ((sent as typeof scope).connectionGeneration !== bootstrap.connectionGeneration) {
          throw { code: "shell_connection_changed", message: "Connection changed" };
        }
        contacted.push(method);
        return { connectionGeneration: "0", status: 200, outcome: { kind: "json", body: {
          id: "attempt", authorizationUrl: "https://provider.example/authorize",
        } } };
      },
    },
  });
  try {
    await expect(authorizeMcpApp(scope, official, undefined, controller.signal)).rejects.toThrow();
    expect(await cancelled.promise).toEqual(scope);
    expect(contacted).toEqual(["POST"]);
  } finally { restore(); }
});

test.each(["https://daemon.example", "http://127.0.0.1:8765"])("remote loopback authorization relays the callback through generated IPC for %s", async daemon => {
  const redirectUri = "http://127.0.0.1:45678/mcp/oauth/callback";
  const authorizationUrl = "https://provider.example/authorize";
  const query = "code=fixture-code&state=fixture-state";
  const nativeCalls: unknown[] = [];
  const restoreNative = installNativeFixture({
    baseUrl: daemon,
    handlers: {
      prepare_mcp_oauth_callback: () => { nativeCalls.push("prepare"); return { id: "listener", redirectUri }; },
      open_browser: ({ value }) => { nativeCalls.push(value); return null; },
      receive_mcp_oauth_callback: ({ id }) => { nativeCalls.push(["receive", id]); return query; },
      cancel_mcp_oauth_callback: ({ id }) => { nativeCalls.push(["cancel", id]); return null; },
    },
  });
  const fetcher = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(Response.json({ id: "attempt", authorizationUrl }))
    .mockResolvedValueOnce(new Response(null, { status: 204 }))
    .mockResolvedValueOnce(Response.json({ status: "connected" }));
  try {
    const loopback = { ...official, official: { ...official.official!, authorizationMode: "loopback" as const } };
    await expect(authorizeMcpApp({ expectedOrigin: daemon, connectionGeneration: "0" }, loopback, undefined, new AbortController().signal)).resolves.toBeUndefined();
    expect(nativeCalls).toEqual(["prepare", authorizationUrl, ["receive", "listener"], ["cancel", "listener"]]);
    expect(fetcher.mock.calls.map(([url, options]) => [new URL(String(url)).pathname, options?.body])).toEqual([
      ["/settings/mcp/asana%2Ffixture/authorization", JSON.stringify({ redirectUri })],
      ["/settings/mcp/authorization/attempt/callback", JSON.stringify({ query })],
      ["/settings/mcp/authorization/attempt", undefined],
    ]);
  } finally {
    fetcher.mockRestore();
    restoreNative();
  }
});

test("MCP Settings CRUD uses the selected daemon and its device pairing", async () => {
  const daemon = "https://daemon.example";
  const scope = { expectedOrigin: daemon, connectionGeneration: "0" };
  const signal = new AbortController().signal;
  let selectedDaemon = daemon;
  const restoreNative = installNativeFixture({
    protocol: { version: 9, minDaemonVersion: 9 },
    baseUrl: () => selectedDaemon,
  });
  const fetcher = spyOn(globalThis, "fetch");
  const unavailable: McpApp = { ...app, status: "unavailable" };
  const permission = "blocked";
  const updatedOfficial: McpApp = { ...official, permission };
  fetcher.mockResolvedValueOnce(Response.json([app, official]))
    .mockResolvedValueOnce(Response.json(app, { status: 201 }))
    .mockResolvedValueOnce(Response.json(unavailable))
    .mockResolvedValueOnce(Response.json(app))
    .mockResolvedValueOnce(new Response(null, { status: 204 }))
    .mockResolvedValueOnce(Response.json(updatedOfficial))
    .mockResolvedValueOnce(new Response(null, { status: 204 }));

  try {
    expect(await agentDaemon.mcpApps(signal, scope)).toEqual([app, official]);
    expect(await agentDaemon.createMcpApp(mcpAppUpdate(draft), scope)).toEqual(app);
    expect(await agentDaemon.mcpApp(app.id, signal, scope)).toEqual(unavailable);
    expect(await agentDaemon.saveMcpApp(app.id, mcpAppUpdate({ ...draft, credential: "explicit-token" }), scope)).toEqual(app);
    await agentDaemon.removeMcpApp(app.id, scope);
    expect(await agentDaemon.saveMcpPermissions(official.id, permission, scope)).toEqual(updatedOfficial);
    await agentDaemon.removeMcpConnection(official.id, "account/fixture", scope);

    selectedDaemon = "https://another-daemon.example";
    await expect(agentDaemon.removeMcpApp(app.id, scope)).rejects.toMatchObject({ problem: { code: "desktop_connection_changed" } });

    const settingsPath = `${daemon}/settings/mcp`;
    const appPath = `${settingsPath}/docs%2Ffixture`;
    const officialPath = `${settingsPath}/asana%2Ffixture`;
    const connectionPath = `${officialPath}/connections/account%2Ffixture`;
    const calls = fetcher.mock.calls.map(([url, options]) => ({
      url, method: options?.method ?? "GET", body: options?.body,
      authorization: new Headers(options?.headers).get("authorization"), signal: options?.signal,
      protocol: new Headers(options?.headers).get("x-metheus-protocol-version"),
    }));
    expect(calls.map(({ url, method }) => [url, method])).toEqual([
      [settingsPath, "GET"], [settingsPath, "POST"], [appPath, "GET"], [appPath, "PUT"], [appPath, "DELETE"],
      [officialPath, "PATCH"], [connectionPath, "DELETE"],
    ]);
    expect(calls.every(call => call.authorization === "Bearer fixture-pairing" && call.protocol === "9")).toBe(true);
    expect(calls[0]?.signal).toBeInstanceOf(AbortSignal);
    expect(calls[2]?.signal).toBeInstanceOf(AbortSignal);
    expect(JSON.parse(String(calls[1]?.body))).not.toHaveProperty("credential");
    expect(JSON.parse(String(calls[3]?.body))).toHaveProperty("credential", "explicit-token");
    expect(JSON.parse(String(calls[5]?.body))).toEqual({ permission });
  } finally {
    fetcher.mockRestore();
    restoreNative();
  }
});
