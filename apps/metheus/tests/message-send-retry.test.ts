import { expect, spyOn, test } from "bun:test";
import { agentDaemon, DaemonError, isRetryableMessageSendError } from "../src/lib/agentDaemon.ts";
import { commands } from "../src/lib/generated/bindings.ts";
import { installNativeFixture } from "./helpers/native-daemon.ts";

const scope = { expectedOrigin: "https://daemon.example", connectionGeneration: "0" };

test("a failed send keeps one request ID through retries and reports the unconfirmed submission", async () => {
  const restoreNative = installNativeFixture({
    protocol: { version: 9, minDaemonVersion: 9 },
    baseUrl: "https://daemon.example",
  });
  const fetcher = spyOn(globalThis, "fetch").mockImplementation((async (_input: string | URL | Request) => new Response(null, { status: 504 })) as typeof fetch);
  try {
    await expect(agentDaemon.send("my-bot", "Hello", [], scope)).rejects.toMatchObject({
      problem: { code: "desktop_message_send_unconfirmed" },
    });
    const requestIds = fetcher.mock.calls.map(([, options]) => JSON.parse(String(options?.body)).requestId);
    expect(requestIds).toEqual([expect.any(String), requestIds[0], requestIds[0]]);
  } finally {
    fetcher.mockRestore();
    restoreNative();
  }
});

test("a mixed chat upload sends native binary files and reuses historical references in selection order", async () => {
  const restoreNative = installNativeFixture({ baseUrl: scope.expectedOrigin });
  const files = [
    new File([new Uint8Array([0xd6, 0xd0, 0xce, 0xc4])], "GBK.txt"),
    new File([new Uint8Array(3 * 1024 * 1024)], "report.pdf"),
    ...["docx", "pptx", "xlsx", "xls", "ods"].map(ext => new File(["PK"], `sample.${ext}`)),
  ];
  const ids = files.map(() => crypto.randomUUID());
  const historical = { id: crypto.randomUUID(), name: "photo.jpg", available: true, mediaType: "image/jpeg" };
  const write = spyOn(commands, "writeDaemonUploadChunk").mockResolvedValue({ status: "ok", data: null });
  const upload = spyOn(commands, "uploadDaemonAttachment").mockImplementation(async (_, request, chunks) => {
    if (request.filename === "GBK.txt") await chunks.onmessage({ connectionGeneration: "0", offset: 0, length: 4 });
    return { status: "ok", data: { connectionGeneration: "0", status: 200, outcome: { kind: "success", value: {
      asset_id: ids[files.findIndex(file => file.name === request.filename)]!, document_id: null,
      filename: request.filename, byte_size: request.byteSize, media_type: "application/octet-stream",
    } } } };
  });
  const fetcher = spyOn(globalThis, "fetch").mockResolvedValue(new Response(null, { status: 204 }));
  try {
    await agentDaemon.send("my-bot", "Review", [historical, ...files], scope);
    expect(upload.mock.calls.map(([, request]) => request)).toEqual(files.map(file => ({
      botId: "my-bot", target: "chat", filename: file.name, byteSize: file.size, idempotencyKey: expect.stringMatching(/^[a-f\d-]{36}$/),
    })));
    expect(new Set(upload.mock.calls.map(([, request]) => request.idempotencyKey)).size).toBe(files.length);
    expect(write).toHaveBeenCalledWith(upload.mock.calls[0]![0], 0, [0xd6, 0xd0, 0xce, 0xc4]);
    expect(JSON.parse(String(fetcher.mock.calls[0]?.[1]?.body))).toEqual({
      text: "Review", requestId: expect.any(String), attachments: [historical.id, ...ids].map(id => ({ type: "reference", id })),
    });
  } finally {
    fetcher.mockRestore();
    upload.mockRestore();
    write.mockRestore();
    restoreNative();
  }
});

test.each([["screen.PNG", 10], ["paper.pdf", 25]] as const)("%s matches the native cap of %d MiB regardless of MIME", async (name, mib) => {
  const restoreNative = installNativeFixture({ baseUrl: scope.expectedOrigin });
  const file = new File([new Uint8Array(mib * 1024 * 1024)], name, { type: "application/octet-stream" });
  const upload = spyOn(agentDaemon, "uploadAttachment").mockResolvedValue({
    asset_id: crypto.randomUUID(), filename: name, byte_size: file.size, document_id: null, media_type: file.type,
  });
  const fetcher = spyOn(globalThis, "fetch").mockResolvedValue(new Response(null, { status: 204 }));
  try {
    await agentDaemon.send("my-bot", "At limit", [file], scope);
    const larger = new File([file, "x"], name);
    await expect(agentDaemon.send("my-bot", "Over limit", [file, larger], scope)).rejects.toMatchObject({
      problem: { code: "desktop_attachment_too_large", params: { name, max_kib: mib * 1024 } },
    });
    expect(upload).toHaveBeenCalledTimes(1);
    expect(fetcher).toHaveBeenCalledTimes(1);
  } finally {
    fetcher.mockRestore();
    upload.mockRestore();
    restoreNative();
  }
});

test("an unsupported attachment has a code and its filename for the composer", async () => {
  const restoreNative = installNativeFixture({
    baseUrl: "https://daemon.example",
  });
  const attachment = new File(["MZ"], "unknown.exe", { type: "text/plain" });
  try {
    await expect(agentDaemon.send("my-bot", "Hello", [attachment], scope)).rejects.toMatchObject({
      problem: { code: "desktop_attachment_format_unsupported", params: { name: "unknown.exe" } },
    });
  } finally {
    restoreNative();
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
