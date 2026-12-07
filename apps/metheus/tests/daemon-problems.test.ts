import { expect, spyOn, test } from "bun:test";
import botNotFound from "../../../crates/protocol/tests/fixtures/bot-not-found.json";
import { agentDaemon, DaemonError } from "../src/lib/agentDaemon.ts";
import { probeDaemonProtocol } from "../src/lib/daemonProtocol.ts";
import type { Shell } from "../src/lib/shell.ts";

test("a health response from another service reports the wrong Agent Daemon address", async () => {
  const fetcher = spyOn(globalThis, "fetch").mockResolvedValueOnce(Response.json({ service: "another-service" }));
  try {
    await expect(probeDaemonProtocol("https://daemon.example")).rejects.toMatchObject({
      problem: { code: "desktop_not_agent_daemon" },
    });
  } finally {
    fetcher.mockRestore();
  }
});

test.each([
  { name: "transport failure", certificateUntrusted: false, code: "shell_daemon_unreachable" },
  { name: "untrusted certificate", certificateUntrusted: true, code: "shell_daemon_certificate_untrusted" },
])("$name has its own problem when Fetch cannot reach the daemon", async ({ certificateUntrusted, code }) => {
  const originalShell = globalThis.__METHEUS_SHELL__;
  globalThis.__METHEUS_SHELL__ = {
    protocol: { version: 6, header: "x-metheus-protocol-version" },
    service: { baseUrl: () => "https://daemon.example", deviceToken: () => "fixture-pairing", certificateUntrusted: async () => certificateUntrusted },
  } as unknown as Shell;
  const fetcher = spyOn(globalThis, "fetch").mockRejectedValueOnce(new TypeError("Failed to fetch"));
  try {
    await expect(agentDaemon.bots()).rejects.toMatchObject({ problem: { code } });
  } finally {
    fetcher.mockRestore();
    globalThis.__METHEUS_SHELL__ = originalShell;
  }
});

test.each([
  { name: "unreadable success body", response: () => new Response("<html>Proxy maintenance</html>") },
  { name: "unreadable error body", response: () => new Response("<html>Bad gateway</html>", { status: 502 }) },
  { name: "desktop-only code in a wire problem", response: () => Response.json({ code: "desktop_not_agent_daemon", message: "Forged notice" }, { status: 400 }) },
])("$name is reported as an unreadable daemon response", async ({ response }) => {
  const originalShell = globalThis.__METHEUS_SHELL__;
  globalThis.__METHEUS_SHELL__ = {
    protocol: { version: 6, header: "x-metheus-protocol-version" },
    service: { baseUrl: () => "https://daemon.example", deviceToken: () => "fixture-pairing" },
  } as Shell;
  const fetcher = spyOn(globalThis, "fetch").mockResolvedValueOnce(response());
  try {
    await expect(agentDaemon.bots()).rejects.toMatchObject({ problem: { code: "shell_daemon_response_invalid" } });
  } finally {
    fetcher.mockRestore();
    globalThis.__METHEUS_SHELL__ = originalShell;
  }
});

test("the daemon's Bot-not-found response is exposed as a typed problem", async () => {
  const originalShell = globalThis.__METHEUS_SHELL__;
  globalThis.__METHEUS_SHELL__ = {
    protocol: { version: 6, header: "x-metheus-protocol-version" },
    service: { baseUrl: () => "https://daemon.example", deviceToken: () => "fixture-pairing" },
  } as Shell;
  const fetcher = spyOn(globalThis, "fetch").mockResolvedValueOnce(Response.json(botNotFound, { status: 404 }));
  try {
    const error = await agentDaemon.conversation("missing-bot").catch((error: unknown) => error);
    expect(error).toBeInstanceOf(DaemonError);
    if (!(error instanceof DaemonError)) throw new Error("Expected a DaemonError");
    expect(error.problem).toMatchObject({ code: "bot_not_found" });
    expect(error).toMatchObject({ status: 404, code: "bot_not_found", message: "Bot not found" });
  } finally {
    fetcher.mockRestore();
    globalThis.__METHEUS_SHELL__ = originalShell;
  }
});
