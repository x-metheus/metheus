import { expect, spyOn, test } from "bun:test";
import { agentDaemon, followConversation, followConversationSync } from "../src/lib/agentDaemon.ts";
import { clearProtocolMismatch, daemonHealthProtocol, daemonSupportsProtocol, observePairedDaemonHealth, probeDaemonProtocol, ProtocolMismatch, protocolMismatch, recordDaemonHealthProtocol } from "../src/lib/daemonProtocol.ts";
import { commands, events, type BootstrapState, type StreamFrame } from "../src/lib/generated/bindings.ts";
import { ScreenChannel } from "../src/lib/screenChannel.ts";
import { initializeConnection, watchConnection } from "../src/lib/pairing.ts";
import { metheusAvatar } from "./helpers/bot-avatar.ts";
import { fixtureDaemonInstanceId } from "./helpers/native-defaults.ts";

const baseUrl = "https://native-daemon.example";
const snapshot: BootstrapState = {
  appVersion: "0.1.0",
  paired: true,
  baseUrl,
  connectionGeneration: "12",
  localDaemon: { baseUrl: "http://127.0.0.1:8765", mode: "manual", managed: false, paired: false },
  protocol: { version: 9, minDaemonVersion: 9 },
  problem: null,
  revokedOrigin: null,
  preferredLanguages: [],
  macos: false,
};

const scope = { expectedOrigin: baseUrl, connectionGeneration: "12" };
const daemonHealth = { connectionGeneration: "12", protocolVersion: 9, instanceId: fixtureDaemonInstanceId };

const botId = "ab193370-7814-45b9-9f33-6af3cf97818b";
const attachmentId = "e30e61e5-aaea-4840-a622-ebe5167d4df5";
const attachmentPath = `/bots/${botId}/attachments/${attachmentId}`;

test("collaboration submits only the displayed decision once and ignores a replaced connection", async () => {
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: snapshot });
  const register = spyOn(commands, "registerDaemonRequest").mockResolvedValue({ status: "ok", data: null });
  const id = "6f9f3eef-4333-409b-8ce1-b9adda24637a";
  const path = `/bots/${botId}/collaborations/${id}`;
  const request = spyOn(commands, "daemonJsonRequest").mockImplementation(async (_, { method }) => {
    if (method === "POST") return { status: "ok", data: { connectionGeneration: "12", status: 409,
      outcome: { kind: "problem", problem: { code: "collaboration_stale", message: "Changed" } } } };
    return { status: "ok", data: { connectionGeneration: "11", status: 200,
      outcome: { kind: "json", body: { id, botId: "other", botName: "Other", messageId: null } } } };
  });
  try {
    await expect(agentDaemon.collaborationAction(botId, id, 7, "approve", scope)).rejects.toMatchObject({ status: 409 });
    await expect(agentDaemon.collaborationDestination(botId, id, new AbortController().signal, scope))
      .rejects.toMatchObject({ code: "desktop_connection_changed" });
    expect(request.mock.calls.map(call => call.slice(0, 2))).toEqual([
      [scope, { method: "POST", path, body: JSON.stringify({ version: 7, action: "approve" }) }],
      [scope, { method: "GET", path: `${path}/destination`, body: null }],
    ]);
  } finally {
    request.mockRestore();
    register.mockRestore();
    bootstrap.mockRestore();
  }
});

test("Library transcription uses paired JSON, never replays an interrupted approval and rejects stale cancellation", async () => {
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: snapshot });
  const register = spyOn(commands, "registerDaemonRequest").mockResolvedValue({ status: "ok", data: null });
  const signal = new AbortController().signal;
  const path = `/bots/${botId}/library/${attachmentId}/transcription`;
  const input = { document_revision: 7, selection: { kind: "current", value: 4 }, max_tokens: null } as const;
  const request = spyOn(commands, "daemonJsonRequest").mockImplementation(async (_, { method, path: route }) => {
    if (method === "POST" && route === path) return { status: "ok", data: { connectionGeneration: "12", status: 409,
      outcome: { kind: "problem", problem: { code: "request_invalid", message: "Interrupted" } } } };
    if (method === "DELETE") return { status: "ok", data: { connectionGeneration: "11", status: 204, outcome: { kind: "empty" } } };
    return { status: "ok", data: { connectionGeneration: "12", status: 200, outcome: { kind: "json", body: { document_revision: 7 } } } };
  });
  try {
    await agentDaemon.transcriptionStatus(botId, attachmentId, signal, scope);
    await agentDaemon.transcriptionPlan(botId, attachmentId, input, signal, scope);
    await expect(agentDaemon.requestTranscription(botId, attachmentId, input, scope)).rejects.toMatchObject({ status: 409 });
    await expect(agentDaemon.cancelTranscription(botId, attachmentId, "one/id", scope)).rejects.toMatchObject({ code: "desktop_connection_changed" });
    expect(request.mock.calls.map(call => call.slice(0, 2))).toEqual([
      [scope, { method: "GET", path, body: null }],
      [scope, { method: "POST", path: `${path}/plan`, body: JSON.stringify(input) }],
      [scope, { method: "POST", path, body: JSON.stringify(input) }],
      [scope, { method: "DELETE", path: `${path}/one%2Fid`, body: null }],
    ]);
  } finally {
    request.mockRestore();
    register.mockRestore();
    bootstrap.mockRestore();
  }
});

