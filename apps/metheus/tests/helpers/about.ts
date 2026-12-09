import assert from "node:assert/strict";
import { emit } from "@tauri-apps/api/event";
import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { Window, type Element as DomElement, type HTMLElement as DomHTMLElement } from "happy-dom";
import { act } from "react";
import type { BootstrapState, JsonRequest, UpdateState } from "../../src/lib/generated/bindings.ts";

async function exercise(entry: string) {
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
  const download = Promise.withResolvers<void>();
  const verify = Promise.withResolvers<void>();
  const automaticPreferences: boolean[] = [];
  let updates: UpdateState = { activity: { kind: "idle", checked: false }, ready: null };
  async function publishUpdate(state: UpdateState) {
    updates = state;
    await emit("update-state-changed", updates);
  }
  const savedOff = entry === "updates-off";
  if (savedOff) localStorage.setItem("metheus.automaticUpdateChecks", "false");
  const baseUrl = entry === "onboarding" || entry === "menu" || entry === "update" || savedOff ? null : "https://daemon.example";
  mockWindows("main");
  mockIPC((command, payload) => {
    switch (command) {
      case "bootstrap": return {
        paired: baseUrl !== null, baseUrl, connectionGeneration: "0", revokedOrigin: null,
        localDaemon: { baseUrl: "http://127.0.0.1:8765", mode: "manual", managed: false, paired: false },
        preferredLanguages: ["en"], macos: entry === "menu", protocol: { version: 6 }, problem: null, appVersion: "1.2.3",
      } satisfies BootstrapState;
      case "app_update_state": return updates;
      case "set_automatic_update_checks":
        automaticPreferences.push((payload as { enabled: boolean }).enabled);
        return null;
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
        if (entry === "protocol") throw { code: "protocol_version_mismatch", baseUrl, protocolVersion: 7 };
        return entry === "waiting" ? new Promise(() => {}) : "0";
      }
      case "daemon_json_request": {
        const { path } = (payload as { request: JsonRequest }).request;
        const body = path === "/settings" ? {
          active: { provider: "openai", model: "fixture-model", source: "saved" },
          storedCredentials: { openai: true, anthropic: false }, writable: true,
        } : [];
        return { connectionGeneration: "0", status: 200, outcome: { kind: "json", body } };
      }
      case "stream_daemon_events": return new Promise(() => {});
      default: throw new Error(`Unexpected native command ${command}`);
    }
  }, { shouldMockEvents: true });
  const { startApp } = await import("../../src/app.tsx");
  await act(async () => startApp());
  assert.deepEqual(automaticPreferences, [!savedOff]);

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

  if (entry === "menu") {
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

  if (entry === "update" || savedOff) {
    const toggle = await until(() => dialog.querySelector<DomHTMLElement>('[role="switch"]'), "automatic update checks switch");
    const label = document.getElementById(toggle.getAttribute("aria-labelledby") ?? "");
    assert.equal(label?.textContent, "Automatically check for updates");
    assert.equal(toggle.getAttribute("aria-checked"), String(!savedOff));
    if (savedOff) return;
    await act(async () => toggle.click());
    assert.equal(toggle.getAttribute("aria-checked"), "false");
    assert.equal(localStorage.getItem("metheus.automaticUpdateChecks"), "false");
    assert.deepEqual(automaticPreferences, [true, false]);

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
