import { expect, spyOn, test } from "bun:test";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { Window, type HTMLElement as BrowserElement } from "happy-dom";
import { act } from "react";
import { createRoot } from "react-dom/client";
import { ConnectApps } from "../src/components/settings/ConnectApps.tsx";
import { GeneralSettings } from "../src/components/settings/GeneralSettings.tsx";
import type { McpApp } from "../src/lib/agentDaemon.ts";
import { DisplayLanguageProvider } from "../src/lib/i18n/displayLanguage.tsx";
import type { LocalDaemonController } from "../src/lib/localDaemon.ts";
import { installNativeFixture } from "./helpers/native-daemon.ts";
import { waitForText } from "./helpers/waitForText.ts";

const custom: McpApp = {
  id: "custom-fixture", name: "Editorial MCP", description: "Brings together our team notes.",
  endpoint: "https://example.test/mcp", account: null, authentication: "none", hasCredential: false,
  permission: "automatic_review", status: "connected", tools: [], connectionCount: 1,
};
const official: McpApp = {
  ...custom, id: "official-fixture", name: "Asana", description: "Asana tasks from the daemon’s older catalog.",
  endpoint: "https://mcp.asana.com/v2/mcp", authentication: "oauth", status: "unavailable", connectionCount: 0,
  official: {
    serviceId: "asana", category: "Project management",
    documentationUrl: "https://developers.asana.com/docs/integrating-with-asanas-mcp-server",
    setupProblem: { code: "mcp_oauth_unconfigured", message: "Operator diagnostic for missing OAuth registration" },
  },
};
const unexpectedDaemonCall = async () => { throw new Error("Unexpected Agent Daemon call"); };
const local: LocalDaemonController = {
  mode: "manual", canSetMode: true, managed: false, attached: false, checking: false, error: undefined,
  check: unexpectedDaemonCall, pairLocal: unexpectedDaemonCall, setMode: unexpectedDaemonCall,
};

const daemon = "https://daemon.example";
const diagnostic = "English operator diagnostic";

async function withStore(responses: Response[], run: (browser: Window, client: QueryClient) => Promise<void>, language = "en") {
  const browser = new Window({ url: "http://127.0.0.1:7322" });
  const mount = browser.document.createElement("div");
  browser.document.body.append(mount);
  const globals = {
    window: browser, document: browser.document, localStorage: browser.localStorage,
    HTMLElement: browser.HTMLElement, Element: browser.Element, Node: browser.Node,
    MutationObserver: browser.MutationObserver, ResizeObserver: browser.ResizeObserver,
    getComputedStyle: browser.getComputedStyle.bind(browser),
    requestAnimationFrame: browser.requestAnimationFrame.bind(browser),
    cancelAnimationFrame: browser.cancelAnimationFrame.bind(browser),
    IS_REACT_ACT_ENVIRONMENT: true,
  };
  const previous = Object.fromEntries(Object.keys(globals).map(key => [key, Reflect.get(globalThis, key)]));
  Object.assign(globalThis, globals);
  const restoreNative = installNativeFixture({
    baseUrl: daemon,
    protocol: { version: 8, minDaemonVersion: 8 },
    handlers: { open_browser: () => null },
  });
  const fetcher = spyOn(globalThis, "fetch").mockRejectedValue(new Error("Unexpected Agent Daemon request"));
  for (const response of responses) fetcher.mockResolvedValueOnce(response);
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity } } });
  const root = createRoot(mount as unknown as HTMLElement);
  try {
    await act(async () => root.render(
      <DisplayLanguageProvider preferredLanguages={[language]}>
        <QueryClientProvider client={client}>
          <GeneralSettings local={local} />
          <ConnectApps scope={{ expectedOrigin: daemon, connectionGeneration: "0" }} />
        </QueryClientProvider>
      </DisplayLanguageProvider>,
    ));
    await run(browser, client);
    return fetcher.mock.calls.map(([url, options]) => ({ url, method: options?.method ?? "GET", body: options?.body }));
  } finally {
    await act(async () => root.unmount());
    client.clear();
    fetcher.mockRestore();
    restoreNative();
    Object.assign(globalThis, previous);
    await browser.close();
  }
}

