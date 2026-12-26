import { afterEach, expect, spyOn, test } from "bun:test";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { Window, type HTMLButtonElement, type HTMLInputElement } from "happy-dom";
import { act, createElement, type ComponentProps } from "react";
import { createRoot } from "react-dom/client";
import { renderToStaticMarkup } from "react-dom/server";
import { AgentDesktop } from "../src/components/AgentDesktop.tsx";
import { setOnboardingConnectionTab } from "../src/lib/appUiStore.ts";
import { agentDaemon, type DeviceNotification } from "../src/lib/agentDaemon.ts";
import { clearProtocolMismatch, ProtocolMismatch, protocolMismatch, reportRequestProtocolMismatch } from "../src/lib/daemonProtocol.ts";
import { composeDeviceNotification } from "../src/lib/deviceNotifications.ts";
import { daemonBootstrap, resultOf } from "../src/lib/daemonIpc.ts";
import { commands, events, type BootstrapState, type CancellationHandle, type ConnectionScope, type LocalDaemonInfo, type PendingPairingInfo } from "../src/lib/generated/bindings.ts";
import { subscribeNativeEvent } from "../src/lib/nativeEvents.ts";
import { DisplayLanguageProvider } from "../src/lib/i18n/displayLanguage.tsx";
import { connectionState, initializeConnection, pairService, subscribePairingRequests } from "../src/lib/pairing.ts";
import { daemonQueries } from "../src/lib/daemonQueries.ts";
import { emitNativeEvent, installNativeFixture } from "./helpers/native-daemon.ts";
import { fixtureDaemonInstanceId } from "./helpers/native-defaults.ts";

const localDaemon: LocalDaemonInfo = { baseUrl: "http://127.0.0.1:8765", mode: "manual", managed: false, paired: false };
let restoreNative: (() => void) | undefined;
afterEach(() => {
  restoreNative?.();
  restoreNative = undefined;
  setOnboardingConnectionTab("local");
});

function recordNative(options: Parameters<typeof installNativeFixture>[0] = {}, failures: Record<string, unknown> = {}) {
  const calls: { command: string; args: unknown }[] = [];
  const replies = {
    pair_remote_connection: null,
    set_local_daemon_mode: null,
    ensure_local_daemon: { attached: true, managed: false, protocolVersion: 9 },
    local_daemon_pairing_code: null,
    set_desktop_tools_enabled: null,
    show_device_notification: null,
    open_browser: null,
    save_remote_image: "/home/test/Downloads/chart.png",
  };
  const handlers = Object.fromEntries(Object.entries(replies).map(([command, reply]) => [command, (args: unknown) => {
    calls.push({ command, args });
    if (Object.hasOwn(failures, command)) throw failures[command];
    return reply;
  }]));
  restoreNative = installNativeFixture({ ...options, handlers: { ...handlers, ...options.handlers } });
  return calls;
}

async function bootstrapConnection() {
  const bootstrap = await daemonBootstrap();
  initializeConnection(bootstrap);
  return bootstrap;
}

const notificationScope: ConnectionScope = { expectedOrigin: "https://daemon.example", connectionGeneration: "0" };

function showNotification(notification: DeviceNotification, locale: Parameters<typeof composeDeviceNotification>[1]) {
  const { title, body, target } = composeDeviceNotification(notification, locale);
  return resultOf(commands.showDeviceNotification(notificationScope, title, body, target));
}

async function withNativeDesktop(
  bootstrap: BootstrapState,
  props: Omit<ComponentProps<typeof AgentDesktop>, "daemon">,
  run: (browser: Window) => Promise<void>,
) {
  const browser = new Window({ url: "http://127.0.0.1:7322" });
  const globals = {
    window: browser, document: browser.document, localStorage: browser.localStorage,
    HTMLElement: browser.HTMLElement, Element: browser.Element, Node: browser.Node,
    requestAnimationFrame: browser.requestAnimationFrame.bind(browser),
    cancelAnimationFrame: browser.cancelAnimationFrame.bind(browser),
    MutationObserver: browser.MutationObserver,
    IS_REACT_ACT_ENVIRONMENT: true,
  };
  const previous = Object.fromEntries(Object.keys(globals).map(key => [key, Reflect.get(globalThis, key)]));
  Object.assign(globalThis, globals);
  const client = new QueryClient();
  const root = createRoot(browser.document.body as unknown as HTMLElement);
  try {
    await act(async () => root.render(createElement(QueryClientProvider, { client },
      createElement(DisplayLanguageProvider, { preferredLanguages: bootstrap.preferredLanguages, children:
        createElement(AgentDesktop, { ...props, daemon: bootstrap.localDaemon }),
      }))));
    await run(browser);
  } finally {
    try {
      await act(async () => root.unmount());
    } finally {
      client.clear();
      Object.assign(globalThis, previous);
      await browser.close();
    }
  }
}

