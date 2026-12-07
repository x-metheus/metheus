import { expect, spyOn, test } from "bun:test";
import { agentDaemon, DaemonError, isRetryableMessageSendError } from "../src/lib/agentDaemon.ts";
import type { Shell } from "../src/lib/shell.ts";

test("a failed send keeps one request ID through retries and reports the unconfirmed submission", async () => {
  const previous = globalThis.__METHEUS_SHELL__;
  globalThis.__METHEUS_SHELL__ = {
    protocol: { version: 6, header: "x-metheus-protocol-version" },
    service: { baseUrl: () => "https://daemon.example", deviceToken: () => "fixture-pairing" },
  } as Shell;
  const fetcher = spyOn(globalThis, "fetch").mockImplementation((async (_input: string | URL | Request) => new Response(null, { status: 504 })) as typeof fetch);
  try {
    await expect(agentDaemon.send("my-bot", "Hello", [])).rejects.toMatchObject({
      problem: { code: "desktop_message_send_unconfirmed" },
    });
    const requestIds = fetcher.mock.calls.map(([, options]) => JSON.parse(String(options?.body)).requestId);
    expect(requestIds).toEqual([expect.any(String), requestIds[0], requestIds[0]]);
  } finally {
    fetcher.mockRestore();
    globalThis.__METHEUS_SHELL__ = previous;
  }
});

test("an unsupported attachment has a code and its filename for the composer", async () => {
  const previous = globalThis.__METHEUS_SHELL__;
  globalThis.__METHEUS_SHELL__ = {
    service: { baseUrl: () => "https://daemon.example", deviceToken: () => "fixture-pairing" },
  } as Shell;
  const attachment = new File(["%PDF"], "report.pdf", { type: "application/pdf" });
  try {
    await expect(agentDaemon.send("my-bot", "Hello", [attachment])).rejects.toMatchObject({
      problem: { code: "desktop_attachment_format_unsupported", params: { name: "report.pdf" } },
    });
  } finally {
    globalThis.__METHEUS_SHELL__ = previous;
  }
});

test("message sends retry only transport errors and HTTP 408, 502, or 504", () => {
  expect(isRetryableMessageSendError(new DaemonError(undefined, { code: "shell_daemon_unreachable" }))).toBe(true);
  expect(isRetryableMessageSendError(new DaemonError(undefined, { code: "shell_daemon_certificate_untrusted" }))).toBe(false);
  for (const status of [408, 502, 504]) {
    expect(isRetryableMessageSendError(new DaemonError(status, { code: "shell_daemon_response_invalid" }))).toBe(true);
  }
  for (const status of [400, 401, 409, 422, 429, 500, 503]) {
    expect(isRetryableMessageSendError(new DaemonError(status, { code: "shell_daemon_response_invalid" }))).toBe(false);
  }
});
