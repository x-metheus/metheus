import { expect, spyOn, test } from "bun:test";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import vm from "node:vm";
import { Window, type HTMLButtonElement, type HTMLInputElement } from "happy-dom";
import { act, createElement, type ComponentProps } from "react";
import { createRoot } from "react-dom/client";
import { renderToStaticMarkup } from "react-dom/server";
import { AgentDesktop } from "../src/components/AgentDesktop.tsx";
import { agentDaemon, type DeviceNotification } from "../src/lib/agentDaemon.ts";
import { clearProtocolMismatch, ProtocolMismatch, protocolMismatch } from "../src/lib/daemonProtocol.ts";
import { composeDeviceNotification } from "../src/lib/deviceNotifications.ts";
import { DisplayLanguageProvider } from "../src/lib/i18n/displayLanguage.tsx";
import { connectionState, pairService } from "../src/lib/pairing.ts";
import type { Shell } from "../src/lib/shell.ts";
import { install, nativeShellSource } from "./helpers/native-shell.ts";

async function withNativeDesktop(
  shell: Shell,
  props: Omit<ComponentProps<typeof AgentDesktop>, "daemon">,
  run: (browser: Window) => Promise<void>,
) {
  const browser = new Window({ url: "http://127.0.0.1:7322" });
  const globals = {
    window: browser, document: browser.document, localStorage: browser.localStorage,
    HTMLElement: browser.HTMLElement, Element: browser.Element, Node: browser.Node,
    IS_REACT_ACT_ENVIRONMENT: true, __METHEUS_SHELL__: shell,
  };
  const previous = Object.fromEntries(Object.keys(globals).map(key => [key, Reflect.get(globalThis, key)]));
  Object.assign(globalThis, globals);
  const client = new QueryClient();
  const root = createRoot(browser.document.body as unknown as HTMLElement);
  try {
    await act(async () => root.render(createElement(QueryClientProvider, { client },
      createElement(DisplayLanguageProvider, { preferredLanguages: shell.preferredLanguages, children:
        createElement(AgentDesktop, { ...props, daemon: shell.agentDaemon }),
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

test("native startup exposes preferred OS languages in order without an IPC call", () => {
  const { shell, calls } = install({ preferredLanguages: ["fr-FR", "zh-HK", "en-GB"] });
  expect(shell.preferredLanguages).toEqual(["fr-FR", "zh-HK", "en-GB"]);
  expect(calls).toEqual([]);
});

test("remote connection storage leaves local startup alone", async () => {
  const { shell, calls } = install();
  await shell.service.store("https://service.example", "paired-device-fixture");
  expect(shell.agentDaemon.paired).toBe(false);
  expect(calls.map(call => call.command)).toEqual(["store_connection"]);
});

test("HTTPS pairing stays in the native shell", async () => {
  const { shell, calls } = install({}, () => {
    throw new Error("Pairing used the WebView network");
  });
  await shell.service.pair!("https://service.example", "fixture-code");
  expect(calls).toEqual([{
    command: "pair_remote_connection",
    args: { baseUrl: "https://service.example", code: "fixture-code" },
  }]);
  expect(shell.service.deviceToken()).toBeUndefined();
});

test.each([
  { code: "request_pairing_secret_failed", message: "English operator diagnostic" },
  { code: "pairing_code_rejected", message: "The pairing code is invalid or expired", field: "code" },
])("native pairing forwards $code from the Agent Daemon", async problem => {
  const { shell } = install({}, undefined, { pair_remote_connection: problem });
  await expect(shell.service.pair!("https://service.example", "fixture-code")).rejects.toEqual(problem);
});

test("checking a saved local pairing does not request initialization", async () => {
  const { shell, calls } = install({ localDaemon: { baseUrl: "http://127.0.0.1:8765", autostart: true, paired: true } });
  expect(await shell.agentDaemon.ensure(false)).toEqual({ attached: true });
  await shell.setDesktopToolsEnabled(false);
  expect(calls).toEqual([
    { command: "ensure_local_daemon", args: { initialize: false } },
    { command: "set_desktop_tools_enabled", args: { enabled: false } },
  ]);
});

test("startup pairing survives a subscription replaced before the microtask runs", async () => {
  const pairing = { serviceUrl: "https://service.example", code: "fixture-code" };
  const { shell } = install({ pairing });
  const discarded = shell.pairing.onRequest(() => { throw new Error("stale subscription"); });
  discarded();
  const received: unknown[] = [];
  shell.pairing.onRequest(request => received.push(request));
  await Promise.resolve();
  expect(received).toEqual([pairing]);
});

test("native adapter leaves the shell unavailable when Tauri IPC is missing", () => {
  const window = {};
  vm.runInNewContext(`(${nativeShellSource})({})`, { window });
  expect(window).toEqual({});
});

test("native shell keeps the WebView fetch implementation", () => {
  expect(install().window.fetch).toBe(globalThis.fetch);
});

test("IPC failures before a command runs expose a shell code without raw invocation text", async () => {
  const { shell } = install({}, undefined, { open_browser: "IPC argument was invalid" });
  await expect(shell.browser.open("https://example.com/docs")).rejects.toEqual({
    code: "shell_command_failed", message: "Native command failed: open_browser",
  });
});

test("native attachment saves authenticated bytes and returns the Downloads collision path without opening a browser", async () => {
  const requests: { url: string; options: RequestInit | undefined }[] = [];
  const fetcher = (async (input: string | URL | Request, options?: RequestInit) => {
    requests.push({ url: String(input), options });
    return new Response("report bytes");
  }) as typeof fetch;
  const { shell, calls } = install({ connection: { baseUrl: "https://service.example", token: "private-token" } }, fetcher);
  const paths = [
    "/bots/ab193370-7814-45b9-9f33-6af3cf97818b/attachments/e30e61e5-aaea-4840-a622-ebe5167d4df5",
  ];
  for (const path of paths) {
    expect(await shell.attachments.save(path, "report.txt")).toBe("/home/test/Downloads/1-report.txt");
    await expect(shell.attachments.save(`https://foreign.example${path}`, "report.txt")).rejects.toMatchObject({ code: "shell_attachment_source_invalid", message: expect.any(String) });
  }
  await expect(shell.attachments.save("/api/attachments/att_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "report.txt")).rejects.toMatchObject({ code: "shell_attachment_source_invalid", message: expect.any(String) });
  expect(requests).toEqual(paths.map(path => ({ url: `https://service.example${path}`,
    options: { headers: { authorization: "Bearer private-token", "x-metheus-protocol-version": "1" }, redirect: "error", cache: "no-store" },
  })));
  expect(calls.filter(call => call.command === "save_attachment").map(call => call.args)).toEqual(paths.map(() => ({
    filename: "report.txt", bytes: Array.from(new TextEncoder().encode("report bytes")),
  })));
  await expect(shell.browser.open("https://service.example/file?access_token=private-token")).rejects.toMatchObject({ code: "shell_browser_link_authenticated", message: expect.any(String) });
  expect(calls.filter(call => call.command === "open_browser")).toEqual([]);
  await shell.browser.open("https://example.com/docs");
  expect(calls.filter(call => call.command === "open_browser")).toEqual([{ command: "open_browser", args: { value: "https://example.com/docs" } }]);
});

test("native shell carries a startup keychain problem through storage and certificate diagnosis", async () => {
  const error = { code: "shell_keychain_unavailable" as const, message: "Keychain load failed", output: "Secret Service is locked" };
  const { shell } = install({ error, revoked: "https://service.example" });
  expect(shell.service.status()).toEqual({ error, revoked: true });
  await expect(shell.service.store("https://service.example", "fixture-token")).rejects.toEqual(error);
  expect(await shell.service.certificateUntrusted("https://service.example")).toBe(true);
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

test("a blank manual pairing code is reported on the pairing code field", async () => {
  const { shell, calls } = install({ preferredLanguages: ["ja"] });
  const previous = globalThis.__METHEUS_SHELL__;
  globalThis.__METHEUS_SHELL__ = shell;
  try {
    await pairService({ serviceUrl: "https://daemon.example", code: " " });
    const { problem } = connectionState();
    expect(problem).toMatchObject({ code: "shell_pairing_code_invalid", field: "code" });
    expect(calls).toEqual([]);
    const html = renderToStaticMarkup(createElement(QueryClientProvider, { client: new QueryClient() },
      createElement(DisplayLanguageProvider, { preferredLanguages: ["ja"], children:
        createElement(AgentDesktop, { daemon: shell.agentDaemon, paired: false, baseUrl: "https://daemon.example", pairingError: problem }),
      })));
    expect(html).toContain('aria-describedby="pairing-code-error"');
    expect(html).toContain("Agent Daemon が発行した有効なペアリングコードを入力してください。");
  } finally {
    globalThis.__METHEUS_SHELL__ = previous;
  }
});

test("the pairing form flags another service's address using the native response", async () => {
  const baseUrl = "https://other-service.example";
  const { shell, calls } = install({}, undefined, {
    pair_remote_connection: {
      code: "shell_daemon_response_invalid", field: "baseUrl", message: "Native health diagnostic",
    },
  });
  const previous = globalThis.__METHEUS_SHELL__;
  globalThis.__METHEUS_SHELL__ = shell;
  const fetcher = spyOn(globalThis, "fetch").mockRejectedValue(new TypeError("Cross-origin fetch blocked"));
  try {
    await pairService({ serviceUrl: baseUrl, code: "fixture-code" });
    const { problem } = connectionState();
    expect(problem).toEqual({ code: "desktop_not_agent_daemon", field: "baseUrl" });
    expect(fetcher).not.toHaveBeenCalled();
    await withNativeDesktop(shell, { paired: false, baseUrl, pairingError: problem }, async browser => {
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
        { command: "pair_remote_connection", args: { baseUrl, code: "fixture-code" } },
        { command: "pair_remote_connection", args: { baseUrl, code: "fixture-code" } },
      ]);
    });
  } finally {
    fetcher.mockRestore();
    globalThis.__METHEUS_SHELL__ = previous;
  }
});

test("a connection that responds as another service shows the wrong-address explanation", async () => {
  const baseUrl = "https://other-service.example";
  const { shell } = install({ protocolVersion: 6, connection: { baseUrl, token: "fixture-pairing" } });
  const browser = new Window({ url: "http://127.0.0.1:7322" });
  const globals = {
    window: browser, document: browser.document, localStorage: browser.localStorage,
    IS_REACT_ACT_ENVIRONMENT: true, __METHEUS_SHELL__: shell,
  };
  const previous = Object.fromEntries(Object.keys(globals).map(key => [key, Reflect.get(globalThis, key)]));
  Object.assign(globalThis, globals);
  const fetcher = spyOn(globalThis, "fetch").mockImplementation((async (_input: string | URL | Request) => Response.json({ service: "other-service" })) as typeof fetch);
  const client = new QueryClient({ defaultOptions: { queries: { retryDelay: 0 } } });
  const root = createRoot(browser.document.body as unknown as HTMLElement);
  try {
    await act(async () => root.render(createElement(QueryClientProvider, { client },
      createElement(DisplayLanguageProvider, { preferredLanguages: ["en"], children:
        createElement(AgentDesktop, { daemon: shell.agentDaemon, paired: true, baseUrl }),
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

test("a local launch failure renders system detail and a working retry in the app", async () => {
  const problem = { code: "shell_local_daemon_start_failed", message: "OS launch failed", output: "Permission denied" };
  const baseUrl = "http://127.0.0.1:8765";
  const failures: Record<string, unknown> = {
    ensure_local_daemon: problem,
    local_daemon_pairing_code: { code: "protocol_version_mismatch", protocolVersion: 5, baseUrl },
  };
  const { shell, calls } = install({ protocolVersion: 6, preferredLanguages: ["ja"] }, undefined, failures);
  try {
    await withNativeDesktop(shell, { paired: false, baseUrl: shell.service.baseUrl() }, async browser => {
      const click = async (label: string) => {
        const button = [...browser.document.querySelectorAll<HTMLButtonElement>("button")].find(button => button.textContent?.trim() === label);
        expect(button).toBeDefined();
        await act(async () => button!.click());
      };
      await click("ローカルの Agent Daemon を確認");
      expect(browser.document.body.textContent).toContain("ローカルの Agent Daemon を起動できませんでした");
      expect(browser.document.querySelector("details blockquote")?.textContent).toBe(problem.output);
      expect(browser.document.body.textContent).not.toContain(problem.message);
      delete failures.ensure_local_daemon;
      await click("再試行");
      expect(calls.filter(call => call.command === "ensure_local_daemon")).toEqual([
        { command: "ensure_local_daemon", args: { initialize: true } },
        { command: "ensure_local_daemon", args: { initialize: true, retry: true } },
      ]);
      expect(browser.document.querySelector("details blockquote")).toBeNull();
      await click("ローカルの Agent Daemon とペアリング");
      expect(browser.document.body.textContent).toContain("Agent Daemon を更新");
      expect(browser.document.body.textContent).toContain("プロトコル 5");
    });
  } finally {
    const mismatch = protocolMismatch(baseUrl);
    if (mismatch) clearProtocolMismatch(mismatch);
  }
});

test("native attachment command failures reach the desktop with their code and system detail", async () => {
  const baseUrl = "https://attachment.example";
  const problem = { code: "shell_download_save_failed", message: "Could not write the download", output: "Permission denied" };
  const { shell } = install({ connection: { baseUrl, token: "fixture-token" } },
    async () => new Response("attachment"), { save_attachment: problem });
  const previous = globalThis.__METHEUS_SHELL__;
  globalThis.__METHEUS_SHELL__ = shell;
  try {
    await expect(agentDaemon.saveAttachment("ab193370-7814-45b9-9f33-6af3cf97818b", "e30e61e5-aaea-4840-a622-ebe5167d4df5", "report.txt"))
      .rejects.toEqual(problem);
  } finally {
    globalThis.__METHEUS_SHELL__ = previous;
  }
});

test("credential notifications send an address and route their native activation", async () => {
  const { shell, window, calls } = install();
  const address = {
    bot: "ab193370-7814-45b9-9f33-6af3cf97818b",
    requestId: "63864e01-c061-4b58-bc36-1383b333cef5",
  };
  const detail = { ...address, toolId: null };
  await shell.notifications.show(composeDeviceNotification({
    botName: "Reports", kind: "credential_request_required", sequence: "1", ...address,
  }, "ja"));
  expect(calls).toEqual([{
    command: "show_device_notification",
    args: { title: "Reports · Metheus", body: "会話で認証情報リクエストが待機しています。", target: detail },
  }]);
  const received: unknown[] = [];
  const stop = shell.notifications.onOpen(target => received.push(target));
  window.dispatchEvent(new CustomEvent("metheus-notification-open", { detail }));
  stop();
  window.dispatchEvent(new CustomEvent("metheus-notification-open", { detail }));
  expect(received).toEqual([detail]);
});

const reports = { botName: "Reports", sequence: "1" };
const localizedNotifications = [
  [{ ...reports, kind: "background_result" }, "バックグラウンド作業の結果を会話で確認できます。"],
  [{ ...reports, kind: "actionable_failure" }, "操作に失敗しました。会話で詳細を確認してください。"],
  [{ ...reports, kind: "approval_required" }, "会話で操作の承認を待っています。"],
  [{ ...reports, kind: "desktop_approval_required" }, "対象デバイスで操作の承認を待っています。"],
] satisfies [DeviceNotification, string][];
for (const [notification, body] of localizedNotifications) {
  test(`${notification.kind} notifications send app-written text in the Display Language`, async () => {
    const { shell, calls } = install({ preferredLanguages: ["en-US"] });
    await shell.notifications.show(composeDeviceNotification(notification, "ja"));
    expect(calls).toEqual([{
      command: "show_device_notification", args: { title: "Reports · Metheus", body, target: null },
    }]);
  });
}

test("failure notifications follow the Display Language and preserve the tool target", async () => {
  const { shell, calls } = install();
  const target = {
    bot: "ab193370-7814-45b9-9f33-6af3cf97818b",
    toolId: "315b3383-a929-4a67-af79-ff555ab4998a",
  };
  const notification: DeviceNotification = { botName: "Reports", sequence: "1", kind: "actionable_failure", ...target };
  await shell.notifications.show(composeDeviceNotification(notification, "en"));
  await shell.notifications.show(composeDeviceNotification(notification, "zh-Hant"));
  expect(calls.map(call => call.args)).toEqual([
    { title: "Reports · Metheus", body: "An operation failed. Open the Conversation for details.", target: { ...target, requestId: null } },
    { title: "Reports · Metheus", body: "操作失敗。請開啟對話查看詳細資訊。", target: { ...target, requestId: null } },
  ]);
});

test("background result notifications pass the Bot summary through verbatim", async () => {
  const { shell, calls } = install();
  const summary = "  Which build should I check?\n「Release」 {next}  ";
  await shell.notifications.show(composeDeviceNotification({
    botName: "Reports", kind: "background_result", sequence: "1", summary,
  }, "ja"));
  expect(calls).toEqual([{
    command: "show_device_notification", args: { title: "Reports · Metheus", body: summary, target: null },
  }]);
});

test("native shell rejects failed or unpaired attachment downloads before writing", async () => {
  const attachment = "/bots/ab193370-7814-45b9-9f33-6af3cf97818b/attachments/e30e61e5-aaea-4840-a622-ebe5167d4df5";
  const unpaired = install();
  await expect(unpaired.shell.attachments.save(attachment, "report.txt")).rejects.toMatchObject({ code: "shell_attachment_source_invalid", message: expect.any(String) });
  const { shell, calls } = install({ connection: { baseUrl: "https://service.example", token: "private-token" } }, (async (_input: string | URL | Request, _options?: RequestInit) => new Response("revoked", { status: 401 })) as typeof fetch);
  await expect(shell.attachments.save(attachment, "report.txt")).rejects.toMatchObject({ code: "shell_attachment_download_failed", message: expect.any(String) });
  expect(calls.some(call => call.command === "save_attachment")).toBe(false);
});

test.each([
  [500, "storage_failed"],
  [404, "attachment_not_found"],
  [410, "attachment_unavailable"],
  [401, "device_pairing_required"],
] as const)("native attachment downloads forward HTTP %d %s from the daemon", async (status, code) => {
  const attachment = "/bots/ab193370-7814-45b9-9f33-6af3cf97818b/attachments/e30e61e5-aaea-4840-a622-ebe5167d4df5";
  const problem = { code, message: "English operator diagnostic" };
  const { shell, calls } = install(
    { connection: { baseUrl: "https://service.example", token: "private-token" } },
    async () => Response.json(problem, { status }),
  );
  await expect(shell.attachments.save(attachment, "report.txt")).rejects.toMatchObject(problem);
  expect(calls).toEqual([]);
});

test.each(["HTTP request", "native attachment bridge"])("a protocol-5 mismatch from the %s opens the upgrade screen", async path => {
  const baseUrl = "https://protocol-five.example";
  const respondWithMismatch: Parameters<typeof install>[1] = async (_url, options) => {
    expect(new Headers(options?.headers).get("x-metheus-protocol-version")).toBe("6");
    return Response.json({
      code: "protocol_version_mismatch",
      message: "the desktop and Agent Daemon protocol versions must match",
      protocolVersion: 5,
    }, { status: 409 });
  };
  const { shell, calls } = install({
    protocolVersion: 6, preferredLanguages: ["en"], connection: { baseUrl, token: "fixture-pairing" },
  }, respondWithMismatch);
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
    await withNativeDesktop(shell, { paired: true, baseUrl }, async browser => {
      expect(browser.document.body.textContent).not.toContain("On the computer running the Agent Daemon");
      await act(async () => {
        const request = path === "HTTP request" ? agentDaemon.bots() : agentDaemon.saveAttachment(
          "ab193370-7814-45b9-9f33-6af3cf97818b", "e30e61e5-aaea-4840-a622-ebe5167d4df5", "report.txt",
        );
        await expect(request).rejects.toBeInstanceOf(ProtocolMismatch);
      });
      expect(calls.some(call => call.command === "save_attachment")).toBe(false);
      expect(browser.document.body.textContent).toContain("On the computer running the Agent Daemon");
      const versions = Object.fromEntries([...browser.document.querySelectorAll("dt")].map(label => [
        label.textContent, label.nextElementSibling?.textContent,
      ]));
      expect(versions).toEqual({ Metheus: "Protocol 6", "Agent Daemon": "Protocol 5" });
    });
  } finally {
    const mismatch = protocolMismatch(baseUrl);
    if (mismatch) clearProtocolMismatch(mismatch);
    fetcher.mockRestore();
  }
});

test("remote image saves use the native downloader without sending the paired token", async () => {
  const url = "https://images.example/chart.png";
  const name = "chart";
  const { shell, calls } = install({ connection: { baseUrl: "https://service.example", token: "private-token" } }, () => {
    throw new Error("Remote image saving must work without WebView fetch");
  });
  expect(await shell.attachments.saveRemoteImage(url, name)).toBe("/home/test/Downloads/chart.png");
  expect(calls).toEqual([{ command: "save_remote_image", args: { url, name } }]);
});
