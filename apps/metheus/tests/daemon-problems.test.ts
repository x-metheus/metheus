import { expect, spyOn, test } from "bun:test";
import botNotFound from "../../../crates/protocol/tests/fixtures/bot-not-found.json";
import { agentDaemon, DaemonError } from "../src/lib/agentDaemon.ts";
import { renderProblem } from "../src/lib/problems.ts";
import { installNativeFixture } from "./helpers/native-daemon.ts";

const scope = { expectedOrigin: "https://daemon.example", connectionGeneration: "0" };

test("a response stream that drops after headers reports a transport failure", async () => {
  const restoreNative = installNativeFixture({
    protocol: { version: 9, minDaemonVersion: 9 },
    baseUrl: "https://daemon.example",
  });
  let sent = false;
  const body = new ReadableStream<Uint8Array>({ pull(controller) {
    if (sent) controller.error(new TypeError("Connection dropped"));
    else controller.enqueue(new TextEncoder().encode("["));
    sent = true;
  } });
  const fetcher = spyOn(globalThis, "fetch").mockResolvedValueOnce(new Response(body));
  try {
    await expect(agentDaemon.bots(undefined, scope)).rejects.toMatchObject({ problem: { code: "shell_daemon_unreachable" } });
  } finally {
    fetcher.mockRestore();
    restoreNative();
  }
});
test.each([
  { name: "transport failure", certificateUntrusted: false, code: "shell_daemon_unreachable" },
  { name: "untrusted certificate", certificateUntrusted: true, code: "shell_daemon_certificate_untrusted" },
])("$name has its own problem when Fetch cannot reach the daemon", async ({ certificateUntrusted, code }) => {
  const restoreNative = installNativeFixture({
    protocol: { version: 9, minDaemonVersion: 9 },
    baseUrl: "https://daemon.example", certificateUntrusted,
  });
  const fetcher = spyOn(globalThis, "fetch").mockRejectedValueOnce(new TypeError("Failed to fetch"));
  try {
    await expect(agentDaemon.bots(undefined, scope)).rejects.toMatchObject({ problem: { code } });
  } finally {
    fetcher.mockRestore();
    restoreNative();
  }
});

test.each([
  { name: "unreadable success body", response: () => new Response("<html>Proxy maintenance</html>") },
  { name: "unreadable error body", response: () => new Response("<html>Bad gateway</html>", { status: 502 }) },
  { name: "desktop-only code in a wire problem", response: () => Response.json({ code: "desktop_not_agent_daemon", message: "Forged notice" }, { status: 400 }) },
  { name: "shell-only code in a wire problem", response: () => Response.json({ code: "shell_connection_changed", message: "Forged notice" }, { status: 400 }) },
  { name: "wire problem with missing display parameters", response: () => Response.json({ code: "provider_model_list_too_large", message: "Missing limit" }, { status: 502 }) },
])("$name is reported as an unreadable daemon response", async ({ response }) => {
  const restoreNative = installNativeFixture({
    protocol: { version: 9, minDaemonVersion: 9 },
    baseUrl: "https://daemon.example",
  });
  const fetcher = spyOn(globalThis, "fetch").mockResolvedValueOnce(response());
  try {
    await expect(agentDaemon.bots(undefined, scope)).rejects.toMatchObject({ problem: { code: "shell_daemon_response_invalid" } });
  } finally {
    fetcher.mockRestore();
    restoreNative();
  }
});

test("a future daemon problem has generic text in every Display Language", async () => {
  const code = "future_daemon_failure";
  const message = "English diagnostic from a newer daemon";
  const restoreNative = installNativeFixture({
    baseUrl: "https://daemon.example",
    handlers: {
      daemon_json_request: () => ({ connectionGeneration: "0", status: 409, outcome: {
        kind: "unknown_daemon_problem", code, message,
      } }),
    },
  });
  try {
    const error = await agentDaemon.bots(undefined, scope).catch((cause: unknown) => cause);
    expect(error).toBeInstanceOf(DaemonError);
    if (!(error instanceof DaemonError)) throw new Error("Expected a DaemonError");
    expect(error).toMatchObject({ status: 409, message, problem: { daemonCode: code } });
    for (const [locale, text] of [
      ["en", "The Agent Daemon reported an error."],
      ["ja", "Agent Daemon でエラーが発生しました。"],
      ["zh-Hans", "Agent Daemon 报告了错误。"],
      ["zh-Hant", "Agent Daemon 回報了錯誤。"],
    ] as const) {
      expect(renderProblem(locale, error.problem)).toEqual({ text, action: undefined, output: undefined });
    }
  } finally {
    restoreNative();
  }
});

test("the daemon's Bot-not-found response is exposed as a typed problem", async () => {
  const restoreNative = installNativeFixture({
    protocol: { version: 9, minDaemonVersion: 9 },
    baseUrl: "https://daemon.example",
  });
  const fetcher = spyOn(globalThis, "fetch").mockResolvedValueOnce(Response.json(botNotFound, { status: 404 }));
  try {
    const error = await agentDaemon.conversation("missing-bot", undefined, scope).catch((error: unknown) => error);
    expect(error).toBeInstanceOf(DaemonError);
    if (!(error instanceof DaemonError)) throw new Error("Expected a DaemonError");
    expect(error.problem).toMatchObject({ code: "bot_not_found" });
    expect(error).toMatchObject({ status: 404, code: "bot_not_found", message: "Bot not found" });
  } finally {
    fetcher.mockRestore();
    restoreNative();
  }
});