async function exerciseConnectionSwap(mode: "re-pair" | "switch" | "invalid-connection" | "locked-connection" | "notification" | "onboarding-link" | "onboarding-local" | "onboarding-live-link" | "onboarding-live-exchange"): Promise<unknown> {
  const worker = new Worker(new URL("./helpers/connection-hotswap.ts", import.meta.url));
  try {
    return await new Promise((resolve, reject) => {
      worker.onmessage = event => resolve(event.data);
      worker.onerror = event => reject(event.error ?? new Error(event.message));
      worker.postMessage(mode);
    });
  } finally {
    worker.terminate();
  }
}

test("a startup pairing link takes precedence and shows a TLS failure in Remote setup", async () => {
  expect(await exerciseConnectionSwap("onboarding-link")).toEqual({
    progress: "Pairing from link…",
    pairingControlsVisible: false,
    selected: "Remote",
    error: expect.stringContaining("does not trust the Agent Daemon’s TLS certificate"),
    address: "https://candidate.example",
    decisions: [{ id: "startup-link", decision: "pair" }],
    localCalls: [],
  });
});

test("a live pairing link takes over while local setup is waiting for a pairing code", async () => {
  expect(await exerciseConnectionSwap("onboarding-live-link")).toEqual({
    localCommands: ["set_local_daemon_mode", "ensure_local_daemon", "local_daemon_pairing_code"],
    decisions: [{ id: "live-link", decision: "pair" }],
    error: expect.stringContaining("The pairing code is incorrect or has expired."),
  });
});

test("a live pairing link takes precedence during the Step 1 pairing exchange", async () => {
  expect(await exerciseConnectionSwap("onboarding-live-exchange")).toEqual({
    exchangeStarted: true,
    decisionsBeforeExchange: [],
    decisions: [{ id: "mid-exchange-link", decision: "pair" }],
    progress: "Pairing from link…",
    workspace: "Replacement Bot",
    pairedHost: true,
    pairingProblem: undefined,
  });
});

test("local setup retries the same mode after a partial save and pairs in the same window", async () => {
  const modeWrite = { command: "set_local_daemon_mode", args: { mode: "app-bound", connectionGeneration: "0" } };
  expect(await exerciseConnectionSwap("onboarding-local")).toEqual({
    warning: expect.stringContaining("Exiting Metheus stops local Scheduled Tasks and interrupts active work."),
    beforeSubmit: [],
    modeError: expect.stringContaining("Could not update whether the local Agent Daemon starts when you sign in."),
    selected: "true",
    beforeRetry: [modeWrite],
    progress: "Starting and pairing the local Agent Daemon…",
    workspace: "Replacement Bot",
    sameWindow: true,
    stepOneVisible: false,
    localCalls: [modeWrite, modeWrite,
      { command: "ensure_local_daemon", args: { initialize: true, retry: null, connectionGeneration: "0" } },
      { command: "local_daemon_pairing_code", args: { connectionGeneration: "0" } },
      { command: "pair_local_connection", args: {
        baseUrl: "http://127.0.0.1:8765", code: "local-fixture", localInstanceId: "local-instance", connectionGeneration: "0",
      } },
    ],
  });
});

test("same-origin re-pairing renders fresh queries and replaces Conversation Sync", async () => {
  expect(await exerciseConnectionSwap("re-pair")).toEqual({
    before: "Previous Bot", after: "Replacement Bot", opened: ["0", "1"], cancelled: ["0"],
  });
});

test("a Device Notification clicked before the workspace mounts opens its Bot when ready", async () => {
  expect(await exerciseConnectionSwap("notification")).toEqual({
    workspaceBeforeClick: false, selected: "Notification Bot",
  });
});

