import { emit } from "@tauri-apps/api/event";
import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { Window } from "happy-dom";
import { act } from "react";
import type { BootstrapState, CancellationHandle, PendingPairingInfo } from "../../src/lib/generated/bindings.ts";

self.onmessage = async ({ data: mode }) => {
  const browser = new Window({ url: "http://127.0.0.1:7322" });
  const root = browser.document.createElement("div");
  root.id = "root";
  browser.document.body.append(root);
  Object.assign(globalThis, {
    window: browser, document: browser.document, localStorage: browser.localStorage,
    HTMLElement: browser.HTMLElement, Element: browser.Element, Node: browser.Node,
    requestAnimationFrame: browser.requestAnimationFrame.bind(browser),
    cancelAnimationFrame: browser.cancelAnimationFrame.bind(browser),
    MutationObserver: browser.MutationObserver,
    getComputedStyle: browser.getComputedStyle.bind(browser),
    IS_REACT_ACT_ENVIRONMENT: true,
  });
  const baseUrl = "https://daemon.example";
  const protocolReady = Promise.withResolvers<string>();
  const notificationBot = { id: "notified", name: "Notification Bot", duties: null, allowAutonomousTaskCreation: false };
  const botNames = { "0": "Previous Bot", "1": "Replacement Bot" } as Record<string, string>;
  let current: BootstrapState = {
    paired: true, baseUrl, connectionGeneration: "0", revokedOrigin: null,
    localDaemon: { baseUrl: "http://127.0.0.1:8765", mode: "manual", managed: false, paired: false },
    preferredLanguages: [mode === "switch" ? "ja" : "en"], macos: false,
    protocol: { version: 6, header: "x-metheus-protocol-version" }, problem: null,
  };
  const opened: string[] = [];
  const cancelled: string[] = [];
  const streams = new Map<string, () => void>();
  const decisions: unknown[] = [];
  const candidate = "https://candidate.example";
  let pending: PendingPairingInfo | undefined;
  mockWindows("main");
  mockIPC((command, payload) => {
    const args = payload as Record<string, unknown>;
    switch (command) {
      case "bootstrap": return current;
      case "pending_pairing_request": return pending ?? null;
      case "resolve_pairing_request": {
        decisions.push(args);
        if (args.id !== pending?.id) throw new Error("Stale pending id");
        pending = undefined;
        if (args.decision === "cancel") return null;
        if (args.decision !== "confirm_switch") throw new Error("Expected explicit confirmation");
        current = { ...current, baseUrl: candidate, connectionGeneration: "1" };
        return current;
      }
      case "set_desktop_tools_enabled":
      case "register_daemon_request": return null;
      case "probe_daemon_protocol": return mode === "notification" ? protocolReady.promise : current.connectionGeneration;
      case "daemon_json_request": {
        const { connectionGeneration } = args.scope as CancellationHandle;
        const bots = [{ id: connectionGeneration, name: botNames[connectionGeneration], duties: null, allowAutonomousTaskCreation: false }];
        if (mode === "notification") bots.push(notificationBot);
        return { connectionGeneration, status: 200, outcome: { kind: "json", body: bots } };
      }
      case "stream_daemon_events": {
        const { connectionGeneration, cancellationId } = args.handle as CancellationHandle;
        if ((args.request as { path: string }).path === "/conversations/events") opened.push(connectionGeneration);
        return new Promise(resolve => streams.set(cancellationId, () => resolve({
          connectionGeneration, status: 200, outcome: { kind: "empty" },
        })));
      }
      case "cancel_daemon_request": {
        const { connectionGeneration, cancellationId } = args.handle as CancellationHandle;
        const stop = streams.get(cancellationId);
        if (stop) cancelled.push(connectionGeneration);
        stop?.();
        return null;
      }
      default: throw new Error(`Unexpected native command ${command}`);
    }
  }, { shouldMockEvents: true });
  const { startApp } = await import("../../src/app.tsx");
  await act(async () => startApp());
  async function waitForWorkspace(generation: string) {
    for (let attempt = 0; attempt < 30; attempt++) {
      const names = root.querySelector("nav")?.textContent;
      if (names?.includes(botNames[generation]!) && opened.includes(generation)) return names;
      await act(async () => Bun.sleep(10));
    }
    return root.querySelector("nav")?.textContent;
  }
  if (mode === "notification") {
    const workspaceBeforeClick = Boolean(root.querySelector("nav"));
    await act(async () => emit("device-notification-opened", { bot: notificationBot.id, requestId: "request", toolId: null }));
    await act(async () => protocolReady.resolve("0"));
    await waitForWorkspace("0");
    postMessage({ workspaceBeforeClick, selected: root.querySelector('nav [aria-current="page"]')?.textContent });
    return;
  }
  const before = await waitForWorkspace("0");
  if (mode === "switch") {
    const offer = async (id: string) => {
      await act(async () => {
        pending = { id, serviceUrl: candidate, connectionGeneration: "0", requiresConfirmation: true };
        await emit("pairing-request-available");
      });
      return browser.document.querySelector('[role="alertdialog"]');
    };
    const first = await offer("cancel-link");
    const description = first?.textContent;
    const beforeCancel = decisions.slice();
    await act(async () => first?.querySelector("button")?.click());
    const afterCancel = root.querySelector("nav")?.textContent;
    const second = await offer("confirm-link");
    const beforeConfirm = decisions.slice();
    await act(async () => second?.querySelectorAll("button")[1]?.click());
    const afterConfirm = await waitForWorkspace("1");
    postMessage({ description, beforeCancel, afterCancel, beforeConfirm, afterConfirm, decisions });
    return;
  }
  await act(async () => {
    current = { ...current, connectionGeneration: "1" };
    await emit("connection-changed", current);
  });
  const after = await waitForWorkspace("1");
  postMessage({ before, after, opened, cancelled: [...new Set(cancelled)] });
};
