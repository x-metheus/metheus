import { expect, spyOn, test } from "bun:test";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { Window, type HTMLElement as BrowserElement } from "happy-dom";
import { act } from "react";
import { createRoot } from "react-dom/client";
import { ConnectApps } from "../src/components/settings/ConnectApps.tsx";
import { GeneralSettings } from "../src/components/settings/GeneralSettings.tsx";
import type { McpApp } from "../src/lib/agentDaemon.ts";
import { AppearanceProvider } from "../src/lib/appearance.tsx";
import { DisplayLanguageProvider } from "../src/lib/i18n/displayLanguage.tsx";
import type { LocalDaemonController } from "../src/lib/localDaemon.ts";
import type { Shell } from "../src/lib/shell.ts";

const custom: McpApp = {
  id: "custom-fixture", name: "Editorial MCP", description: "Brings together our team notes.",
  endpoint: "https://example.test/mcp", account: null, authentication: "none", hasCredential: false,
  permission: "automatic_review", status: "connected", tools: [],
};
const official: McpApp = {
  ...custom, id: "official-fixture", name: "Asana", description: "Asana tasks from the daemon’s older catalog.",
  endpoint: "https://mcp.asana.com/v2/mcp", authentication: "oauth", status: "unavailable",
  official: { serviceId: "asana", category: "Project management", documentationUrl: "https://developers.asana.com/docs/integrating-with-asanas-mcp-server" },
};
const unexpectedDaemonCall = async () => { throw new Error("Unexpected Agent Daemon call"); };
const local: LocalDaemonController = {
  autostart: false, ready: false, attached: false, checking: false, pairing: false, error: "",
  check: unexpectedDaemonCall, pairLocal: unexpectedDaemonCall, setAutostart: unexpectedDaemonCall,
};

async function waitForText(readText: () => string, text: string) {
  for (let attempt = 0; attempt < 100 && !readText().includes(text); attempt++) {
    await act(async () => { await Bun.sleep(5); });
  }
  expect(readText()).toContain(text);
}

test("changing the Display Language translates official MCP listings while preserving Custom MCP content", async () => {
  const daemon = "https://daemon.example";
  const browser = new Window({ url: "http://127.0.0.1:7322" });
  const mount = browser.document.createElement("div");
  browser.document.body.append(mount);
  const globals = {
    window: browser, document: browser.document, localStorage: browser.localStorage,
    HTMLElement: browser.HTMLElement, Element: browser.Element, Node: browser.Node,
    MutationObserver: browser.MutationObserver, ResizeObserver: browser.ResizeObserver,
    requestAnimationFrame: browser.requestAnimationFrame.bind(browser),
    cancelAnimationFrame: browser.cancelAnimationFrame.bind(browser),
    IS_REACT_ACT_ENVIRONMENT: true,
    __METHEUS_SHELL__: {
      protocol: { version: 1, header: "x-metheus-protocol-version" },
      service: { baseUrl: () => daemon, deviceToken: () => "fixture-pairing" },
    } as Shell,
  };
  const previous = Object.fromEntries(Object.keys(globals).map(key => [key, Reflect.get(globalThis, key)]));
  Object.assign(globalThis, globals);
  const fetcher = spyOn(globalThis, "fetch").mockResolvedValueOnce(Response.json([official, custom]));
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity } } });
  const root = createRoot(mount as unknown as HTMLElement);
  try {
    await act(async () => root.render(
      <DisplayLanguageProvider preferredLanguages={["en"]}>
        <AppearanceProvider><GeneralSettings local={local} /></AppearanceProvider>
        <QueryClientProvider client={client}><ConnectApps baseUrl={daemon} /></QueryClientProvider>
      </DisplayLanguageProvider>,
    ));
    await waitForText(() => browser.document.body.textContent, "Tasks and projects in the workspace selected during authorization.");
    const rows = browser.document.querySelectorAll("section li");
    expect(rows[0]?.textContent).toContain("Project management");
    expect(rows[1]?.textContent).toContain(custom.description);

    const japanese = [...browser.document.querySelectorAll<BrowserElement>('[aria-labelledby="display-language-label"] button')]
      .find(button => button.textContent === "日本語");
    await act(async () => japanese!.click());

    expect(rows[0]?.textContent).toContain("プロジェクト管理");
    expect(rows[0]?.textContent).toContain("認可時に選択したワークスペースのタスクとプロジェクトにアクセスできます。");
    expect(rows[0]?.textContent).toContain(official.name);
    expect(rows[1]?.textContent).toContain(custom.name);
    expect(rows[1]?.textContent).toContain(custom.description);
    expect(browser.document.querySelector('[role="combobox"]')?.textContent).toContain("すべてのカテゴリ");
    expect(browser.document.querySelector('input[type="search"]')?.getAttribute("placeholder")).toBe("アプリを検索");
    expect(browser.document.querySelector('button[aria-label="Asana の詳細"]')).toBeTruthy();
  } finally {
    await act(async () => root.unmount());
    client.clear();
    fetcher.mockRestore();
    Object.assign(globalThis, previous);
    await browser.close();
  }
});
