import { expect, spyOn, test } from "bun:test";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { Window, type HTMLElement as BrowserElement } from "happy-dom";
import { act } from "react";
import { createRoot } from "react-dom/client";
import mcpCatalog from "../../../crates/daemon-core/src/mcp/mcpCatalog.json";
import { mcpLogoSvg } from "../build/mcpLogos.ts";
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
  endpoint: "https://mcp.asana.com/v2/mcp", authentication: "oauth", status: "unavailable", connectionCount: 0, connections: [],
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

async function withStore(responses: (Response | Promise<Response>)[], run: (browser: Window, client: QueryClient, opened: string[]) => Promise<void>, language = "en") {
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
  const opened: string[] = [];
  const restoreNative = installNativeFixture({
    baseUrl: daemon,
    protocol: { version: 9, minDaemonVersion: 9 },
    handlers: { open_browser: ({ value }) => { opened.push(String(value)); return null; } },
  });
  const fetcher = spyOn(globalThis, "fetch").mockRejectedValue(new Error("Unexpected Agent Daemon request"));
  for (const response of responses) fetcher.mockReturnValueOnce(Promise.resolve(response));
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity } } });
  const root = createRoot(mount as unknown as HTMLElement);
  try {
    await act(async () => root.render(
      <DisplayLanguageProvider preferredLanguages={[language]}>
        <QueryClientProvider client={client}>
          <GeneralSettings local={local} />
          <div role="region" aria-label="Connector">
            <ConnectApps scope={{ expectedOrigin: daemon, connectionGeneration: "0" }} />
          </div>
        </QueryClientProvider>
      </DisplayLanguageProvider>,
    ));
    await run(browser, client, opened);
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

test.each([
  ["en", "Connector", "Add Custom Connector", "Add Connector"],
  ["zh-Hans", "连接器", "添加自定义连接器", "添加连接器"],
  ["zh-Hant", "連接器", "新增自訂連接器", "新增連接器"],
  ["ja", "コネクタ", "カスタムコネクタを追加", "コネクタを追加"],
] as const)("Connector settings and creation use the same terminology in %s", async (language, title, add, submit) => {
  await withStore([Response.json([custom])], async browser => {
    await waitForText(() => browser.document.body.textContent, custom.name);
    expect(browser.document.getElementById("settings-connect-apps")?.textContent).toBe(title);
    await click(browser, 'section[aria-labelledby="settings-connect-apps"] button', add);
    expect(browser.document.querySelector('[aria-labelledby="mcp-page-title"] h2')?.textContent).toBe(add);
    expect(browser.document.querySelector('[aria-labelledby="mcp-page-title"] button[type="submit"]')?.textContent.trim()).toBe(submit);
  }, language);
});

test("the logo resolver selects standalone marks, including services outside the current catalog", () => {
  expect(mcpLogoSvg("slack")).toContain("#e01e5a");
  expect(mcpLogoSvg("google-docs")).toContain('fill="#4285F4"');
  expect(mcpLogoSvg("hubspot")).toContain('fill="#FF7A59"');
  expect(mcpLogoSvg("intercom-eu")).toBe(mcpLogoSvg("intercom"));
  expect(mcpLogoSvg("workiq")).toBe(mcpLogoSvg("microsoft"));
  expect(mcpLogoSvg("metheus-unknown")).toBeUndefined();
});

test("the Connector settings page shows local logos for the official catalog and initials for other entries", async () => {
  const services = Object.values(mcpCatalog).flatMap(provider => Object.values(provider.services));
  const apps = services.map(({ id, name, category }) => ({
    ...official, id, name, official: { ...official.official, serviceId: id, category },
  }));
  const unknown = { ...official, id: "future", name: "Future", official: { ...official.official, serviceId: "future" } };
  const customAsana = { ...custom, name: "Asana" };
  await withStore([Response.json([...apps, unknown, customAsana])], async browser => {
    const store = browser.document.querySelector('section[aria-labelledby="settings-connect-apps"]')!;
    await waitForText(() => store.textContent, custom.description);
    expect(store.textContent).not.toContain("Official Connector");
    expect(store.querySelector("h3")?.textContent).toBe("Custom Connector");
    const listings = [...store.querySelectorAll("li")];
    for (const { id, name } of services) {
      const logo = listings.find(row => row.textContent.includes(name))?.querySelector("img");
      expect(logo?.getAttribute("src"), id).toMatch(/^data:image\/svg\+xml;base64,/);
      expect(logo?.getAttribute("alt")).toBe("");
    }
    const initials = [...store.querySelectorAll('[data-slot="item-media"]')].map(media => media.textContent).filter(Boolean);
    expect(initials).toEqual(["F", "A"]);
    await click(browser, "#mcp-connected-only");
    expect(store.querySelectorAll("li")).toHaveLength(1);
    expect(store.querySelector("h3")?.textContent).toBe("Custom Connector");
    expect(store.querySelector("li img")).toBeNull();
  });
});

test("changing the Display Language translates official Connector listings and setup notices while preserving Custom Connector content", async () => {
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
    expect(browser.document.querySelector('input[type="search"]')?.getAttribute("placeholder")).toBe("コネクタを検索");
    const details = browser.document.querySelector<BrowserElement>('button[aria-label="Asana の詳細"]');
    await act(async () => details!.click());
    await waitForText(() => browser.document.body.textContent, "このコネクタに接続するには、Agent Daemon で OAuth を設定してください。");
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
    await click(browser, '[aria-labelledby="mcp-page-title"] button', "編集");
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
    await click(browser, '[aria-labelledby="mcp-page-title"] button', "Edit");
    const field = browser.document.getElementById("mcp-credential")!;
    const description = field.getAttribute("aria-describedby")?.split(" ")
      .map(id => browser.document.getElementById(id)?.textContent).join(" ");
    expect(field.getAttribute("aria-invalid")).toBe("true");
    expect(description).toContain("Enter a Bearer token for this endpoint and account.");
  });
});

