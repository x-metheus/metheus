import { readFileSync } from "node:fs";
import vm from "node:vm";
import type { Shell } from "../../src/lib/shell.ts";

export const nativeShellSource = readFileSync(new URL("../../src-tauri/src/shell.js", import.meta.url), "utf8");

export function install(initial: Record<string, unknown> = {}, fetcher: (input: string | URL | Request, options?: RequestInit) => Promise<Response> = globalThis.fetch, failures: Record<string, unknown> = {}) {
  const calls: { command: string; args: unknown }[] = [];
  const window = new EventTarget();
  const context = vm.createContext({
    window: Object.assign(window, {
      fetch: fetcher,
      __TAURI_INTERNALS__: { async invoke(command: string, args: unknown) {
        calls.push({ command, args });
        if (Object.hasOwn(failures, command)) throw failures[command];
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
  vm.runInContext(`(${nativeShellSource})(${JSON.stringify({
    protocolVersion: 1, protocolVersionHeader: "x-metheus-protocol-version", preferredLanguages: [],
    connection: null, localDaemon: { baseUrl: "http://127.0.0.1:8765", autostart: false, paired: false },
    ...initial,
  })})`, context);
  return { shell: context.window.__METHEUS_SHELL__ as Shell, window: context.window, calls };
}