async function click(browser: Window, selector: string, label?: string) {
  const button = [...browser.document.querySelectorAll<BrowserElement>(selector)]
    .find(button => label === undefined || button.textContent.trim() === label);
  expect(button).toBeDefined();
  await act(async () => button!.click());
}

test("changing the Display Language translates official MCP listings and setup notices while preserving Custom MCP content", async () => {
  await withStore([Response.json([official, custom]), Response.json(official)], async browser => {
    await waitForText(() => browser.document.body.textContent, "Tasks and projects in the workspace selected during authorization.");
    const listing = (app: McpApp) => [...browser.document.querySelectorAll("section li")]
      .find(row => row.textContent.includes(app.name))?.textContent;
    expect(listing(official)).toContain("Project management");
    expect(listing(custom)).toContain(custom.description);

    const japanese = [...browser.document.querySelectorAll<BrowserElement>('[aria-labelledby="display-language-label"] button')]
      .find(button => button.textContent === "日本語");
    await act(async () => japanese!.click());

    expect(listing(official)).toContain("プロジェクト管理");
    expect(listing(official)).toContain("認可時に選択したワークスペースのタスクとプロジェクトにアクセスできます。");
    expect(listing(custom)).toContain(custom.description);
    expect(browser.document.querySelector('[role="combobox"]')?.textContent).toContain("すべてのカテゴリ");
    expect(browser.document.querySelector('input[type="search"]')?.getAttribute("placeholder")).toBe("アプリを検索");
    const details = browser.document.querySelector<BrowserElement>('button[aria-label="Asana の詳細"]');
    await act(async () => details!.click());
    await waitForText(() => browser.document.body.textContent, "このアプリに接続するには、Agent Daemon で OAuth を設定してください。");
    expect(browser.document.body.textContent).not.toContain("Operator diagnostic for missing OAuth registration");
  });
});

test("a rejected bearer-token save shows the endpoint error without retaining mutation variables", async () => {
  const app: McpApp = { ...custom, authentication: "bearer", hasCredential: true };
  const rejected = Response.json({
    code: "mcp_endpoint_invalid", params: { max_bytes: 4096 }, field: "endpoint", message: diagnostic,
  }, { status: 400 });
  const token = "fixture-mcp-bearer-token";
  const requests = await withStore([Response.json([app]), Response.json(app), rejected], async (browser, client) => {
    const details = `button[aria-label="${app.name} の詳細"]`;
    await waitForText(() => browser.document.body.textContent, app.name);
    await click(browser, details);
    await waitForText(() => browser.document.body.textContent, app.endpoint);
    await click(browser, '[role="dialog"] button', "編集");
    const credential = browser.document.getElementById("mcp-credential")!;
    await act(async () => {
      const setValue = Object.getOwnPropertyDescriptor(browser.HTMLInputElement.prototype, "value")!.set!;
      setValue.call(credential, token);
      credential.dispatchEvent(new browser.Event("input", { bubbles: true }));
    });
    await click(browser, 'button[type="submit"]');
    const message = "HTTP または HTTPS の URL を入力してください。";
    await waitForText(() => browser.document.body.textContent, message);
    const field = browser.document.getElementById("mcp-endpoint")!;
    const description = field.getAttribute("aria-describedby")?.split(" ")
      .map(id => browser.document.getElementById(id)?.textContent).join(" ");
    expect(description).toContain(message);
    expect(field.getAttribute("aria-invalid")).toBe("true");
    expect(browser.document.body.textContent).not.toContain(diagnostic);
    const mutations = client.getMutationCache().getAll();
    expect(mutations).toHaveLength(1);
    expect(mutations[0]?.state.status).toBe("error");
    expect(mutations[0]?.state.variables).toBeUndefined();
  }, "ja");
  const save = requests.find(request => request.method === "PUT" && request.url === `${daemon}/settings/mcp/${app.id}`);
  expect(JSON.parse(String(save?.body))).toHaveProperty("credential", token);
});