test("Library removal uses a bodyless paired DELETE and accepts only committed or already missing items", async () => {
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: snapshot });
  const register = spyOn(commands, "registerDaemonRequest").mockResolvedValue({ status: "ok", data: null });
  const request = spyOn(commands, "daemonJsonRequest").mockResolvedValueOnce({ status: "ok", data: {
    connectionGeneration: "12", status: 204, outcome: { kind: "empty" },
  } }).mockResolvedValueOnce({ status: "ok", data: {
    connectionGeneration: "12", status: 404, outcome: { kind: "problem", problem: { code: "library_document_not_found", message: "Document not found" } },
  } }).mockResolvedValue({ status: "ok", data: {
    connectionGeneration: "11", status: 204, outcome: { kind: "empty" },
  } });
  const remove = () => agentDaemon.removeLibraryItem(botId, attachmentId, new AbortController().signal, scope);
  try {
    await remove();
    expect(request.mock.calls[0]?.slice(0, 2)).toEqual([scope, {
      method: "DELETE", path: `/bots/${botId}/library/${attachmentId}`, body: null,
    }]);
    await remove();
    await expect(remove()).rejects.toMatchObject({ code: "desktop_connection_changed" });
  } finally {
    request.mockRestore();
    register.mockRestore();
    bootstrap.mockRestore();
  }
});

test.each(["chat", "library"] as const)("%s upload reads only native slice requests and returns the paired receipt", async target => {
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: snapshot });
  const register = spyOn(commands, "registerDaemonRequest").mockResolvedValue({ status: "ok", data: null });
  const library = target === "library";
  const bytes = library
    ? await Bun.file(new URL("../../../crates/daemon-core/src/store/knowledge/markdown/fixtures/ledger.ods", import.meta.url)).bytes()
    : new Uint8Array([0, 255, 4, 3]);
  const file = new File([bytes], library ? "运费.ods" : "报告.pdf");
  const receipt = { asset_id: attachmentId, document_id: library ? crypto.randomUUID() : null, filename: file.name,
    byte_size: file.size, media_type: library ? "application/vnd.oasis.opendocument.spreadsheet" : "application/pdf" };
  const key = crypto.randomUUID();
  const upload = spyOn(commands, "uploadDaemonAttachment").mockImplementation(async (handle, request, chunks) => {
    expect(register).toHaveBeenCalledWith(handle);
    expect(request).toEqual({ botId, target, idempotencyKey: key, filename: file.name, byteSize: file.size });
    await chunks.onmessage({ connectionGeneration: "12", offset: 0, length: 2 });
    await chunks.onmessage({ connectionGeneration: "12", offset: 2, length: file.size - 2 });
    return { status: "ok", data: { connectionGeneration: "12", status: 200, outcome: { kind: "success", value: receipt } } };
  });
  const write = spyOn(commands, "writeDaemonUploadChunk").mockResolvedValue({ status: "ok", data: null });
  const fetcher = spyOn(globalThis, "fetch").mockRejectedValue(new Error("Unexpected WebView fetch"));
  try {
    expect(await agentDaemon.uploadAttachment(botId, file, target, key, new AbortController().signal, scope)).toEqual(receipt);
    const handle = register.mock.calls[0]?.[0];
    if (!handle) throw new Error("Upload was not registered");
    expect(write.mock.calls).toEqual([[handle, 0, [...bytes.slice(0, 2)]], [handle, 2, [...bytes.slice(2)]]]);
    expect(fetcher).not.toHaveBeenCalled();
  } finally {
    bootstrap.mockRestore();
    register.mockRestore();
    upload.mockRestore();
    write.mockRestore();
    fetcher.mockRestore();
  }
});

test("an unreadable composer file stops the native stream and identifies the attachment", async () => {
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: snapshot });
  const register = spyOn(commands, "registerDaemonRequest").mockResolvedValue({ status: "ok", data: null });
  const cancel = spyOn(commands, "cancelDaemonRequest").mockResolvedValue({ status: "ok", data: null });
  const upload = spyOn(commands, "uploadDaemonAttachment").mockImplementation(async (_, __, chunks) => {
    await chunks.onmessage({ connectionGeneration: "12", offset: 0, length: 1 });
    throw new Error("Stream stopped");
  });
  const file = new File(["a"], "missing.txt");
  const read = spyOn(file, "slice").mockImplementation(() => { throw new Error("File deleted"); });
  try {
    await expect(agentDaemon.send(botId, "Read", [file], scope)).rejects.toMatchObject({
      problem: { code: "desktop_attachment_unreadable", params: { name: file.name } },
    });
    expect(cancel).toHaveBeenCalledWith(register.mock.calls[0]?.[0]);
  } finally {
    read.mockRestore();
    upload.mockRestore();
    cancel.mockRestore();
    register.mockRestore();
    bootstrap.mockRestore();
  }
});