test("the Connector settings page renders unreadable list responses as coded problems", async () => {
  await withStore([new Response("Proxy error", { status: 502 })], async browser => {
    await waitForText(() => browser.document.body.textContent, "The address did not return a valid Agent Daemon response.");
    expect(browser.document.querySelector('[role="alert"] button')?.textContent).toBe("Try again");
    expect(browser.document.body.textContent).not.toContain("Proxy error");
  });
});

test("Connector details replace the list in place, keeping the preview visible until the response arrives", async () => {
  const detail = Promise.withResolvers<Response>();
  await withStore([Response.json([official]), detail.promise], async browser => {
    const { document } = browser;
    await waitForText(() => document.body.textContent, official.name);
    await click(browser, 'button[aria-label="Details for Asana"]');
    expect(document.querySelector('[role="dialog"]')).toBeNull();
    expect(document.querySelector("#mcp-app-search")).toBeNull();
    const page = document.querySelector('[role="region"] [aria-labelledby="mcp-page-title"]')!;
    const header = page.querySelector("header")!;
    expect(header.querySelector("h2")?.textContent).toBe(official.name);
    expect(document.activeElement.id).toBe("mcp-page-title");
    expect(header.querySelector("img")?.getAttribute("src")).toStartWith("data:image/svg+xml");
    expect(page.textContent).toContain("Loading Connector details");
    expect(page.textContent).not.toContain("Edit permissions");
    await act(async () => detail.resolve(Response.json(official)));
    await waitForText(() => page.textContent, "Edit permissions");
    expect(page.querySelector("header")).toBe(header);
  });
});