test("a switch link uses a localized confirmation before the App sends a decision", async () => {
  const cancel = { id: "cancel-link", decision: "cancel" };
  expect(await exerciseConnectionSwap("switch")).toEqual({
    description: expect.stringContaining("https://candidate.example とペアリングし"),
    beforeCancel: [],
    afterCancel: "Previous Bot",
    beforeConfirm: [cancel],
    afterConfirm: "Replacement Bot",
    decisions: [cancel, { id: "confirm-link", decision: "confirm_switch" }],
  });
});

test("Agent Settings requests use the paired origin and generation and cancel through native IPC", async () => {
  const baseUrl = "https://settings-daemon.example";
  const request = Promise.withResolvers<{ scope: ConnectionScope; cancellationId: string; request: { path: string } }>();
  const cancelled = Promise.withResolvers<CancellationHandle>();
  const response = Promise.withResolvers<never>();
  recordNative({ baseUrl, bootstrap: { connectionGeneration: "13" }, handlers: {
    register_daemon_request: () => null,
    daemon_json_request: args => {
      request.resolve(args as Awaited<typeof request.promise>);
      return response.promise;
    },
    cancel_daemon_request: ({ handle }) => {
      cancelled.resolve(handle as CancellationHandle);
      response.reject({ code: "shell_daemon_unreachable" });
      return null;
    },
  } });
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: Infinity } } });
  const options = daemonQueries.settings({ expectedOrigin: baseUrl, connectionGeneration: "13" });
  const previousClient = new QueryClient();
  previousClient.setQueryData(daemonQueries.settings({ expectedOrigin: baseUrl, connectionGeneration: "12" }).queryKey, {
    active: null, storedCredentials: { openai: false, anthropic: false }, writable: true,
  });
  const fetchSettings = client.fetchQuery(options);
  const fetchOutcome = fetchSettings.catch((error: unknown) => error);
  try {
    const sent = await Promise.race([request.promise, fetchSettings.then(() => { throw new Error("The new connection reused cached settings."); })]);
    expect(sent).toMatchObject({
      scope: { expectedOrigin: baseUrl, connectionGeneration: "13" },
      cancellationId: expect.any(String),
      request: { path: "/settings" },
    });
    await client.cancelQueries({ queryKey: options.queryKey });
    expect(await cancelled.promise).toEqual({ ...sent.scope, cancellationId: sent.cancellationId });
    expect(await fetchOutcome).toMatchObject({ message: "CancelledError" });
  } finally {
    client.clear();
    previousClient.clear();
  }
});

test("bootstrap preserves OS language preference order and returns public connection metadata", async () => {
  const baseUrl = "https://service.example";
  const preferredLanguages = ["fr-FR", "zh-HK", "en-GB"];
  recordNative({ baseUrl, bootstrap: { preferredLanguages } });
  const payload = await daemonBootstrap();
  expect(payload).toMatchObject({ baseUrl, paired: true, preferredLanguages });
  expect(payload).not.toHaveProperty("token");
});

test("HTTPS pairing sends the address and pairing code through IPC", async () => {
  const calls = recordNative();
  await bootstrapConnection();
  await pairService({ serviceUrl: "https://service.example", code: "fixture-code" });
  expect(calls).toEqual([{
    command: "pair_remote_connection", args: { baseUrl: "https://service.example", code: "fixture-code", connectionGeneration: "0" },
  }]);
});

test.each([
  { code: "request_pairing_secret_failed", message: "English operator diagnostic" },
  { code: "pairing_code_rejected", message: "The pairing code is invalid or expired", field: "code" },
])("native pairing forwards $code from the Agent Daemon", async problem => {
  recordNative({}, { pair_remote_connection: problem });
  await expect(resultOf(commands.pairRemoteConnection("https://service.example", "fixture-code", "0"))).rejects.toEqual(problem);
});