test.each(["chunk", "receipt"] as const)("a stale Library upload %s cannot update the next connection", async stale => {
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: snapshot });
  const register = spyOn(commands, "registerDaemonRequest").mockResolvedValue({ status: "ok", data: null });
  const cancel = spyOn(commands, "cancelDaemonRequest").mockResolvedValue({ status: "ok", data: null });
  const write = spyOn(commands, "writeDaemonUploadChunk").mockResolvedValue({ status: "ok", data: null });
  const upload = spyOn(commands, "uploadDaemonAttachment").mockImplementation(async (_, request, chunks) => {
    expect(request.target).toBe("library");
    await chunks.onmessage({ connectionGeneration: stale === "chunk" ? "11" : "12", offset: 0, length: 1 });
    return { status: "ok", data: { connectionGeneration: stale === "receipt" ? "11" : "12", status: 200, outcome: { kind: "success", value: {
      asset_id: attachmentId, document_id: crypto.randomUUID(), filename: "x.txt", byte_size: 1, media_type: "text/plain",
    } } } };
  });
  try {
    const file = new File(["a"], "x.txt");
    await expect(agentDaemon.uploadAttachment(botId, file, "library", crypto.randomUUID(), new AbortController().signal, scope))
      .rejects.toMatchObject({ code: "desktop_connection_changed" });
    expect(write).toHaveBeenCalledTimes(stale === "chunk" ? 0 : 1);
    if (stale === "chunk") expect(cancel).toHaveBeenCalledWith(register.mock.calls[0]?.[0]);
  } finally {
    bootstrap.mockRestore();
    register.mockRestore();
    cancel.mockRestore();
    write.mockRestore();
    upload.mockRestore();
  }
});

test("attachment previews keep the MIME type and byte values through native IPC", async () => {
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: snapshot });
  const register = spyOn(commands, "registerDaemonRequest").mockResolvedValue({ status: "ok", data: null });
  const value = { contentType: "image/png", bytes: [137, 80, 78, 71] };
  const preview = spyOn(commands, "previewDaemonAttachment").mockResolvedValue({ status: "ok", data: {
    connectionGeneration: "12", status: 200, outcome: { kind: "success", value },
  } });
  const fetcher = spyOn(globalThis, "fetch").mockRejectedValue(new Error("Unexpected WebView fetch"));
  try {
    expect(await agentDaemon.attachment(botId, attachmentId, new AbortController().signal, scope)).toEqual(value);
    const handle = register.mock.calls[0]?.[0];
    expect(handle).toEqual({ ...scope, cancellationId: expect.any(String) });
    expect(preview).toHaveBeenCalledWith(scope, attachmentPath, handle?.cancellationId);
    expect(fetcher).not.toHaveBeenCalled();
  } finally {
    bootstrap.mockRestore();
    register.mockRestore();
    preview.mockRestore();
    fetcher.mockRestore();
  }
});

test.each([
  [404, "attachment_not_found"],
  [410, "attachment_unavailable"],
] as const)("attachment preview preserves terminal status %d and its code", async (status, code) => {
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: snapshot });
  const register = spyOn(commands, "registerDaemonRequest").mockResolvedValue({ status: "ok", data: null });
  const preview = spyOn(commands, "previewDaemonAttachment").mockResolvedValue({ status: "ok", data: {
    connectionGeneration: "12", status, outcome: { kind: "problem", problem: { code, message: "Fixture diagnostic" } },
  } });
  try {
    await expect(agentDaemon.attachment(botId, attachmentId, new AbortController().signal, scope)).rejects.toMatchObject({ status, code });
  } finally {
    bootstrap.mockRestore();
    register.mockRestore();
    preview.mockRestore();
  }
});

test("attachment downloads return the native collision path without WebView fetch", async () => {
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: snapshot });
  const path = "/home/test/Downloads/1-report.txt";
  const download = spyOn(commands, "downloadDaemonAttachment").mockResolvedValue({ status: "ok", data: {
    connectionGeneration: "12", status: 200, outcome: { kind: "success", value: path },
  } });
  const fetcher = spyOn(globalThis, "fetch").mockRejectedValue(new Error("Unexpected WebView fetch"));
  try {
    expect(await agentDaemon.saveAttachment(botId, attachmentId, "report.txt", undefined, scope)).toBe(path);
    expect(download).toHaveBeenCalledWith(scope, { path: attachmentPath, filename: "report.txt" }, null);
    expect(fetcher).not.toHaveBeenCalled();
  } finally {
    bootstrap.mockRestore();
    download.mockRestore();
    fetcher.mockRestore();
  }
});

test.each([
  { code: "shell_attachment_too_large", params: { max_kib: 64 }, message: "Limit exceeded" },
  { code: "shell_filename_invalid", field: "filename", message: "Invalid download filename" },
  { code: "shell_download_save_failed", output: "Permission denied", message: "Could not write the download" },
] as const)("attachment downloads surface $code and its details", async error => {
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: snapshot });
  const download = spyOn(commands, "downloadDaemonAttachment").mockResolvedValue({ status: "error", error });
  try {
    await expect(agentDaemon.saveAttachment(botId, attachmentId, "report.txt", undefined, scope)).rejects.toMatchObject({ code: error.code, problem: error });
  } finally {
    bootstrap.mockRestore();
    download.mockRestore();
  }
});