test("Back restores the filtered list, its scroll position and the selected Connector", async () => {
  const offline = { ...official, name: "Editorial Inbox" };
  const requests = await withStore([Response.json([offline, custom]), Response.json(custom)], async browser => {
    const { document } = browser;
    await waitForText(() => document.body.textContent, custom.name);
    const pane = document.querySelector<BrowserElement>('[role="region"]')!;
    const search = document.getElementById("mcp-app-search")!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(browser.HTMLInputElement.prototype, "value")!.set!.call(search, "Editorial");
      search.dispatchEvent(new browser.Event("input", { bubbles: true }));
    });
    expect(pane.textContent).toContain(offline.name);
    await click(browser, "#mcp-connected-only");
    pane.scrollTop = 170;
    const target = `button[aria-label="Details for ${custom.name}"]`;
    await click(browser, target);
    await waitForText(() => pane.textContent, custom.endpoint);
    expect(pane.scrollTop).toBe(0);
    pane.scrollTop = 45;
    await click(browser, "button", "Back to Connectors");
    expect(document.querySelector("input#mcp-app-search")?.getAttribute("value")).toBe("Editorial");
    expect(pane.textContent).not.toContain(offline.name);
    expect(pane.textContent).toContain(custom.name);
    expect(document.activeElement.matches(target)).toBe(true);
    expect(pane.scrollTop).toBe(170);
  });
  expect(requests).toHaveLength(2);
});

test("the plus shortcut authorizes once, refreshes the connected row and keeps Read-only and write tools separate", async () => {
  const app: McpApp = {
    ...official, status: "not_connected",
    official: { serviceId: "asana", category: "Project management", documentationUrl: "https://example.test/docs", authorizationMode: "direct" },
  };
  const connected: McpApp = {
    ...app, status: "connected", connectionCount: 1,
    connections: [{ id: "workspace", status: "connected", account: "My team", identity: null, tools: [
      { name: "list_tasks", readOnly: true }, { name: "create_task", readOnly: false },
    ] }],
  };
  const authorizationUrl = "https://mcp.example/authorize";
  const requests = await withStore([
    Response.json([app]), Response.json(app), Response.json({ id: "attempt", authorizationUrl }),
    Response.json({ status: "connected" }), Response.json([connected]), Response.json(connected),
  ], async (browser, _, opened) => {
    await waitForText(() => browser.document.body.textContent, app.name);
    const shortcut = 'li button[aria-label="Connect to Asana"]';
    await click(browser, shortcut);
    const page = () => browser.document.querySelector('[aria-labelledby="mcp-page-title"]')!;
    await waitForText(() => page().textContent, "My team");
    expect(opened).toEqual([authorizationUrl]);
    expect(page().textContent).not.toContain("list_tasks");
    await click(browser, '[data-slot="collapsible-trigger"]', "Read-only1");
    expect(page().textContent).toContain("list_tasks");
    expect(page().textContent).not.toContain("create_task");
    await click(browser, '[data-slot="collapsible-trigger"]', "May write1");
    expect(page().textContent).toContain("create_task");
    await click(browser, "button", "Back to Connectors");
    await waitForText(() => browser.document.body.textContent, "1 connected");
    expect(browser.document.querySelectorAll(shortcut)).toHaveLength(0);
  });
  expect(requests.filter(request => request.method === "POST")).toHaveLength(1);
});

test("opening the listing shows the provider's website and MCP documentation without starting authorization", async () => {
  const app: McpApp = { ...official, official: { serviceId: "google-drive", category: "Files and documents",
    documentationUrl: "https://developers.google.com/workspace/guides/configure-mcp-servers", authorizationMode: "direct" }, name: "Google Drive" };
  const requests = await withStore([Response.json([app]), Response.json(app)], async (browser, _, opened) => {
    await waitForText(() => browser.document.body.textContent, app.name);
    await click(browser, 'button[aria-label="Details for Google Drive"]');
    await waitForText(() => browser.document.body.textContent, "drive.google.com");
    expect(opened).toEqual([]);
    const info = browser.document.querySelector('[aria-labelledby="mcp-page-title"] section:last-of-type');
    expect(info?.textContent).toContain("Google");
    await click(browser, '[aria-labelledby="mcp-page-title"] a', "drive.google.com");
    await click(browser, '[aria-labelledby="mcp-page-title"] a', "Official MCP documentation");
    expect(opened).toEqual(["https://drive.google.com/", app.official!.documentationUrl]);
  });
  expect(requests.map(request => request.method)).toEqual(["GET", "GET"]);
});