test("startup and live pairing metadata are delivered once per pending request", async () => {
  const startup = { id: "startup", serviceUrl: "https://service.example", connectionGeneration: "0", requiresConfirmation: false };
  const live = { ...startup, id: "live" };
  let pending: PendingPairingInfo = startup;
  recordNative({ handlers: { pending_pairing_request: () => pending } });
  const dropped = subscribePairingRequests(() => { throw new Error("stale subscription"); }, () => {});
  dropped();
  const received: PendingPairingInfo[] = [];
  const ready = Promise.withResolvers<void>();
  const delivered = Promise.withResolvers<void>();
  const unsubscribe = subscribePairingRequests(request => {
    received.push(request);
    if (request.id === startup.id) ready.resolve();
    else delivered.resolve();
  }, delivered.reject);
  try {
    await ready.promise;
    pending = live;
    emitNativeEvent("pairing-request-available", null);
    emitNativeEvent("pairing-request-available", null);
    await delivered.promise;
    expect(received).toEqual([startup, live]);
  } finally {
    unsubscribe();
  }
});

test("generated commands route browser opening and propagate native URL validation", async () => {
  const url = "https://service.example/docs";
  const problem = { code: "shell_browser_link_authenticated", message: "Browser URL contains an access token", field: "value" };
  const calls = recordNative({}, { open_browser: problem });
  await expect(resultOf(commands.openBrowser(url))).rejects.toEqual(problem);
  expect(calls).toEqual([{ command: "open_browser", args: { value: url } }]);
});

test("IPC failures before a command runs expose a shell code", async () => {
  recordNative({}, { open_browser: "IPC argument was invalid" });
  await expect(resultOf(commands.openBrowser("https://example.com/docs"))).rejects.toMatchObject({ code: "shell_command_failed" });
});

test("removing an invalid startup connection requires confirmation and permits fresh pairing", async () => {
  expect(await exerciseConnectionSwap("invalid-connection")).toEqual({
    controlsBlocked: true, afterCancel: [], controlsReady: true, decisions: ["reset_invalid", "1"], paired: true,
  });
});

test("a locked keychain only offers a retry until an invalid connection is identified", async () => {
  expect(await exerciseConnectionSwap("locked-connection")).toEqual({
    controlsBlocked: true, afterCancel: ["reload"], controlsReady: true, decisions: ["reload", "reset_invalid", "1"], paired: true,
  });
});

test("the pairing screen renders a startup keychain problem in the Display Language", async () => {
  const error = { code: "shell_keychain_unavailable", message: "Keychain load failed", output: "Secret Service is locked" };
  const worker = new Worker(new URL("./helpers/keychain-startup.ts", import.meta.url));
  try {
    const result = await new Promise((resolve, reject) => {
      worker.onmessage = event => resolve(event.data);
      worker.onerror = event => reject(event.error ?? new Error(event.message));
      worker.postMessage(error);
    });
    expect(result).toEqual({
      initial: { message: expect.stringContaining("キーチェーンを開けませんでした"), expanded: false, summary: "詳細" },
      expanded: true, detail: expect.stringContaining(error.output),
    });
    expect(result).not.toHaveProperty("initial.message", expect.stringContaining(error.message));
  } finally {
    worker.terminate();
  }
});

test("Remote submits a loopback HTTP container address without Local IPC calls", async () => {
  const calls = recordNative();
  const bootstrap = await bootstrapConnection();
  await withNativeDesktop(bootstrap, { paired: false, baseUrl: bootstrap.localDaemon.baseUrl }, async browser => {
    const document = browser.document;
    expect(document.querySelector('[role="tab"][aria-selected="true"]')?.textContent).toContain("Local");
    expect(document.body.textContent).toContain("Step 1 of 2");
    expect(document.querySelector('input[type="url"]')).toBeNull();
    const remote = [...document.querySelectorAll<HTMLButtonElement>('[role="tab"]')].find(tab => tab.textContent?.trim() === "Remote");
    await act(async () => remote!.click());
    const address = document.querySelector<HTMLInputElement>('input[type="url"]')!;
    expect(address.value).toBe("");
    expect(document.body.textContent).toContain("metheus://pair");
    expect(document.body.textContent).not.toContain("Run with app");
    await act(async () => {
      const setValue = Object.getOwnPropertyDescriptor(browser.HTMLInputElement.prototype, "value")!.set!;
      setValue.call(address, "http://127.0.0.1:8766");
      address.dispatchEvent(new browser.Event("input", { bubbles: true }));
      const code = document.querySelector<HTMLInputElement>("#pairing-code")!;
      setValue.call(code, "fixture-code");
      code.dispatchEvent(new browser.Event("input", { bubbles: true }));
    });
    await act(async () => document.querySelector<HTMLButtonElement>('button[type="submit"]')!.click());
    expect(calls.map(call => call.command)).toEqual(["set_desktop_tools_enabled", "pair_remote_connection"]);
    expect(calls[1]?.args).toMatchObject({ baseUrl: "http://127.0.0.1:8766", code: "fixture-code" });
  });
});