test.each([
  { status: "error", error: { code: "shell_connection_changed", message: "The Agent Daemon connection changed" } },
  { status: "ok", data: { connectionGeneration: "12", status: 200, outcome: { kind: "success", value: "Downloads/report.txt" } } },
] as const)("an attachment download returning $status after re-pairing rejects the previous generation", async result => {
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: snapshot });
  const started = Promise.withResolvers<void>();
  const completed = Promise.withResolvers<Awaited<ReturnType<typeof commands.downloadDaemonAttachment>>>();
  const download = spyOn(commands, "downloadDaemonAttachment").mockImplementation(() => {
    started.resolve();
    return completed.promise;
  });
  try {
    const pending = agentDaemon.saveAttachment(botId, attachmentId, "report.txt", undefined, scope);
    await started.promise;
    bootstrap.mockResolvedValue({ status: "ok", data: { ...snapshot, connectionGeneration: "13" } });
    completed.resolve(result);
    await expect(pending).rejects.toMatchObject({ code: "desktop_connection_changed" });
  } finally {
    bootstrap.mockRestore();
    download.mockRestore();
  }
});

test("JSON callers use a scoped native request without WebView fetch", async () => {
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: snapshot });
  const bot = { id: "native", name: "Native Bot", duties: null, allowAutonomousTaskCreation: false };
  const request = spyOn(commands, "daemonJsonRequest").mockResolvedValue({
    status: "ok", data: { connectionGeneration: "12", status: 200, outcome: { kind: "json", body: [bot] } },
  });
  const fetcher = spyOn(globalThis, "fetch").mockRejectedValue(new Error("Unexpected WebView fetch"));
  try {
    expect(await agentDaemon.bots(undefined, scope)).toEqual([bot]);
    expect(request).toHaveBeenCalledWith(scope, expect.objectContaining({ method: "GET", path: "/bots" }), null);
    expect(fetcher).not.toHaveBeenCalled();
  } finally {
    bootstrap.mockRestore();
    request.mockRestore();
    fetcher.mockRestore();
  }
});

test("a stale avatar draft cannot be posted to an older daemon", async () => {
  const peer = { ...scope, expectedOrigin: "https://previous-daemon.example" };
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: { ...snapshot, baseUrl: peer.expectedOrigin } });
  const request = spyOn(commands, "daemonJsonRequest").mockRejectedValue(new Error("Unexpected write"));
  try {
    recordDaemonHealthProtocol(peer, 13);
    await expect(agentDaemon.create("New", peer, metheusAvatar)).rejects.toMatchObject({ code: "shell_daemon_request_denied" });
    await expect(agentDaemon.updateBot("existing", { avatar: metheusAvatar }, peer)).rejects.toMatchObject({ code: "shell_daemon_request_denied" });
    expect(request).not.toHaveBeenCalled();
    expect(protocolMismatch(peer.expectedOrigin, peer.connectionGeneration)).toBeUndefined();
  } finally {
    bootstrap.mockRestore();
    request.mockRestore();
  }
});

test("Bot capabilities require a compatible health observation on this connection", async () => {
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: snapshot });
  const probe = spyOn(commands, "probeDaemonProtocol").mockResolvedValueOnce({ status: "ok", data: { ...daemonHealth, protocolVersion: 10 } })
    .mockResolvedValue({ status: "ok", data: { ...daemonHealth, protocolVersion: 11 } });
  const request = spyOn(commands, "daemonJsonRequest").mockResolvedValue({
    status: "ok", data: { connectionGeneration: "12", status: 200, outcome: { kind: "json", body: { botComputer: "paused" } } },
  });
  try {
    await expect(agentDaemon.capabilities(botId, undefined, scope)).resolves.toEqual({ botComputer: "unsupported" });
    const signal = new AbortController().signal;
    await expect(agentDaemon.openScreen(botId, signal, scope)).rejects.toMatchObject({ code: "shell_daemon_request_denied" });
    await expect(agentDaemon.screenThumbnail(botId, signal, scope)).rejects.toMatchObject({ code: "shell_daemon_request_denied" });
    expect(request).not.toHaveBeenCalled();
    await probeDaemonProtocol(baseUrl, { pairedScope: scope });
    await expect(agentDaemon.capabilities(botId, undefined, scope)).resolves.toEqual({ botComputer: "paused" });
    expect(request).toHaveBeenCalledWith(scope, expect.objectContaining({ method: "GET", path: `/bots/${botId}/capabilities` }), null);
    expect(probe).toHaveBeenCalledTimes(2);
    bootstrap.mockResolvedValue({ status: "ok", data: { ...snapshot, connectionGeneration: "13" } });
    await expect(agentDaemon.capabilities(botId, undefined, scope)).rejects.toMatchObject({ code: "desktop_connection_changed" });
  } finally {
    bootstrap.mockRestore();
    probe.mockRestore();
    request.mockRestore();
  }
});

test("an aborted JSON query cancels its original native request", async () => {
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: snapshot });
  const controller = new AbortController();
  const started = Promise.withResolvers<void>();
  const result = Promise.withResolvers<Awaited<ReturnType<typeof commands.daemonJsonRequest>>>();
  const request = spyOn(commands, "daemonJsonRequest").mockImplementation(() => {
    started.resolve();
    return result.promise;
  });
  const register = spyOn(commands, "registerDaemonRequest").mockResolvedValue({ status: "ok", data: null });
  const cancel = spyOn(commands, "cancelDaemonRequest").mockImplementation(async () => {
    result.resolve({ status: "error", error: { code: "shell_daemon_request_cancelled", message: "Cancelled" } });
    return { status: "ok", data: null };
  });
  try {
    const pending = agentDaemon.bots(controller.signal, scope);
    await started.promise;
    const id = request.mock.calls[0]?.[2];
    expect(id).toEqual(expect.any(String));
    const handle = { ...scope, cancellationId: id };
    expect(register).toHaveBeenCalledWith(handle);
    controller.abort(new Error("Navigation changed"));
    await expect(pending).rejects.toThrow("Navigation changed");
    expect(cancel).toHaveBeenCalledWith(handle);
  } finally {
    bootstrap.mockRestore();
    request.mockRestore();
    register.mockRestore();
    cancel.mockRestore();
  }
});

