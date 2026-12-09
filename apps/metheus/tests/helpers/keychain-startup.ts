import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { Window } from "happy-dom";
import { act } from "react";
import type { BootstrapState } from "../../src/lib/generated/bindings.ts";

// A startup needs fresh module state because the app retains its connection for its lifetime.
self.onmessage = async ({ data: error }) => {
  const browser = new Window({ url: "http://127.0.0.1:7322" });
  const container = browser.document.createElement("div");
  container.id = "root";
  browser.document.body.append(container);
  Object.assign(globalThis, {
    window: browser, document: browser.document, localStorage: browser.localStorage,
    HTMLElement: browser.HTMLElement, Element: browser.Element, Node: browser.Node,
    requestAnimationFrame: browser.requestAnimationFrame.bind(browser),
    cancelAnimationFrame: browser.cancelAnimationFrame.bind(browser),
    MutationObserver: browser.MutationObserver,
    IS_REACT_ACT_ENVIRONMENT: true,
  });
  mockWindows("main");
  mockIPC(command => {
    if (command === "bootstrap") return {
      appVersion: "0.1.0",
      paired: false, baseUrl: null, connectionGeneration: "0", revokedOrigin: null,
      localDaemon: { baseUrl: "http://127.0.0.1:8765", mode: "manual", managed: false, paired: false },
      preferredLanguages: ["ja"], macos: false,
      protocol: { version: 7 }, problem: error,
    } satisfies BootstrapState;
    if (["set_automatic_update_checks", "set_desktop_tools_enabled", "pending_pairing_request", "set_native_display_language"].includes(command)) return null;
    throw new Error(`Unexpected startup command ${command}`);
  }, { shouldMockEvents: true });
  const { startApp } = await import("../../src/app.tsx");
  await act(async () => startApp());
  const notice = browser.document.querySelector('[role="alert"]');
  const details = notice?.querySelector("details");
  const summary = details?.querySelector("summary");
  const initial = { message: notice?.textContent, expanded: details?.open, summary: summary?.textContent };
  await act(async () => summary?.click());
  postMessage({ initial, expanded: details?.open, detail: details?.querySelector("blockquote")?.textContent });
};
