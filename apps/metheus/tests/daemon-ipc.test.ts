import { expect, spyOn, test } from "bun:test";
import { agentDaemon, followConversation, followConversationSync } from "../src/lib/agentDaemon.ts";
import { clearProtocolMismatch, probeDaemonProtocol, ProtocolMismatch, protocolMismatch } from "../src/lib/daemonProtocol.ts";
import { commands, type BootstrapState, type StreamFrame } from "../src/lib/generated/bindings.ts";

const baseUrl = "https://native-daemon.example";
const snapshot: BootstrapState = {
  paired: true,
  baseUrl,
  connectionGeneration: "12",
  localDaemon: { baseUrl: "http://127.0.0.1:8765", autostart: false, paired: false },
  protocol: { version: 6, header: "x-metheus-protocol-version" },
  problem: null,
  revokedOrigin: null,
};

const scope = { expectedOrigin: baseUrl, connectionGeneration: "12" };

test("JSON callers use a scoped native request without WebView fetch", async () => {
  const bootstrap = spyOn(commands, "bootstrap").mockResolvedValue({ status: "ok", data: snapshot });
  const bot = { id: "native", name: "Native Bot", duties: null, allowAutonomousTaskCreation: false };
  const request = spyOn(commands, "daemonJsonRequest").mockResolvedValue({
    status: "ok", data: { connectionGeneration: "12", status: 200, outcome: { kind: "json", body: [bot] } },
  });
  const fetcher = spyOn(globalThis, "fetch").mockRejectedValue(new Error("Unexpected WebView fetch"));
  try {
    expect(await agentDaemon.bots()).toEqual([bot]);
    expect(request).toHaveBeenCalledWith(scope, expect.objectContaining({ method: "GET", path: "/bots" }), null);
    expect(fetcher).not.toHaveBeenCalled();
  } finally {
    bootstrap.mockRestore();
    request.mockRestore();
    fetcher.mockRestore();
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
    const pending = agentDaemon.bots(controller.signal);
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
    .mockResolvedValue({ status: "ok", data: { ...snapshot, connectionGeneration: "13" } })
    .mockResolvedValueOnce({ status: "ok", data: snapshot });
  const request = spyOn(commands, "daemonJsonRequest").mockResolvedValue({ status: "ok", data: {
    connectionGeneration: "12", status,
    outcome: status === 401
      ? { kind: "problem", problem: { code: "device_pairing_required", message: "Pair again" } }
      : { kind: "protocol_mismatch", protocolVersion: 5 },
  } });
  try {
    await expect(agentDaemon.bots()).rejects.toMatchObject({ problem: { code: "desktop_connection_changed" } });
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
    connectionGeneration: "12", status: 409, outcome: { kind: "protocol_mismatch", protocolVersion: 5 },
  } });
  try {
    await expect(agentDaemon.bots()).rejects.toMatchObject({ code: "provider_switch_confirmation_required", status: 409 });
    expect(protocolMismatch(baseUrl)).toBeUndefined();
    await expect(agentDaemon.bots()).rejects.toBeInstanceOf(ProtocolMismatch);
    expect(protocolMismatch(baseUrl)?.daemonVersion).toBe(5);
  } finally {
    const mismatch = protocolMismatch(baseUrl);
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
  const probe = spyOn(commands, "probeDaemonProtocol").mockResolvedValue({ status: "ok", data: "12" });
  const register = spyOn(commands, "registerDaemonRequest").mockResolvedValue({ status: "ok", data: null });
  const fetcher = spyOn(globalThis, "fetch").mockRejectedValue(new Error("Unexpected WebView fetch"));
  const delivered: unknown[] = [];
  const acknowledgments = [Promise.withResolvers<void>(), Promise.withResolvers<void>()];
  const stream = spyOn(commands, "streamDaemonEvents").mockImplementation(async (_, request, channel) => {
    expect(request).toEqual({ path, lastEventId });
    for (const [sequence, message] of ([{ kind: "connected" }, payload] satisfies StreamFrame["payload"][]).entries()) {
      channel.onmessage({ connectionGeneration: "12", sequence, payload: message });
      await acknowledgments[sequence]!.promise;
    }
    return { status: "ok", data: { connectionGeneration: "12", status: 200, outcome: { kind: "empty" } } };
  });
  const acknowledge = spyOn(commands, "acknowledgeDaemonStream").mockImplementation(async (_, sequence) => {
    if (sequence === 1) expect(delivered).toEqual([expected]);
    acknowledgments[sequence]!.resolve();
    return { status: "ok", data: null };
  });
  try {
    const signal = AbortSignal.timeout(1500);
    if (name === "Conversation") {
      await followConversation("bot", "41", signal, () => {}, frame => delivered.push(frame));
    } else {
      await followConversationSync(baseUrl, signal, frame => delivered.push(frame));
    }
    const handle = { ...scope, cancellationId: expect.any(String) };
    expect(register).toHaveBeenCalledWith(handle);
    expect(acknowledge.mock.calls).toEqual([[handle, 0], [handle, 1]]);
    expect(fetcher).not.toHaveBeenCalled();
  } finally {
    bootstrap.mockRestore();
    probe.mockRestore();
    register.mockRestore();
    stream.mockRestore();
    acknowledge.mockRestore();
    fetcher.mockRestore();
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
    const pending = followConversation("bot", "41", signal, received, received);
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
    .mockResolvedValue({ status: "ok", data: { ...snapshot, connectionGeneration: "13" } })
    .mockResolvedValueOnce({ status: "ok", data: snapshot });
  const probe = spyOn(commands, "probeDaemonProtocol").mockResolvedValue({ status: "error", error: {
    code: "protocol_version_mismatch", baseUrl, protocolVersion: 5,
  } });
  const register = spyOn(commands, "registerDaemonRequest").mockResolvedValue({ status: "ok", data: null });
  const cancel = spyOn(commands, "cancelDaemonRequest").mockResolvedValue({ status: "ok", data: null });
  try {
    await expect(followConversationSync(baseUrl, AbortSignal.timeout(1500), () => {}))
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
  const probe = spyOn(commands, "probeDaemonProtocol").mockResolvedValue({ status: "ok", data: "12" });
  const register = spyOn(commands, "registerDaemonRequest").mockResolvedValue({ status: "ok", data: null });
  const stream = spyOn(commands, "streamDaemonEvents").mockImplementation(async () => {
    bootstrap.mockResolvedValue({ status: "ok", data: { ...snapshot, connectionGeneration: "13" } });
    return { status: "ok", data: { connectionGeneration: "12", status, outcome: status === 401
      ? { kind: "problem", problem: { code: "device_pairing_required", message: "Pair again" } }
      : { kind: "protocol_mismatch", protocolVersion: 5 } } };
  });
  try {
    await expect(followConversationSync(baseUrl, AbortSignal.timeout(1500), () => {}))
      .rejects.toMatchObject({ code: "desktop_connection_changed" });
    expect(protocolMismatch(baseUrl)).toBeUndefined();
  } finally {
    bootstrap.mockRestore();
    probe.mockRestore();
    register.mockRestore();
    stream.mockRestore();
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