test("a loopback URL without a local pairing identity uses the remote exchange", async () => {
  const calls = recordNative();
  await bootstrapConnection();
  await pairService({ serviceUrl: localDaemon.baseUrl, code: "fixture-code" });
  expect(calls).toEqual([
    { command: "pair_remote_connection", args: { baseUrl: localDaemon.baseUrl, code: "fixture-code", connectionGeneration: "0" } },
  ]);
});

test("a blank manual pairing code is reported on the pairing code field", async () => {
  const calls = recordNative();
  const bootstrap = await bootstrapConnection();
  await pairService({ serviceUrl: "https://daemon.example", code: " " });
  const { problem } = connectionState();
  expect(problem).toMatchObject({ code: "shell_pairing_code_invalid", field: "code" });
  expect(calls).toEqual([]);
  setOnboardingConnectionTab("remote");
  const html = renderToStaticMarkup(createElement(QueryClientProvider, { client: new QueryClient() },
    createElement(DisplayLanguageProvider, { preferredLanguages: ["ja"], children:
      createElement(AgentDesktop, { daemon: bootstrap.localDaemon, paired: false, baseUrl: "https://daemon.example", pairingError: problem }),
    })));
  expect(html).toContain('aria-describedby="pairing-code-error"');
  expect(html).toContain("Agent Daemon が発行した有効なペアリングコードを入力してください。");
});

test("the pairing form flags another service's address using the native response", async () => {
  const baseUrl = "https://other-service.example";
  const calls = recordNative({}, {
    pair_remote_connection: {
      code: "shell_daemon_response_invalid", field: "baseUrl", message: "Native health diagnostic",
    },
  });
  const bootstrap = await bootstrapConnection();
  const fetcher = spyOn(globalThis, "fetch").mockRejectedValue(new TypeError("Cross-origin fetch blocked"));
  try {
    await pairService({ serviceUrl: baseUrl, code: "fixture-code" });
    const { problem } = connectionState();
    expect(problem).toEqual({ code: "desktop_not_agent_daemon", field: "baseUrl" });
    expect(fetcher).not.toHaveBeenCalled();
    setOnboardingConnectionTab("remote");
    await withNativeDesktop(bootstrap, { paired: false, baseUrl, pairingError: problem }, async browser => {
      const address = browser.document.querySelector('input[type="url"]')!;
      const description = browser.document.getElementById(address.getAttribute("aria-describedby")!)!;
      expect(description.textContent).toContain("This address does not point to an Agent Daemon.");
      const input = browser.document.querySelector<HTMLInputElement>("#pairing-code")!;
      await act(async () => {
        const setValue = Object.getOwnPropertyDescriptor(browser.HTMLInputElement.prototype, "value")!.set!;
        setValue.call(input, "fixture-code");
        input.dispatchEvent(new browser.Event("input", { bubbles: true }));
      });
      const retry = [...browser.document.querySelectorAll("button")].find(button => button.textContent === "Try again");
      expect(retry).toBeDefined();
      await act(async () => retry!.click());
      expect(calls.filter(call => call.command === "pair_remote_connection")).toEqual([
        { command: "pair_remote_connection", args: { baseUrl, code: "fixture-code", connectionGeneration: "0" } },
        { command: "pair_remote_connection", args: { baseUrl, code: "fixture-code", connectionGeneration: "0" } },
      ]);
    });
  } finally {
    fetcher.mockRestore();
  }
});

