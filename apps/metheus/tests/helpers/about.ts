import assert from "node:assert/strict";
import { emit } from "@tauri-apps/api/event";
import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { Window } from "happy-dom";
import { act } from "react";
import type { BootstrapState, ConnectionScope, JsonRequest } from "../../src/lib/generated/bindings.ts";

type Entry = "onboarding" | "waiting" | "protocol" | "settings" | "local" | "menu" | "switch";

async function exercise(entry: Entry) {
  const browser = new Window({ url: "http://127.0.0.1:7322" });
  const { document } = browser;
  const root = document.createElement("div");
  root.id = "root";
  document.body.append(root);
  Object.assign(globalThis, {
    window: browser, document, localStorage: browser.localStorage,
    HTMLElement: browser.HTMLElement, Element: browser.Element, Node: browser.Node, NodeFilter: browser.NodeFilter,
    requestAnimationFrame: browser.requestAnimationFrame.bind(browser),
    cancelAnimationFrame: browser.cancelAnimationFrame.bind(browser),
    ResizeObserver: browser.ResizeObserver, MutationObserver: browser.MutationObserver,
    getComputedStyle: browser.getComputedStyle.bind(browser),
    IS_REACT_ACT_ENVIRONMENT: true,
  });
  const localUrl = "http://127.0.0.1:8765";
  const baseUrl = entry === "onboarding" || entry === "menu" ? null : entry === "local" ? localUrl : "https://daemon.example";
  const bootstrap: BootstrapState = {
    paired: baseUrl !== null, baseUrl, connectionGeneration: "0", revokedOrigin: null,
    localDaemon: { baseUrl: localUrl, mode: "manual", managed: false, paired: entry === "local" },
    preferredLanguages: ["en"], macos: entry === "menu" || entry === "local" || entry === "switch",
    protocol: { version: 7 }, problem: null, appVersion: "1.2.3",
  };
  let oldRequestStarted = false;
  const { promise: oldResponse, resolve: finishOldResponse } = Promise.withResolvers<void>();
  const diagnostics = (buildVersion: string, connectionGeneration: string) => ({
    connectionGeneration, status: 200, outcome: { kind: "json", body: {
      buildVersion, protocolVersion: 7, os: "linux", osVersion: "6.12.1", arch: "x86_64",
      uptimeSeconds: 12, recentErrors: [], lastPanic: null,
    } },
  });
  mockWindows("main");
  mockIPC((command, payload) => {
    switch (command) {
      case "bootstrap": return { ...bootstrap };
      case "set_application_menu_labels":
      case "pending_pairing_request":
      case "register_daemon_request":
      case "cancel_daemon_request":
      case "set_desktop_tools_enabled": return null;
      case "probe_daemon_protocol": {
        if (entry === "protocol") throw { code: "protocol_version_mismatch", baseUrl, protocolVersion: 8 };
        return entry === "waiting" ? new Promise(() => {}) : bootstrap.connectionGeneration;
      }
      case "daemon_json_request": {
        const { request, scope } = payload as { request: JsonRequest; scope: ConnectionScope };
        if (request.path === "/diagnostics") {
          assert.equal(request.method, "GET");
          assert.deepEqual(scope, { expectedOrigin: baseUrl, connectionGeneration: bootstrap.connectionGeneration });
          assert.notEqual(entry, "protocol", "the known incompatible Agent Daemon has no diagnostics contract");
          if (entry === "waiting") throw { code: "shell_daemon_unreachable", message: "private transport detail" };
          if (entry === "switch" && scope.connectionGeneration === "0") {
            oldRequestStarted = true;
            return oldResponse.then(() => diagnostics("1.0.0", scope.connectionGeneration));
          }
          return diagnostics(entry === "local" ? "2.3.4" : "3.4.5", scope.connectionGeneration);
        }
        const body = request.path === "/settings" ? {
          active: { provider: "openai", model: "fixture-model", source: "saved" },
          storedCredentials: { openai: true, anthropic: false }, writable: true,
        } : [];
        return { connectionGeneration: scope.connectionGeneration, status: 200, outcome: { kind: "json", body } };
      }
      case "stream_daemon_events": return new Promise(() => {});
      default: throw new Error(`Unexpected native command ${command}`);
    }
  }, { shouldMockEvents: true });
  const { startApp } = await import("../../src/app.tsx");
  await act(async () => startApp());

  async function until<T>(find: () => T | null | undefined, description: string): Promise<T> {
    for (let attempt = 0; attempt < 100; attempt++) {
      const result = find();
      if (result) return result;
      await act(async () => Bun.sleep(5));
    }
    throw new Error(`Missing ${description}. Visible text: ${document.body.textContent}`);
  }

  async function click(label: string, container = document.body) {
    const button = await until(() => [...container.querySelectorAll("button")]
      .find(button => (button.getAttribute("aria-label") ?? button.textContent?.trim()) === label), label);
    await act(async () => { button.focus(); button.click(); });
  }

  if (entry === "menu" || entry === "local" || entry === "switch") {
    await act(async () => emit("about-requested"));
  } else if (entry === "settings") {
    await click("Settings");
    await click("About");
    await click("Open About");
  } else {
    const pageText = entry === "protocol" ? "Update Metheus" : entry === "waiting" ? "Checking the Agent Daemon" : "Connect to an Agent Daemon";
    await until(() => root.textContent?.includes(pageText) || undefined, pageText);
    await click("About");
  }
  const dialog = await until(() => [...document.querySelectorAll('[role="dialog"]')]
    .find(candidate => candidate.querySelector("h2")?.textContent === "About Metheus"), "About dialog");
  assert.match(dialog.textContent ?? "", /App version 1\.2\.3/);
  if (entry === "switch") {
    await until(() => oldRequestStarted || undefined, "diagnostics request from the previous pairing");
    bootstrap.connectionGeneration = "1";
    await act(async () => emit("connection-changed", { ...bootstrap }));
  }
  const daemonVersion = {
    onboarding: "device_pairing_required", menu: "device_pairing_required", protocol: "protocol_version_mismatch",
    waiting: "shell_daemon_unreachable", settings: "Agent Daemon version 3.4.5", local: "Agent Daemon version 2.3.4",
    switch: "Agent Daemon version 3.4.5",
  }[entry];
  await until(() => dialog.textContent?.includes(daemonVersion) || undefined, daemonVersion);
  if (entry === "switch") {
    await act(async () => finishOldResponse());
    assert.match(dialog.textContent ?? "", /Agent Daemon version 3\.4\.5/);
    assert.doesNotMatch(dialog.textContent ?? "", /Agent Daemon version 1\.0\.0/);
  }
  assert.doesNotMatch(dialog.textContent ?? "", /private transport detail/);

  if (entry === "settings") {
    const focused = await until(() => dialog.contains(document.activeElement) ? document.activeElement : null, "focus in About");
    await act(async () => {
      focused.dispatchEvent(new browser.KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
    await until(() => !dialog.isConnected || undefined, "About dialog to close");
    assert.ok(document.querySelector('[role="dialog"] [role="region"][aria-label="About"]'), "About section is still open");
  }
}

self.onmessage = async ({ data: entry }) => {
  try {
    await exercise(entry);
    postMessage({});
  } catch (error) {
    postMessage({ error: error instanceof Error ? error.stack : String(error) });
  }
};
