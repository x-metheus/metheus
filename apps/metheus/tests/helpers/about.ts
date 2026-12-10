import assert from "node:assert/strict";
import { emit } from "@tauri-apps/api/event";
import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { Window, type Element as DomElement, type HTMLElement as DomHTMLElement } from "happy-dom";
import { act, createElement } from "react";
import type { BootstrapState, ConnectionScope, DaemonHealthObservation, JsonRequest, UpdateState } from "../../src/lib/generated/bindings.ts";
import { fixtureDaemonInstanceId, nativeDefaults } from "./native-defaults.ts";
import updateReady from "../../../agent-daemon/tests/fixtures/update-ready.json";
import updateAccepted from "../../../agent-daemon/tests/fixtures/update-install-accepted.json";
import updatePreflightFailed from "../../../agent-daemon/tests/fixtures/update-install-preflight-failed.json";

const manualReasons = {
  self_update_disabled: "Self-update is disabled",
  self_update_unsupported_platform: "This platform requires a manual update",
  self_update_managed: "Update Metheus on the computer running the Managed Agent Daemon",
  self_update_not_writable: "The Agent Daemon cannot write to its install directory",
  self_update_unconfigured: "This Agent Daemon build has no self-update configuration",
} as const;

type RecoveryCase = "ready" | "lost" | "switch" | "rejected" | "timeout" | "app-too-old" |
  "unpaired" | "unsupported" | "idle" | "downloading" | keyof typeof manualReasons;