test("a connection that responds as another service shows the wrong-address explanation", async () => {
  const baseUrl = "https://other-service.example";
  recordNative({ baseUrl });
  const bootstrap = await bootstrapConnection();
  const browser = new Window({ url: "http://127.0.0.1:7322" });
  const globals = {
    window: browser, document: browser.document, localStorage: browser.localStorage,
    IS_REACT_ACT_ENVIRONMENT: true,
  };
  const previous = Object.fromEntries(Object.keys(globals).map(key => [key, Reflect.get(globalThis, key)]));
  Object.assign(globalThis, globals);
  const fetcher = spyOn(globalThis, "fetch").mockImplementation((async (_input: string | URL | Request) => Response.json({ service: "other-service" })) as typeof fetch);
  const client = new QueryClient({ defaultOptions: { queries: { retryDelay: 0 } } });
  const root = createRoot(browser.document.body as unknown as HTMLElement);
  try {
    await act(async () => root.render(createElement(QueryClientProvider, { client },
      createElement(DisplayLanguageProvider, { preferredLanguages: ["en"], children:
        createElement(AgentDesktop, { daemon: bootstrap.localDaemon, paired: true, baseUrl }),
      }))));
    await act(async () => {
      await client.getQueryCache().find({ queryKey: ["daemon-protocol", baseUrl] })?.promise?.catch(() => undefined);
      await Bun.sleep(15);
    });
    expect(browser.document.querySelector('[role="alert"]')?.textContent).toContain("This address does not point to an Agent Daemon.");
  } finally {
    await act(async () => root.unmount());
    client.clear();
    fetcher.mockRestore();
    Object.assign(globalThis, previous);
    await browser.close();
  }
});

test("local setup saves the default mode on submit and retries launch failures", async () => {
  const problem = { code: "shell_local_daemon_start_failed", message: "OS launch failed", output: "Permission denied" };
  const baseUrl = "http://127.0.0.1:8765";
  const failures: Record<string, unknown> = {
    ensure_local_daemon: problem,
    local_daemon_pairing_code: { code: "protocol_version_mismatch", protocolVersion: 6, baseUrl },
  };
  const calls = recordNative({ bootstrap: { preferredLanguages: ["ja"] } }, failures);
  const bootstrap = await bootstrapConnection();
  try {
    await withNativeDesktop(bootstrap, { paired: false, baseUrl: localDaemon.baseUrl }, async browser => {
      const click = async (label: string) => {
        const button = [...browser.document.querySelectorAll<HTMLButtonElement>("button")].find(button => button.textContent?.trim() === label);
        expect(button).toBeDefined();
        await act(async () => button!.click());
      };
      expect(calls.map(call => call.command)).toEqual(["set_desktop_tools_enabled"]);
      expect(browser.document.querySelector('button[aria-pressed="true"]')?.textContent).toContain("バックグラウンドサービス");
      await click("ローカルの Agent Daemon を起動してペアリング");
      expect(calls.slice(1)).toEqual([
        { command: "set_local_daemon_mode", args: { mode: "background", connectionGeneration: "0" } },
        { command: "ensure_local_daemon", args: { initialize: true, retry: null, connectionGeneration: "0" } },
      ]);
      expect(browser.document.body.textContent).toContain("ローカルの Agent Daemon を起動できませんでした");
      expect(browser.document.querySelector("details blockquote")?.textContent).toBe(problem.output);
      expect(browser.document.body.textContent).not.toContain(problem.message);
      delete failures.ensure_local_daemon;
      await click("ローカルの Agent Daemon を起動してペアリング");
      expect(calls.filter(call => call.command === "ensure_local_daemon")).toEqual([
        { command: "ensure_local_daemon", args: { initialize: true, retry: null, connectionGeneration: "0" } },
        { command: "ensure_local_daemon", args: { initialize: true, retry: true, connectionGeneration: "0" } },
      ]);
      expect(calls.at(-1)).toEqual({ command: "local_daemon_pairing_code", args: { connectionGeneration: "0" } });
      expect(browser.document.querySelector("details blockquote")).toBeNull();
      expect(browser.document.body.textContent).toContain("Agent Daemon を更新");
      expect(browser.document.body.textContent).toContain("プロトコル 6");
    });
  } finally {
    const mismatch = protocolMismatch(baseUrl);
    if (mismatch) clearProtocolMismatch(mismatch);
  }
});