test.each([401, 409])("an HTTP %d from a previous generation cannot change the active connection", async status => {
  const bootstrap = spyOn(commands, "bootstrap")
    .mockResolvedValue({ status: "ok", data: { ...snapshot, connectionGeneration: "13" } });
  const request = spyOn(commands, "daemonJsonRequest").mockResolvedValue({ status: "ok", data: {
    connectionGeneration: "12", status,
    outcome: status === 401
      ? { kind: "problem", problem: { code: "device_pairing_required", message: "Pair again" } }
      : { kind: "protocol_mismatch", protocolVersion: 6 },
  } });
  try {
    await expect(agentDaemon.bots(undefined, scope)).rejects.toMatchObject({ problem: { code: "desktop_connection_changed" } });
    expect(request).toHaveBeenCalledWith(scope, expect.objectContaining({ path: "/bots" }), null);
    expect(protocolMismatch(baseUrl)).toBeUndefined();
  } finally {
    bootstrap.mockRestore();
    request.mockRestore();
  }
});

test("the protocol upgrade requires the native mismatch outcome and HTTP 409", async () => {
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: snapshot });
  const request = spyOn(commands, "daemonJsonRequest").mockResolvedValueOnce({ status: "ok", data: {
    connectionGeneration: "12", status: 409,
    outcome: { kind: "problem", problem: { code: "provider_switch_confirmation_required", message: "Confirm switch" } },
  } }).mockResolvedValueOnce({ status: "ok", data: {
    connectionGeneration: "12", status: 409, outcome: { kind: "protocol_mismatch", protocolVersion: 6 },
  } });
  try {
    await expect(agentDaemon.bots(undefined, scope)).rejects.toMatchObject({ code: "provider_switch_confirmation_required", status: 409 });
    expect(protocolMismatch(baseUrl)).toBeUndefined();
    await expect(agentDaemon.bots(undefined, scope)).rejects.toBeInstanceOf(ProtocolMismatch);
    expect(protocolMismatch(baseUrl)).toMatchObject({ daemonVersion: 6, reason: "app-too-old" });
  } finally {
    const mismatch = protocolMismatch(baseUrl);
    if (mismatch) clearProtocolMismatch(mismatch);
    bootstrap.mockRestore();
    request.mockRestore();
  }
});

test("an outdated verified loopback daemon blocks a paired request before HTTP dispatch", async () => {
  const expectedOrigin = "http://127.0.0.1:8765";
  const localScope = { ...scope, expectedOrigin };
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: { ...snapshot, baseUrl: expectedOrigin } });
  const request = spyOn(commands, "daemonJsonRequest").mockResolvedValue({ status: "error", error: {
    code: "protocol_version_mismatch", baseUrl: expectedOrigin, protocolVersion: 7,
  } });
  try {
    await expect(agentDaemon.bots(undefined, localScope)).rejects.toBeInstanceOf(ProtocolMismatch);
    expect(protocolMismatch(expectedOrigin)).toMatchObject({ daemonVersion: 7, reason: "daemon-too-old" });
    expect(daemonHealthProtocol(localScope)).toBe(7);
    await expect(agentDaemon.bots(undefined, localScope)).rejects.toBeInstanceOf(ProtocolMismatch);
    expect(request).toHaveBeenCalledTimes(1);
  } finally {
    const mismatch = protocolMismatch(expectedOrigin);
    if (mismatch) clearProtocolMismatch(mismatch);
    bootstrap.mockRestore();
    request.mockRestore();
  }
});