test("the shortcut respects unavailable OAuth setup and never opens a provider for a Custom Connector", async () => {
  const bearer: McpApp = { ...custom, name: "Asana", authentication: "bearer", status: "authorization_required", connectionCount: 0 };
  const requests = await withStore([Response.json([official]), Response.json(official)], async (browser, _, opened) => {
    await waitForText(() => browser.document.body.textContent, official.name);
    await click(browser, 'li button[aria-label="Connect to Asana"]');
    await waitForText(() => browser.document.body.textContent, "Agent Daemon");
    expect(opened).toEqual([]);
  });
  expect(requests.map(request => request.method)).toEqual(["GET", "GET"]);
  await withStore([Response.json([bearer]), Response.json(bearer)], async (browser, _, opened) => {
    await waitForText(() => browser.document.body.textContent, bearer.name);
    await click(browser, 'li button[aria-label="Connect to Asana"]');
    await waitForText(() => browser.document.body.textContent, "Enter a Bearer token for this endpoint and account.");
    expect(browser.document.querySelector('#mcp-credential')).not.toBeNull();
    expect(browser.document.querySelectorAll('[aria-labelledby="mcp-page-title"] a')).toHaveLength(0);
    expect(opened).toEqual([]);
  });
});

test("the Connector settings page renders denied authorization and can start a new attempt", async () => {
  const app: McpApp = {
    ...official, status: "not_connected",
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
    await click(browser, '[aria-labelledby="mcp-page-title"] button', "Connect account");
    const message = "The MCP service denied access.";
    await waitForText(() => browser.document.body.textContent, message);
    expect(browser.document.body.textContent).not.toContain(diagnostic);
    await click(browser, '[aria-labelledby="mcp-page-title"] button', "Try again");
    await waitForText(() => browser.document.querySelector('[aria-labelledby="mcp-page-title"] li h4')?.textContent ?? "", account);
    const controls = browser.document.querySelector(`[aria-labelledby="mcp-page-title"] li [role="group"][aria-label="Manage ${account}"]`);
    expect(controls?.textContent).toContain("Reconnect");
    expect(controls?.textContent).toContain("Disconnect");
    expect(browser.document.body.textContent).not.toContain(message);
  });
  expect(requests.filter(request => request.method === "POST" && request.url === `${daemon}/settings/mcp/${app.id}/authorization`)).toHaveLength(2);
});

test("Reload closes details for a Custom Connector removed while its page is open", async () => {
  const missing = Response.json({ code: "mcp_app_not_found", message: diagnostic }, { status: 404 });
  await withStore([Response.json([custom]), Response.json(custom), missing, Response.json([])], async browser => {
    await waitForText(() => browser.document.body.textContent, custom.name);
    await click(browser, `button[aria-label="Details for ${custom.name}"]`);
    await waitForText(() => browser.document.body.textContent, custom.endpoint);
    await click(browser, '[aria-labelledby="mcp-page-title"] button', "Refresh connection");
    await waitForText(() => browser.document.body.textContent, "This Connector is no longer available.");
    await click(browser, '[aria-labelledby="mcp-page-title"] button', "Reload");
    await waitForText(() => browser.document.body.textContent, "No Connectors configured for this Agent Daemon.");
    expect(browser.document.querySelector('[aria-labelledby="mcp-page-title"]')).toBeNull();
  });
});
