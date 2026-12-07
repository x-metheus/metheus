import { expect, spyOn, test } from "bun:test";
import { agentDaemon } from "../src/lib/agentDaemon.ts";
import { clearProtocolMismatch, probeDaemonProtocol, ProtocolMismatch, protocolMismatch } from "../src/lib/daemonProtocol.ts";
import { commands, type BootstrapState } from "../src/lib/generated/bindings.ts";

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
