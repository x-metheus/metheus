import assert from "node:assert/strict";
import { emit } from "@tauri-apps/api/event";
import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { Window, type Element as DomElement, type HTMLElement as DomHTMLElement } from "happy-dom";
import { act } from "react";
import type { BootstrapState, ConnectionScope, JsonRequest, UpdateState } from "../../src/lib/generated/bindings.ts";

type Entry = "onboarding" | "waiting" | "protocol" | "settings" | "local" | "menu" | "switch" | "update";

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
  const baseUrl = entry === "onboarding" || entry === "menu" || entry === "update" ? null : entry === "local" ? localUrl : "https://daemon.example";
  const bootstrap: BootstrapState = {
    paired: baseUrl !== null, baseUrl, connectionGeneration: "0", revokedOrigin: null,
    localDaemon: { baseUrl: localUrl, mode: "manual", managed: false, paired: entry === "local" },
    preferredLanguages: ["en"], macos: entry === "menu" || entry === "local" || entry === "switch",
    protocol: { version: 7 }, problem: null, appVersion: "1.2.3",
  };
  const copied: string[] = [];
  const opened: unknown[] = [];
  let requestedProviders = false;
  Object.defineProperty(browser.navigator, "clipboard", { value: {
    write: async ([item]: ClipboardItem[]) => { copied.push(await (await item!.getType("text/plain")).text()); },
  } });
  let oldRequests = 0;
  const { promise: oldResponse, resolve: finishOldResponse } = Promise.withResolvers<void>();
  const diagnostics = (buildVersion: string, connectionGeneration: string) => ({
    connectionGeneration, status: 200, outcome: { kind: "json", body: {
      buildVersion, protocolVersion: 7, os: "linux", osVersion: "6.12.1", arch: "x86_64",
      uptimeSeconds: 12, recentErrors: [], lastPanic: null,
    } },
  });
  const download = Promise.withResolvers<void>();
  const verify = Promise.withResolvers<void>();
  let updates: UpdateState = { activity: { kind: "idle", checked: false }, ready: null };
  async function publishUpdate(state: UpdateState) {
    updates = state;
    await emit("update-state-changed", updates);
  }
  mockWindows("main");
  mockIPC((command, payload) => {
    switch (command) {
      case "bootstrap": return { ...bootstrap };
      case "app_update_state": return updates;
      case "desktop_diagnostics": return {
        appVersion: "1.2.3", protocolVersion: 7, os: "macos", osVersion: "15.3", arch: "aarch64",
        recentErrors: [], lastPanic: null,
      };
      case "open_log_folder": opened.push((payload as { folder: unknown }).folder); return null;
      case "check_for_app_update": return (async () => {
        const { ready } = updates;
        await publishUpdate({ activity: { kind: "checking" }, ready });
        if (ready) {
          const error = { code: "shell_update_check_failed", message: "fixture check error" } as const;
          await publishUpdate({ activity: { kind: "error", error }, ready });
          throw error;
        }
        await download.promise;
        await publishUpdate({ activity: { kind: "downloading", version: "2.0.0" }, ready: null });
        await verify.promise;
        await publishUpdate({ activity: { kind: "idle", checked: true }, ready: { version: "2.0.0", protocolVersion: 7 } });
        return null;
      })();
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
            oldRequests++;
            return oldResponse.then(() => diagnostics("1.0.0", scope.connectionGeneration));
          }
          return diagnostics(entry === "local" ? "2.3.4" : "3.4.5", scope.connectionGeneration);
        }
        if (request.path === "/settings/providers") requestedProviders = true;
        const body = request.path === "/settings/providers" ? {
          configurations: [{ name: "private provider", model: "private model", baseUrl: "https://private.example" }],
          currentId: null,
        } : request.path === "/settings" ? {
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

  async function click(label: string, container: DomElement = document.body) {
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
    if (entry === "protocol") {
      await click("Copy diagnostics");
      const report = await until(() => copied[0], "protocol block diagnostics on the clipboard");
      assert.match(report, /App version: 1\.2\.3/);
      assert.match(report, /Agent Daemon\nunavailable: protocol_version_mismatch\nProtocol version \(\/health\): 8/);
      assert.doesNotMatch(report, /daemon\.example|Build version:/);
    }
    await click("About");
  }
  const dialog = await until(() => [...document.querySelectorAll('[role="dialog"]')]
    .find(candidate => candidate.querySelector("h2")?.textContent === "About Metheus"), "About dialog");
  assert.match(dialog.textContent ?? "", /App version 1\.2\.3/);
  if (entry === "switch") {
    await until(() => oldRequests === 1 || undefined, "version request from the previous pairing");
    await click("Copy diagnostics", dialog);
    await until(() => oldRequests === 2 || undefined, "report request from the previous pairing");
    bootstrap.connectionGeneration = "1";
    await act(async () => emit("connection-changed", { ...bootstrap }));
  }
  const daemonVersion = {
    onboarding: "device_pairing_required", menu: "device_pairing_required", protocol: "protocol_version_mismatch",
    waiting: "shell_daemon_unreachable", settings: "Agent Daemon version 3.4.5", local: "Agent Daemon version 2.3.4",
    switch: "Agent Daemon version 3.4.5", update: "device_pairing_required",
  }[entry];
  await until(() => dialog.textContent?.includes(daemonVersion) || undefined, daemonVersion);
  if (entry === "switch") {
    await act(async () => finishOldResponse());
    assert.match(dialog.textContent ?? "", /Agent Daemon version 3\.4\.5/);
    assert.doesNotMatch(dialog.textContent ?? "", /Agent Daemon version 1\.0\.0/);
    assert.equal(copied.length, 0);
    await click("Copy diagnostics", dialog);
    const report = await until(() => copied[0], "diagnostics for the current pairing");
    assert.match(report, /Build version: 3\.4\.5/);
  }
  assert.doesNotMatch(dialog.textContent ?? "", /private transport detail/);

  if (entry === "update") {
    await click("Check for updates", dialog);
    await until(() => dialog.textContent?.includes("Checking for updates…") || undefined, "checking status");
    assert.ok([...dialog.querySelectorAll("button")].find(button => button.textContent === "Check for updates")?.disabled);
    await act(async () => download.resolve());
    await until(() => dialog.textContent?.includes("Downloading Metheus 2.0.0…") || undefined, "downloading status");
    await act(async () => verify.resolve());
    await until(() => dialog.textContent?.includes("Metheus 2.0.0 is ready") || undefined, "ready status");
    assert.equal([...dialog.querySelectorAll("button")].find(button => button.textContent === "Check for updates")?.disabled, false);

    await click("Check for updates", dialog);
    const alert = await until(() => dialog.querySelector('[role="alert"]'), "coded update error");
    assert.match(alert.textContent ?? "", /Could not check for a Metheus update/);
    assert.match(dialog.textContent ?? "", /Metheus 2\.0\.0 is ready/);
    assert.doesNotMatch(dialog.textContent ?? "", /fixture check error/);
  }

  if (entry === "local" || entry === "settings") {
    await click("Open log folder", dialog);
    assert.deepEqual(opened, [{ kind: "app" }]);
    if (entry === "local") {
      await click("Open local Agent Daemon log folder", dialog);
      assert.deepEqual(opened[1], { kind: "local-daemon", connectionGeneration: "0" });
    } else {
      assert.match(dialog.textContent ?? "", /Remote Agent Daemon logs are on the daemon host/);
      assert.doesNotMatch(dialog.textContent ?? "", /Open local Agent Daemon log folder/);
    }
  }
  if (entry === "settings") {
    await click("Copy diagnostics", dialog);
    const report = await until(() => copied[0], "remote diagnostics on the clipboard");
    assert.match(report, /Connection: remote/);
    assert.match(report, /Build version: 3\.4\.5/);
    assert.doesNotMatch(report, /Provider types:|daemon\.example/);
    assert.equal(requestedProviders, false);
    const checkbox = await until(() => dialog.querySelector<DomHTMLElement>('[role="checkbox"]:not([aria-disabled="true"])'), "enabled provider type checkbox");
    assert.equal(checkbox.getAttribute("aria-label"), "Include provider type");
    assert.equal(checkbox.getAttribute("aria-checked"), "false");
    const label = checkbox.closest("label");
    assert.ok(label instanceof browser.HTMLElement);
    await act(async () => { label.click(); });
    assert.equal(checkbox.getAttribute("aria-checked"), "true");
    await click("Copy diagnostics", dialog);
    const reportWithProviders = await until(() => copied[1], "diagnostics with provider kinds on the clipboard");
    assert.match(reportWithProviders, /Provider types: openai, openai-compatible/);
    assert.doesNotMatch(reportWithProviders, /fixture-model|private provider|private model|private\.example/);
    const focused = await until(() => dialog.contains(document.activeElement) ? document.activeElement : null, "focus in About");
    await act(async () => {
      focused.dispatchEvent(new browser.KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
    await until(() => !dialog.isConnected || undefined, "About dialog to close");
    assert.ok(document.querySelector('[role="dialog"] [role="region"][aria-label="About"]'), "About section is still open");
    await click("Open About");
    const reopened = await until(() => document.querySelector('[role="checkbox"]'), "provider type checkbox after reopening");
    assert.equal(reopened.getAttribute("aria-checked"), "false");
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