test.each([
  ["Conversation", "/bots/bot/events", "41", { kind: "event", id: "42", event: "item", data: "{}" }, { id: "42", event: "item", data: {} }],
  ["Conversation Sync", "/conversations/events", null, { kind: "event", id: null, event: "caught_up", data: "null" }, { event: "caught_up" }],
] as const)("%s consumes native frames and acknowledges them after delivery", async (name, path, lastEventId, payload, expected) => {
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: snapshot });
  const probe = spyOn(commands, "probeDaemonProtocol").mockResolvedValue({ status: "ok", data: daemonHealth });
  const register = spyOn(commands, "registerDaemonRequest").mockResolvedValue({ status: "ok", data: null });
  const fetcher = spyOn(globalThis, "fetch").mockRejectedValue(new Error("Unexpected WebView fetch"));
  const delivered: unknown[] = [];
  const messages: StreamFrame["payload"][] = [{ kind: "connected" }];
  if (name === "Conversation Sync") messages.push({ kind: "event", id: null, event: "error",
    data: JSON.stringify({ code: "future_daemon_problem", message: "A newer daemon problem" }) });
  messages.push(payload);
  const acknowledgments = messages.map(() => Promise.withResolvers<void>());
  const cancel = spyOn(commands, "cancelDaemonRequest").mockImplementation(async () => {
    acknowledgments.forEach(({ resolve }) => resolve());
    return { status: "ok", data: null };
  });
  const stream = spyOn(commands, "streamDaemonEvents").mockImplementation(async (_, request, channel) => {
    expect(request).toEqual({ path, lastEventId });
    for (const [sequence, message] of messages.entries()) {
      channel.onmessage({ connectionGeneration: "12", sequence, payload: message });
      await acknowledgments[sequence]!.promise;
    }
    return { status: "ok", data: { connectionGeneration: "12", status: 200, outcome: { kind: "empty" } } };
  });
  const acknowledge = spyOn(commands, "acknowledgeDaemonStream").mockImplementation(async (_, sequence) => {
    expect(delivered).toEqual(sequence === messages.length - 1 ? [expected] : []);
    acknowledgments[sequence]!.resolve();
    return { status: "ok", data: null };
  });
  try {
    const signal = AbortSignal.timeout(1500);
    if (name === "Conversation") {
      await followConversation("bot", "41", signal, () => {}, frame => delivered.push(frame), scope);
    } else {
      await followConversationSync(scope, signal, frame => delivered.push(frame));
    }
    const handle = { ...scope, cancellationId: expect.any(String) };
    expect(register).toHaveBeenCalledWith(handle);
    expect(acknowledge.mock.calls).toEqual(messages.map((_, sequence) => [handle, sequence]));
    expect(cancel).not.toHaveBeenCalled();
    expect(fetcher).not.toHaveBeenCalled();
  } finally {
    bootstrap.mockRestore();
    probe.mockRestore();
    register.mockRestore();
    stream.mockRestore();
    acknowledge.mockRestore();
    cancel.mockRestore();
    fetcher.mockRestore();
  }
});

test("RFB acknowledgments stay consecutive when the next chunk arrives before the previous invocation resolves", async () => {
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: snapshot });
  const register = spyOn(commands, "registerDaemonRequest").mockResolvedValue({ status: "ok", data: null });
  const first = Promise.withResolvers<void>();
  const second = Promise.withResolvers<void>();
  const stream = spyOn(commands, "watchBotScreen").mockImplementation(async (_, __, ___, frames) => {
    frames.onmessage(new Uint8Array([1]).buffer);
    await first.promise;
    frames.onmessage(new Uint8Array([2]).buffer);
    await second.promise;
    return { status: "ok", data: { connectionGeneration: "12", status: 101, outcome: { kind: "empty" } } };
  });
  const sequences: number[] = [];
  const ack = spyOn(commands, "acknowledgeDaemonStream").mockImplementation(async (_, sequence) => {
    sequences.push(sequence);
    if (sequences.length === 1) {
      first.resolve();
      await second.promise;
    } else second.resolve();
    return { status: "ok", data: null };
  });
  const channel = new ScreenChannel();
  const received: number[] = [];
  channel.onmessage = ({ data }) => received.push(...new Uint8Array(data));
  recordDaemonHealthProtocol(scope, 13);
  try {
    await agentDaemon.watchScreen(botId, scope, null, channel);
    expect(received).toEqual([1, 2]);
    expect(sequences).toEqual([0, 1]);
  } finally {
    channel.close();
    recordDaemonHealthProtocol(scope, daemonHealth.protocolVersion);
    bootstrap.mockRestore();
    register.mockRestore();
    stream.mockRestore();
    ack.mockRestore();
  }
});

test("controlScreen rejects non-control events and invalid grants before delivery or acknowledgment", async () => {
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: snapshot });
  const register = spyOn(commands, "registerDaemonRequest").mockResolvedValue({ status: "ok", data: null });
  const stream = spyOn(commands, "streamDaemonEvents");
  const acknowledge = spyOn(commands, "acknowledgeDaemonStream").mockResolvedValue({ status: "ok", data: null });
  const cancel = spyOn(commands, "cancelDaemonRequest");
  const received: unknown[] = [];
  recordDaemonHealthProtocol(scope, 11);
  try {
    const invalid = [
      { event: "frame", id: null, data: "{}" },
      { event: "control", id: "1", data: '{"controller":true,"connection":"x","revision":"y","status":"controlled"}' },
      { event: "control", id: null, data: "{}" },
      { event: "control", id: null, data: '{"controller":false,"connection":"x","revision":"y","status":"failed_to_stop","reason":"unexpected"}' },
      { event: "control", id: null, data: '{"controller":false,"connection":"x","revision":"y","status":"toString"}' },
    ];
    for (const payload of invalid) {
      const ended = Promise.withResolvers<Awaited<ReturnType<typeof commands.streamDaemonEvents>>>();
      stream.mockImplementationOnce((_, __, channel) => {
        channel.onmessage({ connectionGeneration: "12", sequence: 0, payload: { kind: "event", ...payload } });
        return ended.promise;
      });
      cancel.mockImplementationOnce(async () => {
        ended.resolve({ status: "error", error: { code: "shell_daemon_request_cancelled", message: "Cancelled" } });
        return { status: "ok", data: null };
      });
      await expect(agentDaemon.controlScreen("bot", AbortSignal.timeout(1500), scope, data => received.push(data)))
        .rejects.toMatchObject({ code: "shell_daemon_response_invalid" });
    }
    expect(received).toEqual([]);
    expect(acknowledge).not.toHaveBeenCalled();
  } finally {
    recordDaemonHealthProtocol(scope, daemonHealth.protocolVersion);
    bootstrap.mockRestore();
    register.mockRestore();
    stream.mockRestore();
    acknowledge.mockRestore();
    cancel.mockRestore();
  }
});

