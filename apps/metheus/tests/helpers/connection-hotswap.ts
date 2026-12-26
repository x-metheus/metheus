import { emit } from "@tauri-apps/api/event";
import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { Window } from "happy-dom";
import { act } from "react";
import type { BootstrapState, CancellationHandle, DaemonHealthObservation, LocalReadiness, PendingPairingInfo } from "../../src/lib/generated/bindings.ts";
import { fixtureDaemonInstanceId, nativeDefaults } from "./native-defaults.ts";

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
    DOMRect: browser.DOMRect, MutationObserver: browser.MutationObserver,
    IntersectionObserver: browser.IntersectionObserver, matchMedia: browser.matchMedia.bind(browser),
    getComputedStyle: browser.getComputedStyle.bind(browser),
    IS_REACT_ACT_ENVIRONMENT: true,
  });
  const baseUrl = "https://daemon.example";
  const health = (connectionGeneration: string): DaemonHealthObservation => ({
    connectionGeneration, protocolVersion: 9, instanceId: fixtureDaemonInstanceId,
  });
  const protocolReady = Promise.withResolvers<DaemonHealthObservation>();
  const notificationBot = { id: "notified", name: "Notification Bot", duties: null, allowAutonomousTaskCreation: false };
  const botNames = { "0": "Previous Bot", "1": "Replacement Bot" } as Record<string, string>;
  let current: BootstrapState = {
    appVersion: "0.1.0",
    paired: true, baseUrl, connectionGeneration: "0", revokedOrigin: null,
    localDaemon: { baseUrl: "http://127.0.0.1:8765", mode: "manual", managed: false, paired: false },
    preferredLanguages: [mode === "switch" ? "ja" : "en"], macos: false,
    protocol: { version: 9 }, problem: null,
  };
  const opened: string[] = [];
  const cancelled: string[] = [];
  const streams = new Map<string, () => void>();
  const decisions: unknown[] = [];
  const candidate = "https://candidate.example";
  const pairingReady = Promise.withResolvers<BootstrapState | null>();
  const localExchangeReady = Promise.withResolvers<void>();
  const localReady = Promise.withResolvers<LocalReadiness>();
  const localCodeReady = Promise.withResolvers<void>();
  const localCalls: { command: string; args: unknown }[] = [];
  const liveLink = mode === "onboarding-live-link";
  const liveExchange = mode === "onboarding-live-exchange";
  let pending: PendingPairingInfo | undefined;
  if (liveLink || liveExchange || mode === "onboarding-link" || mode === "onboarding-local") current = { ...current, paired: false, baseUrl: null };
  const recovering = mode === "invalid-connection" || mode === "locked-connection";
  const invalid = { code: "shell_saved_connection_invalid", message: "Invalid connection" } as const;
  if (recovering) {
    current = { ...current, paired: false, baseUrl: null, problem: mode === "locked-connection"
      ? { code: "shell_keychain_unavailable", message: "Locked" } : invalid };
  }
  if (mode === "onboarding-link") {
    pending = { id: "startup-link", serviceUrl: candidate, connectionGeneration: "0", requiresConfirmation: false };
  }
  mockWindows("main");
  mockIPC((command, payload) => {
    const args = payload as Record<string, unknown>;
    switch (command) {
      case "bootstrap": return current;
      case "retry_connection_load": {
        decisions.push(args.action);
        if (args.action === "reload" && mode === "locked-connection") {
          current = { ...current, problem: invalid };
          throw invalid;
        }
        if (args.action !== "reset_invalid" || current.problem !== invalid) throw current.problem;
        current = { ...current, problem: null, connectionGeneration: "1" };
        return current;
      }
      case "pair_remote_connection": {
        decisions.push(args.connectionGeneration);
        if (!recovering || args.connectionGeneration !== "1") throw new Error("Stale pairing");
        current = { ...current, paired: true, baseUrl, connectionGeneration: "2" };
        return current;
      }
      case "pending_pairing_request": return pending ?? null;
      case "resolve_pairing_request": {
        decisions.push(args);
        if (args.id !== pending?.id) throw new Error("Stale pending id");
        pending = undefined;
        if (args.decision === "cancel") return null;
        if ((mode === "onboarding-link" || liveLink || liveExchange) && args.decision === "pair") return pairingReady.promise;
        if (args.decision !== "confirm_switch") throw new Error("Expected explicit confirmation");
        current = { ...current, baseUrl: candidate, connectionGeneration: "1" };
        return current;
      }
      case "set_local_daemon_mode": {
        localCalls.push({ command, args });
        if (liveLink || liveExchange) return null;
        if (mode !== "onboarding-local" || args.mode !== "app-bound") throw new Error("Unexpected mode write");
        current = { ...current, localDaemon: { ...current.localDaemon, mode: "app-bound" } };
        if (localCalls.length === 1) throw { code: "shell_local_login_autostart_failed", message: "Native autostart diagnostic" };
        return null;
      }
      case "ensure_local_daemon":
        if (args.connectionGeneration === "0") localCalls.push({ command, args });
        if (liveLink || liveExchange) return { attached: false, managed: true, protocolVersion: 9 };
        if (mode !== "onboarding-local") throw new Error("Unexpected daemon check");
        return localReady.promise;
      case "local_daemon_pairing_code": {
        localCalls.push({ command, args });
        const code = { serviceUrl: current.localDaemon.baseUrl, code: "local-fixture", localInstanceId: "local-instance" };
        return liveLink ? localCodeReady.promise.then(() => code) : code;
      }
      case "pair_local_connection":
        localCalls.push({ command, args });
        if (liveExchange) return localExchangeReady.promise.then(() => {
          if (pending) throw { code: "shell_connection_changed", message: "Live link took precedence" };
          throw new Error("Expected a live link before completing the manual exchange");
        });
        current = { ...current, paired: true, baseUrl: current.localDaemon.baseUrl, connectionGeneration: "1",
          localDaemon: { ...current.localDaemon, paired: true, managed: true } };
        return current;
      case "probe_daemon_protocol": return mode === "notification" ? protocolReady.promise : health(current.connectionGeneration);
      case "daemon_json_request": {
        const { connectionGeneration } = args.scope as CancellationHandle;
        const { path } = args.request as { path: string };
        if (path === "/spaces" || path === "/bot-deletions") return {
          connectionGeneration, status: 200, outcome: { kind: "json", body: [] },
        };
        if (path === "/settings") return {
          connectionGeneration, status: 200, outcome: { kind: "json", body: {
            active: { provider: "openai", model: "fixture-model", source: "environment" },
            writable: false, storedCredentials: { openai: false, anthropic: false },
          } },
        };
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
      default: return nativeDefaults(command);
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
  const start = () => [...root.querySelectorAll("button")].find(button => button.textContent?.trim() === "Start and pair local Agent Daemon");
  if (recovering) {
    const { connectionState, pairRemoteService } = await import("../../src/lib/pairing.ts");
    const remove = "Remove saved connection";
    const click = async (label: string, scope = "") => {
      const parent = scope ? browser.document.querySelector(scope) : root;
      const button = [...parent?.querySelectorAll("button") ?? []].find(button => button.textContent?.trim() === label);
      if (!button) throw new Error(`Missing ${label}`);
      await act(async () => button.click());
    };
    const controlsBlocked = !start();
    if (mode === "locked-connection") {
      if (root.textContent.includes(remove)) throw new Error("Reset offered for a locked keychain");
      await click("Try again");
    }
    await click(remove);
    await click("Cancel", '[role="alertdialog"]');
    const afterCancel = decisions.slice();
    await click(remove);
    await click(remove, '[role="alertdialog"]');
    const controlsReady = Boolean(start());
    const request = { serviceUrl: baseUrl, code: "fixture" };
    await act(async () => pairRemoteService(request, "0"));
    await act(async () => pairRemoteService(request, connectionState().connectionGeneration));
    postMessage({ controlsBlocked, afterCancel, controlsReady, decisions, paired: connectionState().paired });
    return;
  }
  if (liveExchange) {
    await act(async () => start()?.click());
    const exchangeStarted = localCalls.some(call => call.command === "pair_local_connection");
    await act(async () => {
      pending = { id: "mid-exchange-link", serviceUrl: candidate, connectionGeneration: "0", requiresConfirmation: false };
      await emit("pairing-request-available");
    });
    const decisionsBeforeExchange = decisions.slice();
    await act(async () => localExchangeReady.resolve());
    const progress = root.querySelector('[role="status"]')?.textContent?.trim();
    await act(async () => {
      current = { ...current, paired: true, baseUrl: candidate, connectionGeneration: "1" };
      pairingReady.resolve(current);
    });
    const workspace = await waitForWorkspace("1");
    const { connectionState } = await import("../../src/lib/pairing.ts");
    postMessage({ exchangeStarted, decisionsBeforeExchange, decisions, progress, workspace,
      pairedHost: connectionState().paired && new URL(connectionState().serviceUrl).host === new URL(candidate).host,
      pairingProblem: connectionState().problem,
    });
    return;
  }
  if (liveLink) {
    await act(async () => start()?.click());
    await act(async () => {
      pending = { id: "live-link", serviceUrl: candidate, connectionGeneration: "0", requiresConfirmation: false };
      await emit("pairing-request-available");
    });
    await act(async () => pairingReady.reject({ code: "pairing_code_rejected", field: "code", message: "Native diagnostic" }));
    await act(async () => localCodeReady.resolve());
    postMessage({ localCommands: localCalls.map(call => call.command), decisions,
      error: root.querySelector('#pairing-code-error')?.textContent,
    });
    return;
  }
  if (mode === "onboarding-local") {
    const appBound = [...root.querySelectorAll("button")].find(button => button.textContent?.startsWith("Run with app"));
    const warning = appBound?.textContent;
    await act(async () => appBound?.click());
    const beforeSubmit = localCalls.slice();
    await act(async () => start()?.click());
    const modeError = root.querySelector('[role="alert"]')?.textContent;
    const selected = appBound?.getAttribute("aria-pressed");
    const beforeRetry = localCalls.slice();
    await act(async () => start()?.click());
    const progress = root.querySelector('[role="status"]:not([aria-hidden="true"])')?.textContent?.trim();
    await act(async () => localReady.resolve({ attached: true, managed: true, protocolVersion: 9 }));
    const workspace = await waitForWorkspace("1");
    postMessage({ warning, beforeSubmit, modeError, selected, beforeRetry, progress, workspace, localCalls,
      sameWindow: browser.document.getElementById("root") === root,
      stepOneVisible: Boolean(root.querySelector('[role="tab"]')),
    });
    return;
  }
  if (mode === "onboarding-link") {
    const progress = root.querySelector('[role="status"]')?.textContent?.trim();
    const pairingControlsVisible = Boolean(root.querySelector('[role="tab"]'));
    await act(async () => pairingReady.reject({
      code: "shell_daemon_certificate_untrusted", message: "Native TLS diagnostic",
    }));
    postMessage({ progress, pairingControlsVisible, decisions, localCalls,
      selected: root.querySelector('[role="tab"][aria-selected="true"]')?.textContent?.trim(),
      error: root.querySelector('[role="alert"]')?.textContent,
      address: root.querySelector('input[type="url"]')?.getAttribute("value"),
    });
    return;
  }
  if (mode === "notification") {
    const workspaceBeforeClick = Boolean(root.querySelector("nav"));
    await act(async () => emit("device-notification-opened", { scope: { expectedOrigin: baseUrl, connectionGeneration: "0" }, bot: notificationBot.id, requestId: "request", destination: "conversation" }));
    await act(async () => protocolReady.resolve(health("0")));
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
