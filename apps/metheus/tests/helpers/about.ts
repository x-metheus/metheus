import assert from "node:assert/strict";
import { emit } from "@tauri-apps/api/event";
import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { Window, type Element as DomElement, type HTMLElement as DomHTMLElement } from "happy-dom";
import { act } from "react";
import type { BootstrapState, ConnectionScope, JsonRequest, UpdateState } from "../../src/lib/generated/bindings.ts";

type Entry = "onboarding" | "waiting" | "protocol" | "settings" | "local" | "menu" | "switch" | "update" | "updates-off"
  | "banner" | "banner-restored" | "banner-invalidated" | "about-install-error"
  | "banner-remote-mismatch" | "banner-remote-matching" | "banner-remote-missing" | "banner-local"
  | "protocol-update-mismatch" | "protocol-update-matching" | "protocol-update-missing" | "protocol-update-check";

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
  const savedOff = entry === "updates-off";
  if (savedOff) localStorage.setItem("metheus.automaticUpdateChecks", "false");
  const localUrl = "http://127.0.0.1:8765";
  const remote = ["waiting", "protocol", "settings", "switch"].includes(entry)
    || entry.startsWith("banner-remote-") || entry.startsWith("protocol-update-");
  const local = entry === "local" || entry === "banner-local";
  const baseUrl = local ? localUrl : remote ? "https://daemon.example" : null;
  const bootstrap: BootstrapState = {
    paired: baseUrl !== null, baseUrl, connectionGeneration: "0", revokedOrigin: null,
    localDaemon: { baseUrl: localUrl, mode: "manual", managed: false, paired: local },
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
  const download = Promise.withResolvers<void>();
  const verify = Promise.withResolvers<void>();
  const newHealth = Promise.withResolvers<string>();
  let newHealthStarted = false;
  const automaticPreferences: boolean[] = [];
  let updates: UpdateState = { activity: { kind: "idle", checked: false }, ready: null };
  async function publishUpdate(state: UpdateState) {
    updates = state;
    await emit("update-state-changed", updates);
  }
  const installRequests: unknown[] = [];
  const expectedInstall = {
    version: "2.0.0",
    confirmation: {
      title: "Install and restart",
      message: "Metheus and the local Agent Daemon will restart. Work in progress will be interrupted.",
      manualMessage: "In manual mode, you must start the Agent Daemon again after the update.",
      cancel: "Cancel",
    },
  };
  function expectedInstallWithWarning(warning: string) {
    return {
      ...expectedInstall,
      confirmation: { ...expectedInstall.confirmation, message: `${warning}\n\n${expectedInstall.confirmation.message}` },
    };
  }
  const browserRequests: unknown[] = [];
  let diagnosticsRequests = 0;
  const readyV2 = { version: "2.0.0", protocolVersion: 7 };
  const readyV3 = { version: "3.0.0", protocolVersion: 8 };
  if (entry === "banner-restored") browser.localStorage.setItem("metheus.dismissedUpdateVersion", readyV2.version);
  if (["banner-restored", "banner-invalidated", "about-install-error"].includes(entry)) {
    updates = { activity: { kind: "idle", checked: false }, ready: readyV2 };
  }
  mockWindows("main");
  mockIPC((command, payload) => {
    switch (command) {
      case "bootstrap": return { ...bootstrap };
      case "app_update_state": return updates;
      case "install_update": {
        installRequests.push(payload);
        if (entry === "about-install-error") throw { code: "shell_update_install_failed", message: "fixture install error" };
        if (entry !== "banner-invalidated") return null;
        return (async () => {
          await publishUpdate({ activity: { kind: "idle", checked: false }, ready: null });
          throw { code: "shell_update_unavailable", message: "fixture install error" };
        })();
      }
      case "open_browser": browserRequests.push(payload); return null;
      case "set_automatic_update_checks":
        automaticPreferences.push((payload as { enabled: boolean }).enabled);
        return null;
      case "check_for_app_update": return (async () => {
        if (entry === "protocol-update-check") {
          await publishUpdate({ activity: { kind: "idle", checked: true }, ready: readyV2 });
          return null;
        }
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
      case "ensure_local_daemon": return entry === "banner-local" ? { attached: true, managed: false, protocolVersion: null } : null;
      case "probe_daemon_protocol": {
        if (entry === "protocol" || entry.startsWith("protocol-update-")) throw { code: "protocol_version_mismatch", baseUrl, protocolVersion: 8 };
        if (entry === "banner-remote-mismatch" && bootstrap.connectionGeneration === "1") {
          newHealthStarted = true;
          return newHealth.promise;
        }
        return entry === "waiting" ? new Promise(() => {}) : bootstrap.connectionGeneration;
      }
      case "daemon_json_request": {
        const { request, scope } = payload as { request: JsonRequest; scope: ConnectionScope };
        if (request.path === "/diagnostics") {
          diagnosticsRequests++;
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

  const banner = () => [...root.querySelectorAll('[role="status"]')]
    .find(node => node.textContent?.includes("Metheus 2.0.0 is ready"))?.closest('[data-slot="alert"]');

  if (entry === "banner-remote-mismatch") {
    await until(() => root.textContent?.includes("Settings") || undefined, "connected workspace");
    await act(async () => publishUpdate({ activity: { kind: "idle", checked: true }, ready: { ...readyV2, protocolVersion: 8 } }));
    const visible = await until(banner, "ready update banner");
    const warning = "Upgrade the remote Agent Daemon to 2.0.0 first so the updated Metheus can connect.";
    assert.match(visible.textContent ?? "", /Upgrade the remote Agent Daemon to 2\.0\.0 first/);
    assert.match(visible.querySelectorAll("button")[0]?.textContent ?? "", /Upgrade instructions/);
    await click("Upgrade instructions", visible);
    assert.deepEqual(browserRequests, [{ value: "https://github.com/x-metheus/metheus/releases/tag/app-v2.0.0" }]);
    await click("Install and restart", visible);
    const findConfirmation = () => document.querySelector('[role="alertdialog"]');
    const confirmation = await until(findConfirmation, "install confirmation");
    assert.ok(confirmation.textContent?.includes(warning));
    const focusedButton = await until(() => confirmation.contains(document.activeElement) ? document.activeElement : null, "focus in confirmation");
    assert.equal(focusedButton.textContent?.trim(), "Cancel");
    assert.deepEqual(installRequests, []);
    await click("Cancel", confirmation);
    await until(() => !confirmation.isConnected || undefined, "confirmation to close");
    assert.deepEqual(installRequests, []);
    await click("Install and restart", visible);
    await until(findConfirmation, "install confirmation");
    bootstrap.connectionGeneration = "1";
    await act(async () => emit("connection-changed", { ...bootstrap }));
    await until(() => newHealthStarted || undefined, "new pairing health probe");
    assert.equal(findConfirmation(), null);
    assert.doesNotMatch(banner()?.textContent ?? "", /Upgrade instructions/);
    assert.deepEqual(installRequests, []);

    await act(async () => newHealth.resolve("1"));
    await click("Install and restart", await until(banner, "ready update banner"));
    await click("Install and restart", await until(findConfirmation, "install confirmation"));
    assert.deepEqual(installRequests, [expectedInstallWithWarning(warning)]);
    assert.equal(diagnosticsRequests, 0);
    return;
  }

  if (entry === "banner-remote-matching" || entry === "banner-remote-missing" || entry === "banner-local") {
    await until(() => root.textContent?.includes("Settings") || undefined, "connected workspace");
    const protocolVersion = entry === "banner-remote-matching" ? 7 : entry === "banner-local" ? 8 : null;
    await act(async () => publishUpdate({ activity: { kind: "idle", checked: true }, ready: { ...readyV2, protocolVersion } }));
    const visible = await until(banner, "ready update banner");
    assert.doesNotMatch(visible.textContent ?? "", /Upgrade the remote Agent Daemon|Upgrade instructions/);
    await click("Install and restart", visible);
    assert.deepEqual(installRequests, [expectedInstall]);
    assert.equal(diagnosticsRequests, 0);
    return;
  }

  if (entry === "protocol-update-mismatch" || entry === "protocol-update-matching"
    || entry === "protocol-update-missing" || entry === "protocol-update-check") {
    const page = await until(() => root.querySelector("main:has(#upgrade-title)"), "protocol block page");
    if (entry === "protocol-update-check") {
      await click("Check for updates", page);
      assert.deepEqual(installRequests, []);
    } else {
      const protocolVersion = entry === "protocol-update-mismatch" ? 7 : entry === "protocol-update-matching" ? 8 : null;
      await act(async () => publishUpdate({ activity: { kind: "idle", checked: true }, ready: { ...readyV2, protocolVersion } }));
    }
    const warning = "The latest Metheus release is incompatible with this Agent Daemon.";
    const warns = entry === "protocol-update-mismatch" || entry === "protocol-update-check";
    if (warns) {
      assert.ok(page.textContent?.includes(warning));
      await click("View releases", page);
      assert.deepEqual(browserRequests, [{ value: "https://github.com/x-metheus/metheus/releases" }]);
    } else {
      assert.ok(!page.textContent?.includes(warning));
      assert.ok(!page.textContent?.includes("View releases"));
    }
    await click("Install and restart", page);
    assert.deepEqual(installRequests, [warns ? expectedInstallWithWarning(warning) : expectedInstall]);
    assert.doesNotMatch(page.textContent ?? "", /Installing the Metheus update/);
    assert.equal(diagnosticsRequests, 0);
    return;
  }

  if (entry === "banner-invalidated") {
    await click("Install and restart", await until(banner, "ready update banner"));
    assert.equal(banner(), undefined);
    assert.match(root.textContent ?? "", /A newer version of Metheus is not available yet/);
    return;
  }

  if (entry === "banner") {
    assert.equal(banner(), undefined);
    await act(async () => publishUpdate({ activity: { kind: "downloading", version: readyV2.version }, ready: null }));
    assert.equal(banner(), undefined);
    await act(async () => publishUpdate({ activity: { kind: "idle", checked: false }, ready: readyV2 }));
    const visible = await until(banner, "ready update banner");
    await click("Release notes", visible);
    assert.deepEqual(browserRequests, [{ value: "https://github.com/x-metheus/metheus/releases/tag/app-v2.0.0" }]);
    await click("Install and restart", visible);
    assert.deepEqual(installRequests, [expectedInstall]);
    await click("Later", visible);
    assert.equal(banner(), undefined);
    assert.equal(browser.localStorage.getItem("metheus.dismissedUpdateVersion"), "2.0.0");
    await act(async () => publishUpdate({ activity: { kind: "idle", checked: false }, ready: readyV3 }));
    assert.match(root.textContent ?? "", /Metheus 3\.0\.0 is ready/);
    return;
  }

  if (["onboarding", "waiting", "protocol", "settings"].includes(entry)) {
    await act(async () => publishUpdate({ activity: { kind: "idle", checked: false }, ready: readyV2 }));
    await until(() => root.textContent?.includes("Metheus 2.0.0 is ready") || undefined, "ready update banner");
  }
  if (entry === "banner-restored") assert.doesNotMatch(root.textContent ?? "", /Metheus 2\.0\.0 is ready/);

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
    switch: "Agent Daemon version 3.4.5", update: "device_pairing_required", "updates-off": "device_pairing_required",
    "banner-restored": "device_pairing_required", "about-install-error": "device_pairing_required",
  }[entry];
  await until(() => dialog.textContent?.includes(daemonVersion) || undefined, daemonVersion);
  if (entry === "switch") {
    await act(async () => finishOldResponse());
    assert.match(dialog.textContent ?? "", /Agent Daemon version 3\.4\.5/);
    assert.doesNotMatch(dialog.textContent ?? "", /Agent Daemon version 1\.0\.0/);
  }
  assert.doesNotMatch(dialog.textContent ?? "", /private transport detail/);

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
    await click("Install and restart", dialog);
    assert.deepEqual(installRequests, [expectedInstall]);
  }

  if (entry === "banner-restored") {
    assert.match(dialog.textContent ?? "", /Metheus 2\.0\.0 is ready/);
    assert.equal(banner(), undefined);
    await click("Install and restart", dialog);
    assert.deepEqual(installRequests, [expectedInstall]);
  }

  if (entry === "about-install-error") {
    await click("Install and restart", dialog);
    assert.match(dialog.textContent ?? "", /Could not install the Metheus update/);
    await act(async () => publishUpdate({ activity: { kind: "idle", checked: false }, ready: readyV2 }));
    assert.match(dialog.textContent ?? "", /Could not install the Metheus update/);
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