test("credential notifications send an address and route their native activation", async () => {
  const calls = recordNative();
  const address = {
    bot: "ab193370-7814-45b9-9f33-6af3cf97818b",
    requestId: "63864e01-c061-4b58-bc36-1383b333cef5",
  };
  const detail = { ...address, destination: "conversation" } as const;
  await showNotification({
    botName: "Reports", kind: "credential_request_required", sequence: "1", ...detail,
  }, "ja");
  expect(calls).toEqual([{
    command: "show_device_notification",
    args: { scope: notificationScope, title: "Reports · Metheus", body: "会話で認証情報リクエストが待機しています。", target: detail },
  }]);
  const received: unknown[] = [];
  const listening = Promise.withResolvers<void>();
  const stop = subscribeNativeEvent(events.deviceNotificationOpened, target => received.push(target), listening.reject, listening.resolve);
  await listening.promise;
  emitNativeEvent("device-notification-opened", { ...detail, scope: notificationScope });
  stop();
  emitNativeEvent("device-notification-opened", { ...detail, scope: notificationScope });
  expect(received).toEqual([{ ...detail, scope: notificationScope }]);
});

const reports = { botName: "Reports", sequence: "1", bot: "ab193370-7814-45b9-9f33-6af3cf97818b", destination: "conversation" } as const;
const localizedNotifications = [
  [{ ...reports, kind: "background_result" }, "バックグラウンド作業の結果を会話で確認できます。"],
  [{ ...reports, kind: "approval_required" }, "会話で操作の承認を待っています。"],
  [{ ...reports, kind: "desktop_approval_required" }, "対象デバイスで操作の承認を待っています。"],
] satisfies [DeviceNotification, string][];
for (const [notification, body] of localizedNotifications) {
  test(`${notification.kind} notifications send app-written text in the Display Language`, async () => {
    const calls = recordNative();
    await showNotification(notification, "ja");
    expect(calls).toEqual([{
      command: "show_device_notification", args: { scope: notificationScope, title: "Reports · Metheus", body, target: null },
    }]);
  });
}

test("failure notifications follow the Display Language and preserve the Conversation target", async () => {
  const calls = recordNative();
  const target = {
    bot: "ab193370-7814-45b9-9f33-6af3cf97818b",
    destination: "conversation",
  } as const;
  const notification: DeviceNotification = { botName: "Reports", sequence: "1", kind: "actionable_failure", ...target } as const;
  await showNotification(notification, "en");
  await showNotification(notification, "zh-Hant");
  expect(calls.map(call => call.args)).toEqual([
    { scope: notificationScope, title: "Reports · Metheus", body: "An operation failed. Open the Conversation for details.", target: { ...target, requestId: null, destination: "conversation" } },
    { scope: notificationScope, title: "Reports · Metheus", body: "操作失敗。請開啟對話查看詳細資訊。", target: { ...target, requestId: null, destination: "conversation" } },
  ]);
});

test("scheduled and chat failures send their typed destinations", async () => {
  const calls = recordNative();
  const bot = "ab193370-7814-45b9-9f33-6af3cf97818b";
  await showNotification({ ...reports, bot, kind: "actionable_failure", destination: "scheduled_tasks" }, "ja");
  await showNotification({ ...reports, bot, kind: "actionable_failure", destination: "conversation" }, "en");
  expect(calls.map(call => call.args)).toEqual([
    {
      scope: notificationScope, title: "Reports · Metheus",
      body: "スケジュールタスクに失敗しました。スケジュールタスクを開いて詳細を確認してください。",
      target: { bot, destination: "scheduled_tasks", requestId: null },
    },
    {
      scope: notificationScope, title: "Reports · Metheus", body: "An operation failed. Open the Conversation for details.",
      target: { bot, destination: "conversation", requestId: null },
    },
  ]);
});

test("background result notifications pass the Bot summary through verbatim", async () => {
  const calls = recordNative();
  const summary = "  Which build should I check?\n「Release」 {next}  ";
  await showNotification({
    ...reports, kind: "background_result", summary,
  }, "ja");
  expect(calls).toEqual([{
    command: "show_device_notification", args: { scope: notificationScope, title: "Reports · Metheus", body: summary, target: null },
  }]);
});