type Entry = "onboarding" | "waiting" | "protocol" | "settings" | "local" | "menu" | "switch" | "update" | "updates-off"
  | "banner" | "banner-restored" | "banner-invalidated" | "about-install-error" | "about-remote-mismatch"
  | "banner-remote-mismatch" | "banner-remote-compatible" | "banner-remote-missing" | "banner-local" | "readiness-generation"
  | "protocol-update-mismatch" | "protocol-update-compatible" | "protocol-update-missing" | "protocol-update-check"
  | "report-protocol-refresh" | "mid-session-update-matching" | "mid-session-update-mismatch"
  | "mid-session-health-unreachable" | "mid-session-health-unreachable-matching"
  | "update-retry" | "update-retry-remote" | "update-retry-replaced" | "update-daemon-start" | "update-daemon-dismiss"
  | "failed-update-lifecycle-error" | "applied-update-lifecycle-error" | `daemon-recovery-${RecoveryCase}`
  | `daemon-update-${"about" | "banner" | "later" | "owner" | "switch" | keyof typeof manualReasons}`
  | `combined-update-${"ready" | "later" | "app-too-old" | "rejected" | "timeout" | "switch" | "app-failure" | "app-changed" | "daemon-changed" | "no-response" | "incompatible"}`;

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
  const healthOffline = entry === "mid-session-health-unreachable" || entry === "mid-session-health-unreachable-matching";
  const midSessionUpgrade = healthOffline || entry === "mid-session-update-matching" || entry === "mid-session-update-mismatch";
  const daemonRecovery = entry.startsWith("daemon-recovery-") ? entry.slice("daemon-recovery-".length) as RecoveryCase : undefined;
  const combinedCase = entry.startsWith("combined-update-") ? entry.slice("combined-update-".length) : undefined;
  const normalDaemonUpdate = combinedCase !== undefined || entry.startsWith("daemon-update-");
  const daemonCase = daemonRecovery ?? combinedCase ?? entry.slice("daemon-update-".length);
  const ownsManagedDaemon = entry === "daemon-update-owner";
  const manualReason = ownsManagedDaemon ? "self_update_managed"
    : Object.hasOwn(manualReasons, daemonCase) ? daemonCase as keyof typeof manualReasons : undefined;
  const remote = entry === "readiness-generation" || normalDaemonUpdate || (daemonRecovery !== undefined && daemonRecovery !== "unpaired") || ["waiting", "protocol", "settings", "switch", "report-protocol-refresh", "update-retry-remote", "update-retry-replaced", "about-remote-mismatch"].includes(entry)
    || entry.startsWith("banner-remote-") || entry.startsWith("protocol-update-") || midSessionUpgrade;
  const manualRecovery = entry === "update-daemon-start" || entry === "update-daemon-dismiss";
  const local = entry === "local" || entry === "banner-local" || manualRecovery || ownsManagedDaemon;
  const baseUrl = local ? localUrl : remote ? "https://daemon.example" : null;
  const bootstrap: BootstrapState = {
    paired: baseUrl !== null, baseUrl, connectionGeneration: "0", revokedOrigin: null,
    localDaemon: { baseUrl: localUrl, mode: "manual", managed: false, paired: local },
    preferredLanguages: ["en"], macos: ["menu", "local", "switch", "settings"].includes(entry),
    protocol: { version: 8, minDaemonVersion: 8 }, problem: null, appVersion: "1.2.3",
  };
  const copied: string[] = [];
  const opened: unknown[] = [];
  let requestedProviders = false;
  let finishClipboardWrite: Promise<void> | undefined;
  async function writeText(text: string) {
    await finishClipboardWrite;
    copied.push(text);
  }
  Object.defineProperty(browser.navigator, "clipboard", { value: {
    writeText,
    write: async ([item]: ClipboardItem[]) => writeText(await (await item!.getType("text/plain")).text()),
  } });
  let oldRequests = 0;
  const { promise: oldResponse, resolve: finishOldResponse } = Promise.withResolvers<void>();
  const diagnostics = (buildVersion: string, connectionGeneration: string) => ({
    connectionGeneration, status: 200, outcome: { kind: "json", body: {
      buildVersion, protocolVersion: 8, os: "linux", osVersion: "6.12.1", arch: "x86_64",
      uptimeSeconds: 12, recentErrors: [], lastPanic: null,
    } },
  });
  const download = Promise.withResolvers<void>();
  const verify = Promise.withResolvers<void>();
  const health = (connectionGeneration: string): DaemonHealthObservation => ({
    connectionGeneration, protocolVersion: entry === "banner-local" ? 9 : 8, instanceId: fixtureDaemonInstanceId,
  });
  const newHealth = Promise.withResolvers<DaemonHealthObservation>();
  let newHealthStarted = false;
  const toolsEnabledGenerations: string[] = [];
  const automaticPreferences: string[] = [];
  let updateChecks = 0;
  let updates: UpdateState = { activity: { kind: "idle" }, ready: null, recovery: null };
  async function publishUpdate(state: Omit<UpdateState, "recovery"> & Partial<Pick<UpdateState, "recovery">>) {
    updates = { ...updates, ...state };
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
  const protocolRefresh = Promise.withResolvers<void>();
  let protocolProbes = 0;
  let daemonUpgraded = false;
  const refreshedHealth = Promise.withResolvers<void>();
  const refreshedScopes: ConnectionScope[] = [];
  const readyV2 = { version: "2.0.0", protocolVersion: 10, minDaemonProtocol: 8 };
  const readyV3 = { version: "3.0.0", protocolVersion: 11, minDaemonProtocol: 9 };
  if (combinedCase) updates.ready = readyV3;
  if (entry === "banner-restored" || entry === "update-retry") browser.localStorage.setItem("metheus.dismissedUpdateVersion", readyV2.version);
  if (["banner-restored", "banner-invalidated", "about-install-error"].includes(entry)) {
    updates.ready = readyV2;
  }
  if (entry === "update-retry" || entry === "update-retry-remote" || entry === "update-retry-replaced") {
    updates.recovery = { notice: { kind: "update_failed", version: readyV2.version }, error: null };
    updates.ready = entry === "update-retry-replaced" ? readyV3
      : entry === "update-retry-remote" ? { ...readyV2, minDaemonProtocol: 9 } : readyV2;
  } else if (manualRecovery) {
    updates.recovery = { notice: { kind: "manual_daemon_stopped" }, error: null };
  } else if (entry === "failed-update-lifecycle-error" || entry === "applied-update-lifecycle-error") {
    const failed = entry === "failed-update-lifecycle-error";
    if (failed) updates.ready = readyV2;
    updates.recovery = {
      notice: failed ? { kind: "update_failed", version: readyV2.version } : { kind: "daemon_recovery_failed" },
      error: { code: "shell_local_autostart_failed", message: "fixture lifecycle read error" },
    };
  }
  const recoveryActions: unknown[] = [];
  let daemonInstallRequests = 0;
  let daemonUpdateReads = 0;
  let daemonReadyVersion = updateReady.state.version;
  let daemonPollRequests = 0;
  let runningNewDaemon = false;
  let wrongDaemonIdentity = false;
  let daemonHealthChecks = 0;
  let daemonPollTicks = 0;
  let triggerPollDeadline: (() => void) | undefined;
  const delayedDaemonStatus = Promise.withResolvers<void>();
  if (daemonRecovery || normalDaemonUpdate) {
    const realSetTimeout = globalThis.setTimeout;
    globalThis.setTimeout = ((callback: TimerHandler, delay?: number, ...args: unknown[]) => {
      if (typeof callback === "function" && delay === 60_000) triggerPollDeadline = () => callback(...args);
      if (delay === 1_000) daemonPollTicks++;
      const accelerated = delay === 1_000 || (combinedCase === "no-response" && delay === 10_000);
      return realSetTimeout(callback, accelerated ? 35 : delay, ...args);
    }) as typeof globalThis.setTimeout;
  }
  let daemonStarted = false;
  let checkedAfterStart = false;
  mockWindows("main");
  mockIPC((command, payload) => {
    switch (command) {
      case "bootstrap": return { ...bootstrap };
      case "app_update_state": return updates;
      case "resolve_install_recovery": return (async () => {
        const action = (payload as { action: string }).action;
        recoveryActions.push(action);
        daemonStarted = action === "start";
        await publishUpdate({ ...updates, recovery: null });
        return null;
      })();
      case "desktop_diagnostics": return {
        appVersion: "1.2.3", protocolVersion: 8, os: "macos", osVersion: "15.3", arch: "aarch64",
        recentErrors: [], lastPanic: null,
      };
      case "open_log_folder": opened.push((payload as { folder: unknown }).folder); return null;
      case "install_update": {
        installRequests.push(payload);
        if (entry === "about-install-error") throw { code: "shell_update_install_failed", message: "fixture install error" };
        if (combinedCase === "app-failure" && installRequests.length === 1) return (async () => {
          await publishUpdate({ ...updates, recovery: { notice: { kind: "update_failed", version: "3.0.0" }, error: null } });
          throw { code: "shell_update_install_failed", message: "fixture install error" };
        })();
        if (entry !== "banner-invalidated") return null;
        return (async () => {
          await publishUpdate({ activity: { kind: "idle" }, ready: null });
          throw { code: "shell_update_unavailable", message: "fixture install error" };
        })();
      }
      case "open_browser": browserRequests.push(payload); return null;
      case "set_automatic_update_checks":
        automaticPreferences.push((payload as { preference: string }).preference);
        return null;
      case "check_for_app_update": return (async () => {
        updateChecks++;
        if (entry === "protocol-update-check") {
          await publishUpdate({ activity: { kind: "idle" }, ready: { ...readyV2, minDaemonProtocol: 10 } });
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
        await publishUpdate({ activity: { kind: "idle" }, ready: readyV2 });
        return null;
      })();
      case "set_local_daemon_mode": {
        assert.equal(daemonRecovery, "unpaired");
        return null;
      }
      case "set_desktop_tools_enabled": {
        const { enabled, connectionGeneration } = payload as { enabled: boolean; connectionGeneration: string };
        if (enabled) toolsEnabledGenerations.push(connectionGeneration);
        return null;
      }
      case "ensure_local_daemon": {
        checkedAfterStart = daemonStarted;
        if (daemonRecovery === "unpaired") return { attached: false, managed: false, protocolVersion: 7 };
        return daemonStarted || entry === "banner-local" || ownsManagedDaemon
          ? { attached: true, managed: daemonStarted || ownsManagedDaemon, protocolVersion: entry === "banner-local" ? 9 : 8 } : null;
      }
      case "probe_daemon_protocol": {
        if (normalDaemonUpdate) {
          daemonHealthChecks++;
          return { ...health(bootstrap.connectionGeneration),
            protocolVersion: combinedCase && combinedCase !== "incompatible" && runningNewDaemon ? 9 : 8,
            instanceId: wrongDaemonIdentity ? "b85fbca2-bd49-4725-acdf-217db2d1b765" : fixtureDaemonInstanceId };
        }
        if (daemonRecovery) {
          daemonHealthChecks++;
          return {
            ...health(bootstrap.connectionGeneration),
            instanceId: wrongDaemonIdentity ? "b85fbca2-bd49-4725-acdf-217db2d1b765" : fixtureDaemonInstanceId,
            protocolVersion: runningNewDaemon || bootstrap.connectionGeneration !== "0" ? 8 : 7,
          };
        }
        if (daemonUpgraded) {
          const { scope } = payload as { scope: ConnectionScope };
          refreshedScopes.push(scope);
          return refreshedHealth.promise.then(() => {
            if (healthOffline) throw { code: "shell_daemon_unreachable", message: "fixture health failure" };
            return { ...health(scope.connectionGeneration), protocolVersion: 9 };
          });
        }
        if (entry.startsWith("protocol-update-")) return { ...health(bootstrap.connectionGeneration), protocolVersion: 9 };
        if ((entry === "banner-remote-mismatch" || entry === "readiness-generation") && bootstrap.connectionGeneration === "1") {
          newHealthStarted = true;
          return newHealth.promise;
        }
        if (entry === "report-protocol-refresh") {
          if (++protocolProbes === 1) throw { code: "protocol_version_mismatch", baseUrl, protocolVersion: 6 };
          return protocolRefresh.promise.then(() => { throw { code: "protocol_version_mismatch", baseUrl, protocolVersion: 7 }; });
        }
        return entry === "waiting" ? new Promise(() => {}) : health(bootstrap.connectionGeneration);
      }
      case "daemon_json_request": {
        const { request, scope } = payload as { request: JsonRequest; scope: ConnectionScope };
        const reply = (body: unknown, status = 200) => ({ connectionGeneration: scope.connectionGeneration, status, outcome: { kind: "json", body } });
        if ((daemonRecovery || normalDaemonUpdate) && request.path === "/update") {
          assert.equal(request.method, "GET");
          daemonUpdateReads++;
          if (daemonCase === "switch" && scope.connectionGeneration !== "0") {
            return reply({ version: "3.4.5", state: { kind: "idle" } });
          }
          if (entry === "daemon-update-switch") {
            return scope.connectionGeneration === "0" ? delayedDaemonStatus.promise.then(() => reply(updateReady))
              : reply({ version: "3.4.5", state: { kind: "idle" } });
          }
          if (daemonRecovery === "unsupported") return { connectionGeneration: scope.connectionGeneration, status: 404,
            outcome: { kind: "problem", problem: { code: "shell_daemon_response_invalid", message: "Unsupported route" } } };
          if (daemonInstallRequests) {
            daemonPollRequests++;
            if (daemonCase === "switch") return delayedDaemonStatus.promise.then(() => reply(updateReady));
          }
          if (daemonRecovery === "idle" || daemonRecovery === "downloading") {
            return reply({ version: "1.0.0", state: { kind: daemonRecovery, version: "2.0.0" } });
          }
          if (manualReason) return reply({ version: "1.0.0", state: { kind: "unavailable", reason: manualReason } });
          return reply(runningNewDaemon ? { version: "2.0.0", state: { kind: "idle" } }
            : { ...updateReady, state: { ...updateReady.state, version: daemonReadyVersion } });
        }
        if ((daemonRecovery || normalDaemonUpdate) && request.path === "/update/install") {
          assert.equal(request.method, "POST");
          assert.deepEqual(JSON.parse(request.body!), updateAccepted);
          daemonInstallRequests++;
          if (combinedCase === "no-response") return new Promise(() => {});
          if (daemonRecovery === "lost") throw { code: "shell_daemon_unreachable", message: "Install response was lost" };
          if (daemonCase === "rejected") return { connectionGeneration: scope.connectionGeneration, status: 422,
            outcome: { kind: "problem", problem: updatePreflightFailed } };
          return reply(updateAccepted, 202);
        }
        if (daemonCase === "app-too-old" && runningNewDaemon) return {
          connectionGeneration: scope.connectionGeneration, status: 409,
          outcome: { kind: "protocol_mismatch", protocolVersion: 9 },
        };
        if (daemonUpgraded || entry === "protocol" || entry.startsWith("protocol-update-")) return {
          connectionGeneration: scope.connectionGeneration, status: 409,
          outcome: { kind: "protocol_mismatch", protocolVersion: entry.startsWith("protocol-update-") ? 9 : 8 },
        };
        if (request.path === "/diagnostics") {
          diagnosticsRequests++;
          assert.equal(request.method, "GET");
          assert.deepEqual(scope, { expectedOrigin: baseUrl, connectionGeneration: bootstrap.connectionGeneration });
          assert.ok(entry !== "report-protocol-refresh",
            "the known incompatible Agent Daemon has no diagnostics contract");
          if (entry === "waiting") throw { code: "shell_daemon_unreachable", message: "private transport detail" };
          if (entry === "switch" && scope.connectionGeneration === "0") {
            oldRequests++;
            return oldResponse.then(() => diagnostics("1.0.0", scope.connectionGeneration));
          }
          return diagnostics(entry === "local" ? "2.3.4" : "3.4.5", scope.connectionGeneration);
        }
        if (entry === "readiness-generation" && request.path === "/settings") return new Promise(() => {});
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
      default: return nativeDefaults(command);
    }
  }, { shouldMockEvents: true });
  async function until<T>(find: () => T | null | undefined, description: string): Promise<T> {
    for (let attempt = 0; attempt < 100; attempt++) {
      const result = find();
      if (result) return result;
      await act(async () => Bun.sleep(5));
    }
    throw new Error(`Missing ${description}. Visible text: ${document.body.textContent}`);
  }

  if (entry === "readiness-generation") {
    const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
    const { createRoot } = await import("react-dom/client");
    const { DisplayLanguageProvider } = await import("../../src/lib/i18n/displayLanguage.tsx");
    const { AgentDesktop } = await import("../../src/components/AgentDesktop.tsx");
    const client = new QueryClient();
    const view = createRoot(root as unknown as HTMLElement);
    const render = () => act(async () => view.render(createElement(QueryClientProvider, { client },
      createElement(DisplayLanguageProvider, { preferredLanguages: ["en"], children: createElement(AgentDesktop, {
        baseUrl: baseUrl!, paired: true, daemon: bootstrap.localDaemon, cacheAvailable: false,
        connectionGeneration: bootstrap.connectionGeneration,
      }) }))));
    await render();
    await until(() => toolsEnabledGenerations.includes("0") || undefined, "first pairing readiness");
    bootstrap.connectionGeneration = "1";
    await render();
    await until(() => newHealthStarted || undefined, "new pairing health probe");
    assert.ok(!toolsEnabledGenerations.includes("1"), "the new pairing is unready while its health probe is pending");
    await act(async () => newHealth.resolve(health("1")));
    await until(() => toolsEnabledGenerations.includes("1") || undefined, "new pairing readiness");
    await act(async () => view.unmount());
    return;
  }

  const { startApp } = await import("../../src/app.tsx");
  await act(async () => startApp());
  assert.deepEqual(automaticPreferences, [savedOff ? "disabled" : "enabled"]);

  async function click(label: string, container: DomElement = document.body) {
    const button = await until(() => [...container.querySelectorAll("button")]
      .find(button => !button.disabled && (button.getAttribute("aria-label") ?? button.textContent?.trim()) === label), label);
    await act(async () => { button.focus(); button.click(); });
  }

  async function openReportPreview(container: DomElement) {
    await click("Report a problem", container);
    return until(() => [...document.querySelectorAll('[role="dialog"]')]
      .find(candidate => candidate.querySelector("h2")?.textContent === "Report a problem"), "Report a problem dialog");
  }

  async function reportProblem(container: DomElement, protocolBlocked: boolean) {
    const copyCount = copied.length;
    const preview = await openReportPreview(container);
    assert.match(preview.textContent ?? "", /GitHub issue will be public/);
    assert.deepEqual(browserRequests, []);
    assert.equal(copied.length, copyCount);

    const checkbox = await until(() => preview.querySelector<DomHTMLElement>('[role="checkbox"]'), "provider type checkbox in the preview");
    const label = document.getElementById(checkbox.getAttribute("aria-labelledby") ?? "");
    assert.ok(label instanceof browser.HTMLLabelElement);
    assert.equal(label.textContent, "Include provider type");
    assert.equal(checkbox.getAttribute("aria-checked"), "false");
    const initial = await until(() => preview.querySelector("pre")?.textContent, "displayed report");
    assert.match(initial, /^Metheus Diagnostics Report\n/);
    assert.doesNotMatch(initial, /Provider types:|daemon\.example/);
    let displayed = initial;
    if (protocolBlocked) {
      assert.match(displayed, /Agent Daemon\nunavailable: protocol_version_mismatch\nProtocol version \(\/health\): 8/);
    } else {
      await act(async () => label.click());
      displayed = await until(() => {
        const text = preview.querySelector("pre")?.textContent;
        return text?.includes("Provider types: openai, openai-compatible") ? text : undefined;
      }, "displayed report with provider types");
      assert.match(displayed, /Build version: 3\.4\.5/);
      assert.doesNotMatch(displayed, /fixture-model|private model|private\.example/);
    }

    if (protocolBlocked) {
      const failedWrite = Promise.withResolvers<void>();
      finishClipboardWrite = failedWrite.promise;
      await click("Copy and open GitHub", preview);
      await act(async () => failedWrite.reject(new Error("fixture clipboard failure")));
      assert.ok(preview.querySelector('[role="alert"]'), "the clipboard failure is visible in the dialog");
      assert.deepEqual(browserRequests, []);
      assert.equal(copied.length, copyCount);
      assert.equal(preview.querySelector("pre")?.textContent, displayed);
    }

    const clipboardWrite = Promise.withResolvers<void>();
    finishClipboardWrite = clipboardWrite.promise;
    await click("Copy and open GitHub", preview);
    assert.deepEqual(browserRequests, [], "the browser waits for the clipboard write");
    await act(async () => clipboardWrite.resolve());
    await until(() => browserRequests.length > 0 || undefined, "GitHub issue form opened");
    assert.equal(copied[copyCount], displayed);
    // Exact equality rules out report content in any part of the URL or IPC payload.
    assert.deepEqual(browserRequests, [{ value: "https://github.com/x-metheus/metheus/issues/new?template=bug_report.yml" }]);
  }

  const daemonBanner = (version: string) => [...root.querySelectorAll('[data-slot="alert"]')]
    .find(node => node.textContent?.includes(`Agent Daemon ${version} is ready`));

  async function openAbout() {
    await act(async () => (await import("../../src/lib/appUiStore.ts")).setAboutOpen(true));
    return until(() => document.querySelector('[role="dialog"]'), "About dialog");
  }

  const combinedBanner = (daemonVersion: string, appVersion: string) => [...root.querySelectorAll('[data-slot="alert"]')]
    .find(node => node.textContent?.includes(`Agent Daemon ${daemonVersion} and Metheus ${appVersion} are ready`));

  if (entry === "combined-update-later") {
    await click("Later", await until(() => combinedBanner("2.0.0", "3.0.0"), "first combined update banner"));
    await act(async () => publishUpdate({ activity: { kind: "idle" }, ready: readyV3 }));
    assert.doesNotMatch(root.textContent ?? "", /is ready|are ready/);
    const dialog = await openAbout();
    await until(() => dialog.textContent?.includes("Agent Daemon 2.0.0 is ready") || undefined, "daemon update in About");
    assert.match(dialog.textContent ?? "", /Metheus 3\.0\.0 is ready/);
    await click("Close", dialog);
    assert.doesNotMatch(root.textContent ?? "", /is ready|are ready/);

    await act(async () => publishUpdate({ activity: { kind: "idle" }, ready: readyV2 }));
    await click("Later", await until(() => combinedBanner("2.0.0", "2.0.0"), "combined banner for a different App version"));
    assert.doesNotMatch(root.textContent ?? "", /is ready|are ready/);
    daemonReadyVersion = "4.0.0";
    await act(async () => publishUpdate({ activity: { kind: "checking" }, ready: readyV2 }));
    await until(() => combinedBanner("4.0.0", "2.0.0"), "combined banner for a different daemon version");
    return;
  }

  if (combinedCase) {
    const banner = await until(() => combinedBanner("2.0.0", "3.0.0"), "combined update banner");
    assert.deepEqual([...banner.querySelectorAll("button")].map(button => button.textContent?.trim()), ["Install", "Later"]);
    assert.doesNotMatch(root.textContent ?? "", /Upgrade the remote Agent Daemon|Metheus 3\.0\.0 is ready|Agent Daemon 2\.0\.0 is ready/);
    await click("Install", banner);
    const confirmation = await until(() => document.querySelector('[role="alertdialog"]'), "combined install confirmation");
    assert.match(confirmation.textContent ?? "", /The Agent Daemon will restart to install version 2\.0\.0/);
    assert.match(confirmation.textContent ?? "", /Metheus 3\.0\.0/);
    if (combinedCase === "app-changed" || combinedCase === "daemon-changed") {
      if (combinedCase === "daemon-changed") daemonReadyVersion = "4.0.0";
      const app = combinedCase === "app-changed" ? readyV2 : readyV3;
      await act(async () => publishUpdate({ activity: { kind: "checking" }, ready: app }));
      await until(() => combinedBanner(daemonReadyVersion, app.version), "banner for the new target pair");
      assert.equal(document.querySelector('[role="alertdialog"]'), null);
      assert.equal(daemonInstallRequests, 0);
      assert.deepEqual(installRequests, []);
      return;
    }
    assert.equal(daemonInstallRequests, 0);
    assert.deepEqual(installRequests, []);
    await click("Install", confirmation);
    assert.equal(daemonInstallRequests, 1);
    if (combinedCase === "rejected") {
      await until(() => root.textContent?.includes("The new Agent Daemon could not report the expected version") || undefined, "coded preflight rejection");
      assert.deepEqual(installRequests, []);
      return;
    }
    await until(() => daemonPollRequests > 0 || undefined, "first poll while the old daemon is running");
    assert.deepEqual(installRequests, []);
    if (combinedCase === "timeout") {
      const expire = triggerPollDeadline;
      assert.ok(expire);
      await act(async () => expire());
      await until(() => root.textContent?.includes("did not report version 2.0.0 within 60 seconds") || undefined, "coded daemon timeout");
      assert.deepEqual(installRequests, []);
      return;
    }
    if (combinedCase === "switch") {
      bootstrap.connectionGeneration = "1";
      await act(async () => emit("connection-changed", { ...bootstrap }));
      await act(async () => delayedDaemonStatus.resolve());
      await until(() => root.textContent?.includes("The Agent Daemon connection changed") || undefined, "coded connection change");
      assert.deepEqual(installRequests, []);
      return;
    }

    const previousHealthChecks = daemonHealthChecks;
    wrongDaemonIdentity = true;
    runningNewDaemon = true;
    if (combinedCase === "app-too-old") {
      const { agentDaemon } = await import("../../src/lib/agentDaemon.ts");
      const { ProtocolMismatch } = await import("../../src/lib/daemonProtocol.ts");
      assert.ok(baseUrl);
      const scope = { expectedOrigin: baseUrl, connectionGeneration: bootstrap.connectionGeneration };
      await act(async () => assert.rejects(agentDaemon.diagnostics(new AbortController().signal, scope), ProtocolMismatch));
      await until(() => root.querySelector("#upgrade-title")?.textContent === "Update Metheus" || undefined, "App protocol block during the combined install");
    }
    await until(() => daemonHealthChecks > previousHealthChecks || undefined, "health of the wrong daemon instance");
    assert.deepEqual(installRequests, []);
    wrongDaemonIdentity = false;
    const warning = "Upgrade the remote Agent Daemon to 3.0.0 first so the updated Metheus can connect.";
    if (combinedCase === "incompatible") {
      const findWarning = () => [...document.querySelectorAll('[role="alertdialog"]')]
        .find(dialog => dialog.textContent?.includes(warning));
      const dialog = await until(findWarning, "post-restart protocol warning");
      assert.deepEqual(installRequests, []);
      await click("Install and restart", dialog);
    }
    await until(() => installRequests.length || undefined, "App install after confirming the running daemon");
    const appInstall = { ...(combinedCase === "incompatible" ? expectedInstallWithWarning(warning) : expectedInstall), version: "3.0.0" };
    assert.deepEqual(installRequests, [appInstall]);
    if (combinedCase === "app-failure") {
      await until(() => root.textContent?.includes("Could not install the Metheus update") || undefined, "coded App install failure");
      await click("Retry");
      assert.deepEqual(installRequests, [appInstall, appInstall]);
    }
    assert.equal(daemonInstallRequests, 1);
    return;
  }

  if (entry === "daemon-update-about" || entry === "daemon-update-banner") {
    const fromAbout = entry === "daemon-update-about";
    const surface = fromAbout ? await openAbout() : await until(() => daemonBanner("2.0.0"), "ready daemon banner");
    if (fromAbout) await until(() => surface.textContent?.includes("Agent Daemon version 1.0.0") || undefined, "running daemon version");
    await click("Install", surface);
    const confirmation = await until(() => document.querySelector('[role="alertdialog"]'), "Agent Daemon install confirmation");
    assert.match(confirmation.textContent ?? "", /The Agent Daemon will restart to install version 2\.0\.0/);
    assert.equal(daemonInstallRequests, 0);
    await click("Install", confirmation);
    assert.equal(daemonInstallRequests, 1);
    await until(() => daemonPollRequests > 0 || undefined, "first poll while the old version is running");
    const previousHealthChecks = daemonHealthChecks;
    wrongDaemonIdentity = true;
    runningNewDaemon = true;
    await until(() => daemonHealthChecks > previousHealthChecks || undefined, "verify the restarted daemon's identity");
    assert.match(surface.textContent ?? "", fromAbout ? /Agent Daemon version 1\.0\.0/ : /Agent Daemon 2\.0\.0 is ready/);
    wrongDaemonIdentity = false;
    if (fromAbout) {
      await until(() => surface.textContent?.includes("Agent Daemon version 2.0.0") || undefined, "updated daemon version");
    } else {
      await until(() => !daemonBanner("2.0.0") || undefined, "daemon banner to close after install");
    }
    assert.equal(daemonInstallRequests, 1);
    assert.ok(daemonHealthChecks > previousHealthChecks + 1, "the desktop refreshes the connection after observing the same instance");
    assert.deepEqual(installRequests, []);
    return;
  }

  if (entry === "daemon-update-later") {
    await click("Later", await until(() => daemonBanner("2.0.0"), "ready daemon banner"));
    const readsBeforeOpen = daemonUpdateReads;
    const dialog = await openAbout();
    await until(() => daemonUpdateReads > readsBeforeOpen || undefined, "About refreshes the daemon status");
    assert.ok([...dialog.querySelectorAll("button")].some(button => button.textContent === "Install"));
    await click("Close", dialog);
    assert.equal(daemonBanner("2.0.0"), undefined);

    daemonReadyVersion = "3.0.0";
    await act(async () => publishUpdate({ activity: { kind: "up_to_date" }, ready: null }));
    assert.equal(daemonBanner("3.0.0"), undefined);
    await act(async () => publishUpdate({ activity: { kind: "checking" }, ready: null }));
    await until(() => daemonBanner("3.0.0"), "newer daemon banner after a desktop update tick");
    return;
  }

  if (normalDaemonUpdate && manualReason) {
    await until(() => root.textContent?.includes("Settings") || undefined, "connected workspace");
    const dialog = await openAbout();
    await until(() => dialog.textContent?.includes("Agent Daemon version 1.0.0") || undefined, "running daemon version");
    if (ownsManagedDaemon) {
      assert.ok(!dialog.textContent?.includes(manualReasons.self_update_managed));
    } else {
      assert.ok(dialog.textContent?.includes(manualReasons[manualReason]));
    }
    assert.ok([...dialog.querySelectorAll("button")].every(button => button.textContent !== "Install"));
    assert.equal(daemonBanner("2.0.0"), undefined);
    return;
  }

  if (entry === "daemon-update-switch") {
    const dialog = await openAbout();
    await until(() => daemonUpdateReads > 0 || undefined, "status request on the old pairing");
    bootstrap.connectionGeneration = "1";
    await act(async () => emit("connection-changed", { ...bootstrap }));
    await until(() => dialog.textContent?.includes("No Agent Daemon update is ready") || undefined, "idle status on the new pairing");
    await act(async () => delayedDaemonStatus.resolve());
    assert.match(dialog.textContent ?? "", /Agent Daemon version 3\.4\.5/);
    assert.doesNotMatch(dialog.textContent ?? "", /Agent Daemon 2\.0\.0 is ready/);
    assert.equal(daemonBanner("2.0.0"), undefined);
    assert.equal(daemonInstallRequests, 0);
    return;
  }

  if (daemonRecovery) {
    if (daemonRecovery === "unpaired") {
      await click("Start and pair local Agent Daemon");
      await until(() => root.textContent?.includes("Stop the running Agent Daemon") || undefined, "local upgrade instructions");
      await click("View releases");
      assert.equal(daemonUpdateReads, 0);
    } else if (manualReason || daemonRecovery === "unsupported" || daemonRecovery === "idle" || daemonRecovery === "downloading") {
      await until(() => daemonUpdateReads > 0 || undefined, "update status request");
      const instructions = manualReason ? manualReasons[manualReason] : "On the computer running the Agent Daemon";
      await until(() => root.textContent?.includes(instructions) || undefined, "manual upgrade instructions");
      await click("View releases");
      assert.doesNotMatch(root.textContent ?? "", /Update Agent Daemon/);
    } else {
      await click("Update Agent Daemon");
      const confirmation = await until(() => document.querySelector('[role="alertdialog"]'), "Agent Daemon install confirmation");
      assert.match(confirmation.textContent ?? "", /Agent Daemon will restart.*Work in progress will be interrupted.*Scheduled Task Runs will rerun once.*other paired desktops/i);
      assert.equal(daemonInstallRequests, 0);
      await click("Update Agent Daemon", confirmation);
      assert.equal(daemonInstallRequests, 1);
      if (daemonRecovery === "rejected") {
        await until(() => root.textContent?.includes("The new Agent Daemon could not report the expected version") || undefined, "coded preflight rejection");
        assert.equal(daemonPollTicks, 0);
        assert.equal(daemonPollRequests, 0);
      } else {
        await until(() => daemonPollRequests > 0 || undefined, "first poll while the old process is still serving");
        assert.match(root.textContent ?? "", /Update the Agent Daemon/);
        if (daemonRecovery === "switch") {
          bootstrap.connectionGeneration = "1";
          await act(async () => emit("connection-changed", { ...bootstrap }));
          await until(() => root.textContent?.includes("Settings") || undefined, "workspace for the new pairing");
          await act(async () => delayedDaemonStatus.resolve());
          assert.equal(daemonPollRequests, 1);
        } else if (daemonRecovery === "timeout") {
          const expire = triggerPollDeadline;
          assert.ok(expire, "the sequence scheduled a 60-second deadline");
          await act(async () => expire());
          await until(() => root.textContent?.includes("did not report version 2.0.0 within 60 seconds") || undefined, "coded timeout with target version");
          assert.match(root.textContent ?? "", /service status and logs.*rollback steps/i);
        } else {
          if (daemonRecovery === "ready") {
            const previousHealthChecks = daemonHealthChecks;
            wrongDaemonIdentity = true;
            runningNewDaemon = true;
            await until(() => daemonHealthChecks > previousHealthChecks || undefined, "verify the instance after observing the running target");
            assert.match(root.textContent ?? "", /Update the Agent Daemon/);
            wrongDaemonIdentity = false;
          }
          runningNewDaemon = true;
          const destination = daemonRecovery === "app-too-old" ? "Update Metheus" : "Settings";
          await until(() => root.textContent?.includes(destination) || undefined, destination);
        }
        assert.ok(daemonPollTicks >= 1, "wait a second before polling");
      }
      return;
    }
    assert.deepEqual(browserRequests, [{ value: "https://github.com/x-metheus/metheus/releases" }]);
    assert.equal(daemonInstallRequests, 0);
    return;
  }

  if (entry === "report-protocol-refresh") {
    await click("Check again");
    await until(() => protocolProbes === 2 || undefined, "pending protocol recheck");
    const preview = await openReportPreview(root);
    const original = await until(() => preview.querySelector("pre")?.textContent, "original report");
    assert.match(original, /Protocol version \(\/health\): 6/);

    const clipboardWrite = Promise.withResolvers<void>();
    finishClipboardWrite = clipboardWrite.promise;
    await click("Copy and open GitHub", preview);
    await act(async () => protocolRefresh.resolve());
    const refreshed = await until(() => {
      const text = preview.querySelector("pre")?.textContent;
      return text?.includes("Protocol version (/health): 7") ? text : undefined;
    }, "report for the refreshed protocol version");
    await act(async () => clipboardWrite.resolve());
    assert.deepEqual(browserRequests, [], "a superseded report does not open GitHub");
    await click("Copy and open GitHub", preview);
    await until(() => browserRequests.length === 1 || undefined, "GitHub opened for the refreshed report");
    assert.equal(copied.at(-1), refreshed);
    return;
  }

  const banner = () => [...root.querySelectorAll('[role="status"]')]
    .find(node => node.textContent?.includes("Metheus 2.0.0 is ready"))?.closest('[data-slot="alert"]');

  if (entry === "update-retry") {
    await until(() => root.textContent?.includes("Update 2.0.0 did not apply") || undefined, "failed update notice");
    assert.doesNotMatch(root.textContent ?? "", /update stopped the Agent Daemon/);
    assert.equal(banner(), undefined);
    await click("Retry");
    assert.deepEqual(installRequests, [expectedInstall]);
    return;
  }

  if (entry === "update-retry-remote" || entry === "update-retry-replaced") {
    await until(() => root.textContent?.includes("Settings") || undefined, "connected workspace");
    const warning = "Upgrade the remote Agent Daemon to 2.0.0 first so the updated Metheus can connect.";
    const notice = await until(() => [...root.querySelectorAll('[data-slot="alert"]')]
      .find(node => node.textContent?.includes("Update 2.0.0 did not apply")), "failed update notice");
    if (entry === "update-retry-replaced") {
      assert.doesNotMatch(notice.textContent ?? "", /Upgrade the remote Agent Daemon/);
      await click("Retry", notice);
      assert.match(root.textContent ?? "", /A newer version of Metheus is not available yet/);
      assert.deepEqual(installRequests, []);
      return;
    }
    assert.ok(notice.textContent?.includes(warning));
    assert.equal(notice.querySelector("button")?.textContent?.trim(), "Upgrade instructions");
    await click("Upgrade instructions", notice);
    assert.deepEqual(browserRequests, [{ value: "https://github.com/x-metheus/metheus/releases/tag/app-v2.0.0" }]);
    await click("Retry", notice);
    const confirmation = await until(() => document.querySelector('[role="alertdialog"]'), "retry confirmation");
    assert.ok(confirmation.textContent?.includes(warning));
    assert.deepEqual(installRequests, []);
    await click("Retry", confirmation);
    assert.deepEqual(installRequests, [expectedInstallWithWarning(warning)]);
    assert.equal(diagnosticsRequests, 0);
    return;
  }

  if (entry === "failed-update-lifecycle-error" || entry === "applied-update-lifecycle-error") {
    const text = "Could not save or read the local Agent Daemon launch setting.";
    const problem = await until(() => [...root.querySelectorAll('[role="alert"]')]
      .find(node => node.textContent?.includes(text)), "localized lifecycle error");
    const notice = problem.closest('[data-slot="alert"]');
    assert.ok(notice);
    const failed = entry === "failed-update-lifecycle-error";
    assert.equal(notice.textContent?.includes("Update 2.0.0 did not apply"), failed);
    assert.doesNotMatch(notice.textContent ?? "", /fixture lifecycle read error|The update stopped the Agent Daemon/);
    assert.ok([...notice.querySelectorAll("button")].every(button => button.textContent?.trim() !== "Start"));
    if (failed) {
      await click("Retry", notice);
      assert.deepEqual(installRequests, [expectedInstall]);
      assert.equal(updateChecks, 0);
    } else {
      await click("Dismiss", notice);
      assert.deepEqual(recoveryActions, ["dismiss"]);
      assert.ok(!notice.isConnected);
    }
    return;
  }

  if (manualRecovery) {
    const text = "The update stopped the Agent Daemon.";
    const notice = await until(() => [...root.querySelectorAll('[data-slot="alert"]')]
      .find(node => node.textContent?.includes(text)), "daemon recovery notice");
    assert.deepEqual(recoveryActions, []);
    const start = entry === "update-daemon-start";
    await click(start ? "Start" : "Dismiss", notice);
    assert.deepEqual(recoveryActions, [start ? "start" : "dismiss"]);
    assert.doesNotMatch(root.textContent ?? "", /The update stopped the Agent Daemon/);
    if (start) await until(() => checkedAfterStart || undefined, "connection check after Start");
    return;
  }

  if (entry === "banner-remote-mismatch") {
    await until(() => root.textContent?.includes("Settings") || undefined, "connected workspace");
    await act(async () => publishUpdate({ activity: { kind: "idle" }, ready: { ...readyV2, minDaemonProtocol: 9 } }));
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
    await act(async () => publishUpdate({ activity: { kind: "idle" }, ready: { ...readyV2, minDaemonProtocol: 10 } }));
    assert.equal(findConfirmation(), null, "a changed daemon minimum invalidates the pending confirmation");
    await click("Install and restart", visible);
    await until(findConfirmation, "install confirmation for the changed minimum");
    bootstrap.connectionGeneration = "1";
    await act(async () => emit("connection-changed", { ...bootstrap }));
    await until(() => newHealthStarted || undefined, "new pairing health probe");
    assert.equal(findConfirmation(), null);
    assert.doesNotMatch(banner()?.textContent ?? "", /Upgrade instructions/);
    assert.deepEqual(installRequests, []);

    await act(async () => newHealth.resolve(health("1")));
    await click("Install and restart", await until(banner, "ready update banner"));
    await click("Install and restart", await until(findConfirmation, "install confirmation"));
    assert.deepEqual(installRequests, [expectedInstallWithWarning(warning)]);
    assert.equal(diagnosticsRequests, 0);
    return;
  }

  if (entry === "about-remote-mismatch") {
    await until(() => root.textContent?.includes("Settings") || undefined, "connected workspace");
    await act(async () => publishUpdate({ activity: { kind: "idle" }, ready: readyV3 }));
    await act(async () => (await import("../../src/lib/appUiStore.ts")).setAboutOpen(true));
    const dialog = await until(() => document.querySelector('[role="dialog"]'), "About dialog");
    const warning = "Upgrade the remote Agent Daemon to 3.0.0 first so the updated Metheus can connect.";
    await until(() => dialog.textContent?.includes(warning) || undefined, "remote update warning in About");
    await click("Upgrade instructions", dialog);
    assert.deepEqual(browserRequests, [{ value: "https://github.com/x-metheus/metheus/releases/tag/app-v3.0.0" }]);
    const findConfirmation = () => document.querySelector('[role="alertdialog"]');
    await click("Install and restart", dialog);
    const confirmation = await until(findConfirmation, "About install confirmation");
    assert.ok(confirmation.textContent?.includes(warning));
    assert.deepEqual(installRequests, []);
    await click("Cancel", confirmation);
    await until(() => !confirmation.isConnected || undefined, "confirmation to close");
    assert.deepEqual(installRequests, []);
    await click("Install and restart", dialog);
    await click("Install and restart", await until(findConfirmation, "About install confirmation after cancel"));
    assert.deepEqual(installRequests, [{ ...expectedInstallWithWarning(warning), version: "3.0.0" }]);
    return;
  }

  if (entry === "banner-remote-compatible" || entry === "banner-remote-missing" || entry === "banner-local") {
    await until(() => root.textContent?.includes("Settings") || undefined, "connected workspace");
    if (entry === "banner-local") {
      const { daemonHealthProtocol } = await import("../../src/lib/daemonProtocol.ts");
      assert.equal(daemonHealthProtocol({ expectedOrigin: localUrl, connectionGeneration: bootstrap.connectionGeneration }), 9);
    }
    const minDaemonProtocol = entry === "banner-remote-missing" ? null : 8;
    await act(async () => publishUpdate({ activity: { kind: "idle" }, ready: { ...readyV2, minDaemonProtocol } }));
    const visible = await until(banner, "ready update banner");
    assert.doesNotMatch(visible.textContent ?? "", /Upgrade the remote Agent Daemon|Upgrade instructions/);
    await click("Install and restart", visible);
    assert.deepEqual(installRequests, [expectedInstall]);
    assert.equal(diagnosticsRequests, 0);
    return;
  }

  if (midSessionUpgrade) {
    await until(() => root.textContent?.includes("Settings") || undefined, "connected workspace");
    const { agentDaemon } = await import("../../src/lib/agentDaemon.ts");
    const { daemonHealthProtocol, ProtocolMismatch } = await import("../../src/lib/daemonProtocol.ts");
    assert.ok(baseUrl);
    const scope = { expectedOrigin: baseUrl, connectionGeneration: bootstrap.connectionGeneration };
    assert.equal(daemonHealthProtocol(scope), 8);
    const warns = entry === "mid-session-update-mismatch" || entry === "mid-session-health-unreachable";
    const minDaemonProtocol = entry === "mid-session-update-mismatch" ? 10 : entry === "mid-session-health-unreachable-matching" ? 8 : 9;
    const ready = { ...readyV2, minDaemonProtocol };
    await act(async () => publishUpdate({ activity: { kind: "idle" }, ready }));
    await until(banner, "ready banner before the daemon upgrade");
    daemonUpgraded = true;
    await act(async () => assert.rejects(agentDaemon.diagnostics(new AbortController().signal, scope), ProtocolMismatch));
    const page = await until(() => root.querySelector("main:has(#upgrade-title)"), "protocol block after a 409");
    const warning = "The latest Metheus release is incompatible with this Agent Daemon.";
    assert.equal(banner(), undefined);
    assert.ok(!page.textContent?.includes(warning), "the earlier /health result is stale");
    await until(() => refreshedScopes.length > 0 || undefined, "fresh health probe");
    await act(async () => refreshedHealth.resolve());
    await click("Install and restart", page);
    assert.ok(refreshedScopes.every(probed => probed.expectedOrigin === scope.expectedOrigin && probed.connectionGeneration === scope.connectionGeneration));
    assert.ok(refreshedScopes.length >= 2, "refresh health on entry and before installing");
    if (!healthOffline) assert.equal(daemonHealthProtocol(scope), 9);
    assert.equal(updateChecks, 0);
    assert.equal(page.textContent?.includes(warning), warns);
    assert.deepEqual(installRequests, [warns ? expectedInstallWithWarning(warning) : expectedInstall]);
    return;
  }

  if (entry === "protocol-update-mismatch" || entry === "protocol-update-compatible"
    || entry === "protocol-update-missing" || entry === "protocol-update-check") {
    const page = await until(() => root.querySelector("main:has(#upgrade-title)"), "protocol block page");
    if (entry === "protocol-update-check") {
      await click("Check for updates", page);
      assert.deepEqual(installRequests, []);
    } else {
      const minDaemonProtocol = entry === "protocol-update-mismatch" ? 10 : entry === "protocol-update-compatible" ? 9 : null;
      await act(async () => publishUpdate({ activity: { kind: "idle" }, ready: { ...readyV2, minDaemonProtocol } }));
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
    await act(async () => publishUpdate({ activity: { kind: "idle" }, ready: readyV2 }));
    const visible = await until(banner, "ready update banner");
    await click("Release notes", visible);
    assert.deepEqual(browserRequests, [{ value: "https://github.com/x-metheus/metheus/releases/tag/app-v2.0.0" }]);
    await click("Install and restart", visible);
    assert.deepEqual(installRequests, [expectedInstall]);
    await click("Later", visible);
    assert.equal(banner(), undefined);
    assert.equal(browser.localStorage.getItem("metheus.dismissedUpdateVersion"), "2.0.0");
    await act(async () => publishUpdate({ activity: { kind: "idle" }, ready: readyV3 }));
    assert.match(root.textContent ?? "", /Metheus 3\.0\.0 is ready/);
    return;
  }

  if (["onboarding", "waiting", "protocol", "settings"].includes(entry)) {
    await act(async () => publishUpdate({ activity: { kind: "idle" }, ready: readyV2 }));
    if (entry === "protocol") {
      await until(() => root.querySelector("#upgrade-title")?.textContent === "Update Metheus" || undefined, "App upgrade page");
      assert.equal(banner(), undefined);
      await act(async () => publishUpdate({ activity: { kind: "idle" }, ready: readyV2, recovery: {
        notice: { kind: "update_failed_and_daemon_stopped", version: "1.5.0" }, error: null,
      } }));
      const recovery = await until(() => root.querySelector('[data-slot="alert"]'), "install recovery notice on protocol block");
      assert.match(recovery.textContent ?? "", /Update 1\.5\.0 did not apply.*The update stopped the Agent Daemon/);
      assert.equal(recovery.querySelectorAll('[data-slot="alert-title"]').length, 1);
      assert.equal(banner(), undefined);
    } else {
      await until(banner, "ready update banner");
    }
  }
  if (entry === "banner-restored") assert.doesNotMatch(root.textContent ?? "", /Metheus 2\.0\.0 is ready/);

  if (entry === "menu" || entry === "local" || entry === "switch") {
    await act(async () => emit("about-requested"));
  } else if (entry === "settings") {
    await click("Settings");
    await click("About");
  } else {
    const pageText = entry === "protocol" ? "Update Metheus" : entry === "waiting" ? "Checking the Agent Daemon" : "Connect to an Agent Daemon";
    await until(() => root.textContent?.includes(pageText) || undefined, pageText);
    if (entry === "protocol") {
      await click("Copy diagnostics");
      const report = await until(() => copied[0], "protocol block diagnostics on the clipboard");
      assert.match(report, /App version: 1\.2\.3/);
      assert.match(report, /Agent Daemon\nunavailable: protocol_version_mismatch\nProtocol version \(\/health\): 8/);
      assert.doesNotMatch(report, /daemon\.example|Build version:/);
      await reportProblem(root, true);
    }
    await click("Having trouble?");
  }
  const dialog = entry === "settings"
    ? await until(() => document.querySelector('[role="region"][aria-label="About"]'), "About settings section")
    : await until(() => [...document.querySelectorAll('[role="dialog"]')]
      .find(candidate => candidate.querySelector("h2")?.textContent === "About Metheus"), "About dialog");
  if (entry === "settings") {
    assert.equal(document.querySelectorAll('[role="dialog"]').length, 1);
    assert.ok(dialog.querySelector("#automatic-update-checks"));
  }
  assert.match(dialog.textContent ?? "", /App version 1\.2\.3/);
  if (entry === "switch") {
    await until(() => oldRequests === 1 || undefined, "version request from the previous pairing");
    await click("Copy diagnostics", dialog);
    await until(() => oldRequests === 2 || undefined, "report request from the previous pairing");
    bootstrap.connectionGeneration = "1";
    await act(async () => emit("connection-changed", { ...bootstrap }));
  }
  const aboutVersions: Partial<Record<Entry, string>> = {
    onboarding: "device_pairing_required", menu: "device_pairing_required", protocol: "protocol_version_mismatch",
    waiting: "shell_daemon_unreachable", settings: "Agent Daemon version 3.4.5", local: "Agent Daemon version 2.3.4",
    switch: "Agent Daemon version 3.4.5", update: "device_pairing_required", "updates-off": "device_pairing_required",
    "banner-restored": "device_pairing_required", "about-install-error": "device_pairing_required",
  };
  const daemonVersion = aboutVersions[entry];
  assert.ok(daemonVersion, `expected About version for ${entry}`);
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

  if (entry === "update" || savedOff) {
    const toggle = await until(() => dialog.querySelector<DomHTMLElement>('[role="switch"]'), "automatic update checks switch");
    const label = document.getElementById(toggle.getAttribute("aria-labelledby") ?? "");
    assert.equal(label?.textContent, "Automatically check for updates");
    assert.equal(toggle.getAttribute("aria-checked"), String(!savedOff));
    if (savedOff) return;
    await act(async () => toggle.click());
    assert.equal(toggle.getAttribute("aria-checked"), "false");
    assert.equal(localStorage.getItem("metheus.automaticUpdateChecks"), "false");
    assert.deepEqual(automaticPreferences, ["enabled", "disabled"]);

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
    await act(async () => publishUpdate({ activity: { kind: "up_to_date" }, ready: null }));
    assert.match(dialog.textContent ?? "", /Metheus is up to date/);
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
    await act(async () => publishUpdate({ activity: { kind: "idle" }, ready: readyV2 }));
    assert.match(dialog.textContent ?? "", /Could not install the Metheus update/);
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
    const label = document.getElementById(checkbox.getAttribute("aria-labelledby") ?? "");
    assert.ok(label instanceof browser.HTMLLabelElement);
    assert.equal(label.textContent, "Include provider type");
    assert.equal(checkbox.getAttribute("aria-checked"), "false");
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
    await until(() => !document.querySelector('[role="dialog"]') || undefined, "Settings to close");
    await click("Settings");
    await act(async () => emit("about-requested"));
    assert.equal(document.querySelectorAll('[role="dialog"]').length, 1);
    const reopened = await until(() => document.querySelector('[role="checkbox"]'), "provider type checkbox after reopening");
    assert.equal(reopened.getAttribute("aria-checked"), "false");
    const reopenedAbout = reopened.closest('[role="region"][aria-label="About"]');
    assert.ok(reopenedAbout);
    await reportProblem(reopenedAbout, false);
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
