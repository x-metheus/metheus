import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import vm from "node:vm";
import type { Shell } from "../src/lib/shell.ts";

function install(initial: Record<string, unknown> = {}, fetcher: (input: string | URL | Request, options?: RequestInit) => Promise<Response> = globalThis.fetch) {
  const calls: { command: string; args: unknown }[] = [];
  const window = new EventTarget();
  const context = vm.createContext({
    window: Object.assign(window, {
      fetch: fetcher,
      __TAURI_INTERNALS__: { async invoke(command: string, args: unknown) {
        calls.push({ command, args });
        if (command === "take_pairing_request") return null;
        if (command === "save_attachment") return "/home/test/Downloads/1-report.txt";
        if (command === "save_remote_image") return "/home/test/Downloads/chart.png";
        if (command === "open_browser") return;
        if (command === "certificate_untrusted") return true;
        if (command === "show_device_notification") return;
        if (command === "ensure_local_daemon") return { attached: true };
        if (command === "set_desktop_tools_enabled") return;
        if (command === "pair_remote_connection") return;
        if (command === "store_connection") return;
        throw new Error(`Unexpected native command: ${command}`);
      } },
    }),
    // Native installation must not access the page DOM, even for startup errors.
    queueMicrotask, URL, Uint8Array,
  });
  const source = readFileSync(new URL("../src-tauri/src/shell.js", import.meta.url), "utf8");
  vm.runInContext(`(${source})(${JSON.stringify({
    protocolVersion: 1, protocolVersionHeader: "x-metheus-protocol-version", preferredLanguages: [],
    connection: null, localDaemon: { baseUrl: "http://127.0.0.1:8765", autostart: false, paired: false },
    ...initial,
  })})`, context);
  return { shell: context.window.__METHEUS_SHELL__ as Shell, window: context.window, calls };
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
  const source = readFileSync(new URL("../src-tauri/src/shell.js", import.meta.url), "utf8");
  const window = {};
  vm.runInNewContext(`(${source})({})`, { window });
  expect(window).toEqual({});
});

test("native shell keeps the WebView fetch implementation", () => {
  expect(install().window.fetch).toBe(globalThis.fetch);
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
    await expect(shell.attachments.save(`https://foreign.example${path}`, "report.txt")).rejects.toThrow("paired Service");
  }
  await expect(shell.attachments.save("/api/attachments/att_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "report.txt")).rejects.toThrow("paired Service");
  expect(requests).toEqual(paths.map(path => ({ url: `https://service.example${path}`,
    options: { headers: { authorization: "Bearer private-token", "x-metheus-protocol-version": "1" }, redirect: "error", cache: "no-store" },
  })));
  expect(calls.filter(call => call.command === "save_attachment").map(call => call.args)).toEqual(paths.map(() => ({
    filename: "report.txt", bytes: Array.from(new TextEncoder().encode("report bytes")),
  })));
  await expect(shell.browser.open("https://service.example/file?access_token=private-token")).rejects.toThrow("authenticated Service link");
  expect(calls.filter(call => call.command === "open_browser")).toEqual([]);
  await shell.browser.open("https://example.com/docs");
  expect(calls.filter(call => call.command === "open_browser")).toEqual([{ command: "open_browser", args: { value: "https://example.com/docs" } }]);
});

test("native shell exposes startup notices and certificate diagnosis through the connection capability", async () => {
  const { shell } = install({ error: "The OS keychain is unavailable.", revoked: "https://service.example" });
  expect(shell.service.status()).toEqual({ error: "The OS keychain is unavailable.", revoked: true });
  expect(await shell.service.certificateUntrusted("https://service.example")).toBe(true);
});

test("credential notifications send an address and route their native activation", async () => {
  const { shell, window, calls } = install();
  const address = { bot: "reports", requestId: "sign-in" };
  const detail = { ...address, toolId: null };
  await shell.notifications.show({ botName: "Reports", kind: "credential_request_required", sequence: "1", ...address });
  expect(calls).toEqual([{
    command: "show_device_notification", args: { botName: "Reports", kind: "credential_request_required", target: detail },
  }]);
  const received: unknown[] = [];
  const stop = shell.notifications.onOpen(target => received.push(target));
  window.dispatchEvent(new CustomEvent("metheus-notification-open", { detail }));
  stop();
  window.dispatchEvent(new CustomEvent("metheus-notification-open", { detail }));
  expect(received).toEqual([detail]);
});

test("background result notifications pass a Bot Question summary to the native App", async () => {
  const { shell, calls } = install();
  const summary = "Which build should I check?";
  await shell.notifications.show({ botName: "Reports", kind: "background_result", sequence: "1", summary });
  expect(calls).toEqual([{
    command: "show_device_notification", args: { botName: "Reports", kind: "background_result", summary, target: null },
  }]);
});

test("native shell rejects failed or unpaired attachment downloads before writing", async () => {
  const attachment = "/bots/ab193370-7814-45b9-9f33-6af3cf97818b/attachments/e30e61e5-aaea-4840-a622-ebe5167d4df5";
  const unpaired = install();
  await expect(unpaired.shell.attachments.save(attachment, "report.txt")).rejects.toThrow("paired Service");
  const { shell, calls } = install({ connection: { baseUrl: "https://service.example", token: "private-token" } }, (async (_input: string | URL | Request, _options?: RequestInit) => new Response("revoked", { status: 401 })) as typeof fetch);
  await expect(shell.attachments.save(attachment, "report.txt")).rejects.toThrow("downloaded");
  expect(calls.some(call => call.command === "save_attachment")).toBe(false);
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
