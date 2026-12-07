import { expect, spyOn, test } from "bun:test";
import { agentDaemon, type McpApp } from "../src/lib/agentDaemon.ts";
import { authorizeMcpApp, changeMcpConnection, filterMcpApps, mcpAppUpdate, type McpAppDraft } from "../src/lib/mcpApps.ts";
import { ProblemError, renderProblem } from "../src/lib/problems.ts";
import type { Shell } from "../src/lib/shell.ts";

const draft: McpAppDraft = {
  name: "Docs", description: "Team documents", endpoint: "https://docs.example/mcp", account: "Editorial",
  authentication: "bearer", credential: "", permission: "requires_approval",
};
const app: McpApp = {
  ...mcpAppUpdate(draft), id: "docs/fixture", status: "connected", hasCredential: true,
  tools: [{ name: "search_docs", readOnly: false }],
};
const official: McpApp = {
  ...app, id: "asana/fixture", name: "Asana", description: "Tasks and projects", endpoint: "https://mcp.asana.com/v2/mcp",
  account: null, authentication: "oauth", hasCredential: false, status: "unavailable", tools: [],
  official: {
    serviceId: "asana", documentationUrl: "https://developers.asana.com/docs/integrating-with-asanas-mcp-server",
    category: "Project management",
    setupProblem: { code: "mcp_oauth_unconfigured", message: "OAuth is unconfigured." },
  },
  connections: [{ id: "account/fixture", account: "Design", status: "unavailable", tools: [] }],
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

test.each(["denied", "failed"] as const)("a %s authorization explains how to start again", async status => {
  const daemon = "https://daemon.example";
  const previous = globalThis.__METHEUS_SHELL__;
  globalThis.__METHEUS_SHELL__ = {
    protocol: { version: 6, header: "x-metheus-protocol-version" },
    service: { baseUrl: () => daemon, deviceToken: () => "fixture-pairing" },
    browser: { open: async () => {} },
  } as unknown as Shell;
  const fetcher = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(Response.json({ id: "attempt", authorizationUrl: "https://provider.example/authorize" }))
    .mockResolvedValueOnce(Response.json({ status, message: "Operator diagnostic" }))
    .mockResolvedValueOnce(new Response(null, { status: 204 }));
  try {
    const failure = await authorizeMcpApp(daemon, official, undefined, new AbortController().signal).catch((cause: unknown) => cause);
    if (!(failure instanceof ProblemError)) throw new Error("Expected a coded authorization failure");
    expect(renderProblem("en", failure.problem).text).toBe("MCP authorization did not complete. Start authorization again from the MCP App Store.");
  } finally {
    fetcher.mockRestore();
    globalThis.__METHEUS_SHELL__ = previous;
  }
});

test("MCP Settings CRUD uses the selected daemon and its device pairing", async () => {
  const daemon = "https://daemon.example";
  const signal = new AbortController().signal;
  let selectedDaemon = daemon;
  const originalShell = globalThis.__METHEUS_SHELL__;
  globalThis.__METHEUS_SHELL__ = {
    protocol: { version: 1, header: "x-metheus-protocol-version" },
    service: { baseUrl: () => selectedDaemon, deviceToken: () => "fixture-pairing" },
  } as Shell;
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
    expect(await agentDaemon.mcpApps(daemon, signal)).toEqual([app, official]);
    expect(await agentDaemon.createMcpApp(daemon, mcpAppUpdate(draft))).toEqual(app);
    expect(await agentDaemon.mcpApp(daemon, app.id, signal)).toEqual(unavailable);
    expect(await agentDaemon.saveMcpApp(daemon, app.id, mcpAppUpdate({ ...draft, credential: "explicit-token" }))).toEqual(app);
    await agentDaemon.removeMcpApp(daemon, app.id);
    expect(await agentDaemon.saveMcpPermissions(daemon, official.id, permission)).toEqual(updatedOfficial);
    await agentDaemon.removeMcpConnection(daemon, official.id, "account/fixture");

    selectedDaemon = "https://another-daemon.example";
    await expect(agentDaemon.removeMcpApp(daemon, app.id)).rejects.toMatchObject({ problem: { code: "desktop_connection_changed" } });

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
    expect(calls.every(call => call.authorization === "Bearer fixture-pairing" && call.protocol === "1")).toBe(true);
    expect(calls[0]?.signal).toBe(signal);
    expect(calls[2]?.signal).toBe(signal);
    expect(JSON.parse(String(calls[1]?.body))).not.toHaveProperty("credential");
    expect(JSON.parse(String(calls[3]?.body))).toHaveProperty("credential", "explicit-token");
    expect(JSON.parse(String(calls[5]?.body))).toEqual({ permission });
  } finally {
    fetcher.mockRestore();
    globalThis.__METHEUS_SHELL__ = originalShell;
  }
});
