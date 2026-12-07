import * as tauriCore from "@tauri-apps/api/core";
import { mock } from "bun:test";
import type { BootstrapState, CancellationHandle, ConnectionScope, JsonRequest, JsonResponse } from "../../src/lib/generated/bindings.ts";
import { decodeProblem } from "../../src/lib/problems.ts";

const cancellations = new Map<string, AbortController>();
const invalidResponse = { code: "shell_daemon_response_invalid", message: "Invalid daemon response" } as const;
const unreachable = { code: "shell_daemon_unreachable", message: "Could not reach the daemon" } as const;

type Invocation =
  | ["bootstrap"]
  | ["register_daemon_request", { handle: CancellationHandle }]
  | ["cancel_daemon_request", { handle: CancellationHandle }]
  | ["probe_daemon_protocol", { scope: ConnectionScope; cancellationId: string | null }]
  | ["daemon_json_request", { scope: ConnectionScope; cancellationId: string | null; request: JsonRequest }];

// Keep the existing HTTP fixtures usable by the component tests at the Tauri invoke boundary.
async function invokeFixture(...invocation: Invocation) {
  const [command, args] = invocation;
  const shell = globalThis.__METHEUS_SHELL__;
  if (command === "bootstrap") {
    const service = shell?.service;
    const paired = service?.paired?.() ?? Boolean(service?.deviceToken?.());
    return {
      paired, baseUrl: paired && service ? service.baseUrl() : null, connectionGeneration: "0",
      localDaemon: { baseUrl: "http://127.0.0.1:8765", autostart: false, paired: false },
      protocol: shell?.protocol ?? { version: 6, header: "x-metheus-protocol-version" },
      problem: null, revokedOrigin: null,
    } satisfies BootstrapState;
  }
  if (command === "register_daemon_request") {
    cancellations.set(args.handle.cancellationId, new AbortController());
    return null;
  }
  if (command === "cancel_daemon_request") {
    cancellations.get(args.handle.cancellationId)?.abort();
    cancellations.delete(args.handle.cancellationId);
    return null;
  }
  if (!shell) throw new Error(`Missing desktop fixture for ${command}`);
  const { scope, cancellationId } = args;
  const signal = cancellationId ? cancellations.get(cancellationId)?.signal : undefined;
  const { expectedOrigin, connectionGeneration } = scope;
  const request = command === "daemon_json_request" ? args.request : undefined;
  const headers = new Headers(request?.headers);
  if (request) {
    headers.set("authorization", `Bearer ${shell.service.deviceToken?.()}`);
    if (shell.protocol) headers.set(shell.protocol.header, String(shell.protocol.version));
    if (request.body) headers.set("content-type", "application/json");
  }
  const options: RequestInit = { headers, redirect: "error", cache: "no-store" };
  if (signal) options.signal = signal;
  if (request) {
    if (request.method !== "GET") options.method = request.method;
    if (request.body !== null) options.body = request.body;
  }
  try {
    const response = await globalThis.fetch(`${expectedOrigin}${request?.path ?? "/health"}`, options).catch(async () => {
      if (await shell.service.certificateUntrusted?.(expectedOrigin)) {
        throw { code: "shell_daemon_certificate_untrusted", message: "Certificate is untrusted" };
      }
      throw unreachable;
    });
    const { status } = response;
    if (response.ok && (status === 204 || (request?.method === "POST" && request.path.endsWith("/messages")))) {
      void response.body?.cancel();
      return { connectionGeneration, status, outcome: { kind: "empty" } } satisfies JsonResponse;
    }
    if (request && status === 401) {
      return { connectionGeneration, status, outcome: {
        kind: "problem", problem: { code: "device_pairing_required", message: "Pair this device again" },
      } } satisfies JsonResponse;
    }
    const text = await response.text().catch(() => { throw unreachable; });
    let body: unknown;
    try { body = JSON.parse(text); } catch { /* invalid fixture response */ }
    const record = typeof body === "object" && body !== null ? body as Record<string, unknown> : {};
    if (!request) {
      if (!response.ok || body === undefined) throw invalidResponse;
      if (record.service !== "metheus-agent-daemon") throw { ...invalidResponse, field: "baseUrl" };
      const protocolVersion = record.protocolVersion ?? 0;
      if (protocolVersion !== shell.protocol.version) {
        throw { code: "protocol_version_mismatch", baseUrl: expectedOrigin, protocolVersion };
      }
      return connectionGeneration;
    }
    let outcome: JsonResponse["outcome"];
    if (response.ok && text === "") outcome = { kind: "empty" };
    else if (response.ok && body !== undefined) outcome = { kind: "json", body };
    else if (status === 409 && record.code === "protocol_version_mismatch" && typeof record.protocolVersion === "number") {
      outcome = { kind: "protocol_mismatch", protocolVersion: record.protocolVersion };
    } else outcome = { kind: "problem", problem: decodeProblem(body) ?? invalidResponse };
    return { connectionGeneration, status, outcome } satisfies JsonResponse;
  } finally {
    if (cancellationId) cancellations.delete(cancellationId);
  }
}

mock.module("@tauri-apps/api/core", () => ({ ...tauriCore, invoke: invokeFixture }));