test.each(["abort", "generation", "frame generation"] as const)("a stream cancelled by %s drops pending frames", async reason => {
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: snapshot });
  const register = spyOn(commands, "registerDaemonRequest").mockResolvedValue({ status: "ok", data: null });
  const controller = new AbortController();
  const incoming = Promise.withResolvers<Parameters<typeof commands.streamDaemonEvents>[2]>();
  const ended = Promise.withResolvers<Awaited<ReturnType<typeof commands.streamDaemonEvents>>>();
  const stream = spyOn(commands, "streamDaemonEvents").mockImplementation((_, __, channel) => {
    incoming.resolve(channel);
    return ended.promise;
  });
  const acknowledge = spyOn(commands, "acknowledgeDaemonStream").mockResolvedValue({ status: "ok", data: null });
  const cancel = spyOn(commands, "cancelDaemonRequest").mockImplementation(async () => {
    ended.resolve({ status: "error", error: { code: "shell_daemon_request_cancelled", message: "Cancelled" } });
    return { status: "ok", data: null };
  });
  const received = () => { throw new Error("Received a cancelled or stale frame"); };
  try {
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(1500)]);
    const pending = followConversation("bot", "41", signal, received, received, scope);
    const channel = await incoming.promise;
    const active = Promise.withResolvers<Awaited<ReturnType<typeof commands.bootstrap>>>();
    bootstrap.mockReturnValue(active.promise);
    channel.onmessage({ connectionGeneration: reason === "frame generation" ? "13" : "12", sequence: 0, payload: { kind: "connected" } });
    if (reason === "abort") controller.abort(new Error("Navigated away"));
    active.resolve({ status: "ok", data: reason === "generation" ? { ...snapshot, connectionGeneration: "13" } : snapshot });
    if (reason === "abort") await expect(pending).rejects.toThrow("Navigated away");
    else await expect(pending).rejects.toMatchObject({ code: "desktop_connection_changed" });
    expect(acknowledge).not.toHaveBeenCalled();
    expect(cancel).toHaveBeenCalledWith(stream.mock.calls[0]?.[0]);
  } finally {
    controller.abort();
    bootstrap.mockRestore();
    register.mockRestore();
    stream.mockRestore();
    acknowledge.mockRestore();
    cancel.mockRestore();
  }
});

test("Conversation Sync cannot probe a replacement pairing at the same origin", async () => {
  const bootstrap = spyOn(commands, "bootstrap")
    .mockResolvedValue({ status: "ok", data: { ...snapshot, connectionGeneration: "13" } });
  const probe = spyOn(commands, "probeDaemonProtocol").mockResolvedValue({ status: "error", error: {
    code: "protocol_version_mismatch", baseUrl, protocolVersion: 6,
  } });
  const register = spyOn(commands, "registerDaemonRequest").mockResolvedValue({ status: "ok", data: null });
  const cancel = spyOn(commands, "cancelDaemonRequest").mockResolvedValue({ status: "ok", data: null });
  try {
    await expect(followConversationSync(scope, AbortSignal.timeout(1500), () => {}))
      .rejects.toMatchObject({ code: "desktop_connection_changed" });
    expect(probe).not.toHaveBeenCalled();
    expect(protocolMismatch(baseUrl)).toBeUndefined();
  } finally {
    const mismatch = protocolMismatch(baseUrl);
    if (mismatch) clearProtocolMismatch(mismatch);
    bootstrap.mockRestore();
    probe.mockRestore();
    register.mockRestore();
    cancel.mockRestore();
  }
});

test.each([401, 409])("an SSE HTTP %d from a previous generation has no terminal effect", async status => {
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: snapshot });
  const probe = spyOn(commands, "probeDaemonProtocol").mockResolvedValue({ status: "ok", data: daemonHealth });
  const register = spyOn(commands, "registerDaemonRequest").mockResolvedValue({ status: "ok", data: null });
  const stream = spyOn(commands, "streamDaemonEvents").mockImplementation(async () => {
    bootstrap.mockResolvedValue({ status: "ok", data: { ...snapshot, connectionGeneration: "13" } });
    return { status: "ok", data: { connectionGeneration: "12", status, outcome: status === 401
      ? { kind: "problem", problem: { code: "device_pairing_required", message: "Pair again" } }
      : { kind: "protocol_mismatch", protocolVersion: 6 } } };
  });
  try {
    await expect(followConversationSync(scope, AbortSignal.timeout(1500), () => {}))
      .rejects.toMatchObject({ code: "desktop_connection_changed" });
    expect(protocolMismatch(baseUrl)).toBeUndefined();
  } finally {
    bootstrap.mockRestore();
    probe.mockRestore();
    register.mockRestore();
    stream.mockRestore();
  }
});

test("a successful native health probe records the observed protocol for its connection scope", async () => {
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: snapshot });
  const probe = spyOn(commands, "probeDaemonProtocol").mockResolvedValue({ status: "ok", data: { ...daemonHealth, protocolVersion: 9 } });
  try {
    await expect(probeDaemonProtocol(baseUrl, { pairedScope: scope })).resolves.toBe(true);
    expect(daemonHealthProtocol(scope)).toBe(9);
    expect(daemonSupportsProtocol(scope, 8)).toBe(true);
    expect(daemonSupportsProtocol(scope, 9)).toBe(true);
    expect(daemonSupportsProtocol(scope, 10)).toBe(false);
    expect(daemonSupportsProtocol({ ...scope, connectionGeneration: "13" }, 0)).toBe(false);
    expect(daemonSupportsProtocol({ ...scope, expectedOrigin: "https://other.example" }, 0)).toBe(false);
  } finally {
    bootstrap.mockRestore();
    probe.mockRestore();
  }
});