test.each(["HTTP request", "native attachment download"])("a paired 409 from the %s opens the App upgrade screen", async path => {
  const baseUrl = "https://protocol-ten.example";
  const respondWithMismatch = (_url: string | URL | Request, options?: RequestInit) => {
    expect(new Headers(options?.headers).get("x-metheus-protocol-version")).toBe("9");
    return Response.json({
      code: "protocol_version_mismatch",
      message: "the desktop and Agent Daemon protocol versions must match",
      protocolVersion: 10,
    }, { status: 409 });
  };
  recordNative({ baseUrl, bootstrap: { preferredLanguages: ["en"] } });
  const bootstrap = await bootstrapConnection();
  const download = spyOn(commands, "downloadDaemonAttachment").mockResolvedValue({ status: "ok", data: {
    connectionGeneration: "0", status: 409, outcome: { kind: "protocol_mismatch", protocolVersion: 10 },
  } });
  const fetcher = spyOn(globalThis, "fetch").mockImplementation((async (input: string | URL | Request, options?: RequestInit) => {
    // Keep the startup probe from supplying the mismatch under test.
    if (String(input) === `${baseUrl}/health`) {
      const signal = options?.signal;
      if (!signal) throw new Error("Expected the health request to be cancellable");
      signal.throwIfAborted();
      return new Promise<Response>((_, reject) => {
        signal.addEventListener("abort", () => reject(signal.reason), { once: true });
      });
    }
    expect(path).toBe("HTTP request");
    return respondWithMismatch(input, options);
  }) as typeof fetch);
  try {
    await withNativeDesktop(bootstrap, { paired: true, baseUrl }, async browser => {
      expect(browser.document.body.textContent).not.toContain("On the computer running the Agent Daemon");
      await act(async () => {
        const scope = { expectedOrigin: baseUrl, connectionGeneration: bootstrap.connectionGeneration };
        const request = path === "HTTP request" ? agentDaemon.bots(undefined, scope) : agentDaemon.saveAttachment(
          "ab193370-7814-45b9-9f33-6af3cf97818b", "e30e61e5-aaea-4840-a622-ebe5167d4df5", "report.txt", undefined, scope,
        );
        await expect(request).rejects.toBeInstanceOf(ProtocolMismatch);
      });
      expect(download).toHaveBeenCalledTimes(path === "HTTP request" ? 0 : 1);
      expect(browser.document.querySelector("#upgrade-title")?.textContent).toBe("Update Metheus");
      const versions = Object.fromEntries([...browser.document.querySelectorAll("dt")].map(label => [
        label.textContent, label.nextElementSibling?.textContent,
      ]));
      expect(versions).toEqual({ Metheus: "Protocol 9", "Agent Daemon": "Protocol 10" });
    });
  } finally {
    const mismatch = protocolMismatch(baseUrl);
    if (mismatch) clearProtocolMismatch(mismatch);
    fetcher.mockRestore();
    download.mockRestore();
  }
});

test.each([
  { alreadyReady: true, action: "Install and restart", expected: ["0.2.0"] },
  { alreadyReady: false, action: "Check for updates", expected: ["check", "0.2.0"] },
])("the protocol upgrade screen uses the shared installer ($action)", async ({ alreadyReady, action, expected }) => {
  const baseUrl = "https://newer-daemon.example";
  const updateCalls: unknown[] = [];
  const release = { version: "0.2.0", protocolVersion: 10 };
  let ready = alreadyReady ? release : null;
  recordNative({ handlers: {
    app_update_state: () => ({ activity: { kind: "idle" }, ready, recovery: null }),
    probe_daemon_protocol: () => ({ connectionGeneration: "0", protocolVersion: 10, instanceId: fixtureDaemonInstanceId }),
    check_for_app_update: () => { updateCalls.push("check"); ready = release; return null; },
    install_update: args => { updateCalls.push((args as { version: string }).version); return null; },
  } });
  const bootstrap = await bootstrapConnection();
  const mismatch = reportRequestProtocolMismatch(baseUrl, 10, bootstrap.protocol.version);
  try {
    await withNativeDesktop(bootstrap, { paired: false, baseUrl }, async browser => {
      const button = [...browser.document.querySelectorAll("button")].find(button => button.textContent?.trim() === action);
      expect(button).toBeDefined();
      await act(async () => button!.click());
      expect(updateCalls).toEqual([...expected]);
    });
  } finally {
    clearProtocolMismatch(mismatch);
  }
});

test("remote image saves use the native downloader without sending the paired token", async () => {
  const url = "https://images.example/chart.png";
  const name = "chart";
  const calls = recordNative({ baseUrl: "https://service.example" });
  expect(await resultOf(commands.saveRemoteImage(url, name))).toBe("/home/test/Downloads/chart.png");
  expect(calls).toEqual([{ command: "save_remote_image", args: { url, name } }]);
});