test("a missing Bearer token is explained beside the credential field", async () => {
  const disconnected: McpApp = { ...custom, authentication: "bearer", status: "authorization_required", connectionCount: 0 };
  await withStore([Response.json([disconnected]), Response.json(disconnected)], async browser => {
    await waitForText(() => browser.document.body.textContent, custom.name);
    await click(browser, `button[aria-label="Details for ${custom.name}"]`);
    await waitForText(() => browser.document.body.textContent, custom.endpoint);
    await click(browser, '[role="dialog"] button', "Edit");
    const field = browser.document.getElementById("mcp-credential")!;
    const description = field.getAttribute("aria-describedby")?.split(" ")
      .map(id => browser.document.getElementById(id)?.textContent).join(" ");
    expect(field.getAttribute("aria-invalid")).toBe("true");
    expect(description).toContain("Enter a Bearer token for this endpoint and account.");
  });
});

test("the MCP App Store renders unreadable list responses as coded problems", async () => {
  await withStore([new Response("Proxy error", { status: 502 })], async browser => {
    await waitForText(() => browser.document.body.textContent, "The address did not return a valid Agent Daemon response.");
    expect(browser.document.querySelector('[role="alert"] button')?.textContent).toBe("Try again");
    expect(browser.document.body.textContent).not.toContain("Proxy error");
  });
});

test("the MCP App Store renders denied authorization and can start a new attempt", async () => {
  const app: McpApp = {
    ...official, status: "not_connected", connections: [],
    official: { serviceId: "asana", category: "Project management", documentationUrl: "https://example.test/docs", authorizationMode: "direct" },
  };
  const start = () => Response.json({ id: "attempt", authorizationUrl: "https://mcp.example/authorize" });
  const denied = Response.json({ status: "denied", problem: { code: "mcp_authorization_denied", message: diagnostic } });
  const account = "Design workspace";
  const connected: McpApp = {
    ...app, status: "connected", hasCredential: true, connectionCount: 1,
    connections: [{
      id: "asana-design", account, status: "connected", tools: [],
      identity: {
        accountId: "account-1", accountName: "Morgan", accountEmail: "morgan@example.com",
        workspaceId: "workspace-1", workspaceName: account,
      },
    }],
  };
  const requests = await withStore([
    Response.json([app]), Response.json(app), start(), denied, new Response(null, { status: 204 }),
    start(), Response.json({ status: "connected" }), Response.json([connected]), Response.json(connected),
  ], async browser => {
    await waitForText(() => browser.document.body.textContent, app.name);
    await click(browser, `button[aria-label="Details for ${app.name}"]`);
    await waitForText(() => browser.document.body.textContent, "Connect account");
    await click(browser, '[role="dialog"] button', "Connect account");
    const message = "The MCP service denied access.";
    await waitForText(() => browser.document.body.textContent, message);
    expect(browser.document.body.textContent).not.toContain(diagnostic);
    await click(browser, '[role="dialog"] button', "Try again");
    await waitForText(() => browser.document.body.textContent, "1 connected");
    await waitForText(() => browser.document.querySelector('[role="dialog"] li h4')?.textContent ?? "", account);
    const controls = browser.document.querySelector(`[role="dialog"] li [role="group"][aria-label="Manage ${account}"]`);
    expect(controls?.textContent).toContain("Reconnect");
    expect(controls?.textContent).toContain("Disconnect");
    expect(browser.document.body.textContent).not.toContain(message);
  });
  expect(requests.filter(request => request.method === "POST" && request.url === `${daemon}/settings/mcp/${app.id}/authorization`)).toHaveLength(2);
});

test("Reload closes details for a Custom MCP removed while its dialog is open", async () => {
  const missing = Response.json({ code: "mcp_app_not_found", message: diagnostic }, { status: 404 });
  await withStore([Response.json([custom]), Response.json(custom), missing, Response.json([])], async browser => {
    await waitForText(() => browser.document.body.textContent, custom.name);
    await click(browser, `button[aria-label="Details for ${custom.name}"]`);
    await waitForText(() => browser.document.body.textContent, custom.endpoint);
    await click(browser, '[role="dialog"] button', "Refresh connection");
    await waitForText(() => browser.document.body.textContent, "This MCP app is no longer available.");
    await click(browser, '[role="dialog"] button', "Reload");
    await waitForText(() => browser.document.body.textContent, "No apps configured for this Agent Daemon.");
    expect(browser.document.querySelector('[role="dialog"]')).toBeNull();
  });
});