test.each(["ok", "error"] as const)("a late health %s cannot change observations after same-origin reconnect", async status => {
  const expectedOrigin = "https://stale-health.example";
  const staleScope = { expectedOrigin, connectionGeneration: "12" };
  const original = { ...snapshot, baseUrl: expectedOrigin };
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: original });
  const probe = spyOn(commands, "probeDaemonProtocol").mockImplementation(async () => {
    bootstrap.mockResolvedValue({ status: "ok", data: { ...original, connectionGeneration: "13" } });
    return status === "ok" ? { status, data: daemonHealth }
      : { status, error: { code: "protocol_version_mismatch", baseUrl: expectedOrigin, protocolVersion: 6 } };
  });
  try {
    await expect(probeDaemonProtocol(expectedOrigin, { pairedScope: staleScope }))
      .rejects.toMatchObject({ code: "desktop_connection_changed" });
    expect(daemonHealthProtocol(staleScope)).toBeUndefined();
    expect(daemonHealthProtocol({ expectedOrigin, connectionGeneration: "13" })).toBeUndefined();
    expect(protocolMismatch(expectedOrigin)).toBeUndefined();
  } finally {
    bootstrap.mockRestore();
    probe.mockRestore();
  }
});

test("the health probe preserves native TLS diagnostics without WebView fetch", async () => {
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: snapshot });
  const probe = spyOn(commands, "probeDaemonProtocol").mockResolvedValue({
    status: "error", error: { code: "shell_daemon_certificate_untrusted", message: "Untrusted certificate" },
  });
  const fetcher = spyOn(globalThis, "fetch").mockRejectedValue(new Error("Unexpected WebView fetch"));
  try {
    await expect(probeDaemonProtocol(baseUrl)).rejects.toMatchObject({
      problem: { code: "shell_daemon_certificate_untrusted" },
    });
    expect(probe).toHaveBeenCalledWith(scope, null);
    expect(fetcher).not.toHaveBeenCalled();
  } finally {
    bootstrap.mockRestore();
    probe.mockRestore();
    fetcher.mockRestore();
  }
});

test("streaming frames validates against watched connection state without calling bootstrap per frame", async () => {
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: snapshot });
  const listen = spyOn(events.connectionChanged, "listen").mockResolvedValue(() => {});
  const register = spyOn(commands, "registerDaemonRequest").mockResolvedValue({ status: "ok", data: null });
  const acknowledge = spyOn(commands, "acknowledgeDaemonStream").mockResolvedValue({ status: "ok", data: null });
  const delivered: unknown[] = [];
  const stream = spyOn(commands, "streamDaemonEvents").mockImplementation(async (_, __, channel) => {
    const frames: StreamFrame["payload"][] = [
      { kind: "connected" },
      { kind: "event", id: "42", event: "item", data: "{}" },
      { kind: "event", id: "43", event: "item", data: "{}" },
    ];
    for (const [sequence, payload] of frames.entries()) {
      channel.onmessage({ connectionGeneration: "12", sequence, payload });
      await Promise.resolve();
      await Promise.resolve();
    }
    return { status: "ok", data: { connectionGeneration: "12", status: 200, outcome: { kind: "empty" } } };
  });
  initializeConnection(snapshot);
  const stop = watchConnection(() => {});
  try {
    await Promise.resolve();
    bootstrap.mockClear();
    await followConversation("bot", "41", AbortSignal.timeout(1500), () => {}, frame => delivered.push(frame), scope);
    expect(delivered).toHaveLength(2);
    expect(bootstrap).not.toHaveBeenCalled();
  } finally {
    stop();
    bootstrap.mockRestore();
    listen.mockRestore();
    register.mockRestore();
    acknowledge.mockRestore();
    stream.mockRestore();
  }
});

test("observePairedDaemonHealth rejects below-floor daemons without mutating the shared mismatch registry", async () => {
  const expectedOrigin = "https://observe-only.example";
  const observedScope = { expectedOrigin, connectionGeneration: "42" };
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({
    status: "ok", data: { ...snapshot, baseUrl: expectedOrigin, connectionGeneration: "42" },
  });
  const register = spyOn(commands, "registerDaemonRequest").mockResolvedValue({ status: "ok", data: null });
  const probe = spyOn(commands, "probeDaemonProtocol").mockResolvedValue({
    status: "error", error: { code: "protocol_version_mismatch", baseUrl: expectedOrigin, protocolVersion: 6 },
  });
  try {
    await expect(observePairedDaemonHealth(observedScope, AbortSignal.timeout(1500)))
      .rejects.toBeInstanceOf(ProtocolMismatch);
    expect(protocolMismatch(expectedOrigin, "42")).toBeUndefined();
    expect(daemonHealthProtocol(observedScope)).toBe(6);
  } finally {
    bootstrap.mockRestore();
    register.mockRestore();
    probe.mockRestore();
  }
});
