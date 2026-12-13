import * as tauriCore from "@tauri-apps/api/core";
import * as tauriEvent from "@tauri-apps/api/event";
import * as tauriWebview from "@tauri-apps/api/webview";
import { mock } from "bun:test";
import type { BootstrapState, CancellationHandle, ConnectionScope, DaemonHealthObservation, DaemonProtocol, JsonRequest, JsonResponse, ScreenGrant, StreamFrame, StreamRequest } from "../../src/lib/generated/bindings.ts";
import { decodeDaemonProblem } from "../../src/lib/problems.ts";

const cancellations = new Map<string, AbortController>();
const pendingFrames = new Map<string, { sequence: number; received: () => void }>();
const invalidResponse = { code: "shell_daemon_response_invalid", message: "Invalid daemon response" } as const;
const unreachable = { code: "shell_daemon_unreachable", message: "Could not reach the daemon" } as const;

interface NativeFixture {
  baseUrl?: string | (() => string | null);
  protocol?: DaemonProtocol;
  bootstrap?: Partial<BootstrapState>;
  certificateUntrusted?: boolean;
  watchScreen?: (bot: string, grant: ScreenGrant | null, signal: AbortSignal, deliver: (bytes: ArrayBuffer) => Promise<void>) => Promise<void>;
  handlers?: Record<string, (args: Record<string, unknown>) => unknown>;
}

let fixture: NativeFixture = {};
const defaultProtocol = { version: 9, minDaemonVersion: 9 };
const protocolHeader = "x-metheus-protocol-version";
const defaultLocalDaemon = { baseUrl: "http://127.0.0.1:8765", mode: "manual" as const, managed: false, paired: false };

export function installNativeFixture(options: NativeFixture): () => void {
  const previous = fixture;
  fixture = options;
  return () => { fixture = previous; };
}

function bootstrapFixture(): BootstrapState {
  const origin = typeof fixture.baseUrl === "function" ? fixture.baseUrl() : fixture.baseUrl ?? null;
  return {
    appVersion: "0.1.0",
    paired: origin !== null, baseUrl: origin, connectionGeneration: "0",
    localDaemon: defaultLocalDaemon, protocol: fixture.protocol ?? defaultProtocol,
    problem: null, revokedOrigin: null, preferredLanguages: [], macos: false,
    ...fixture.bootstrap,
  };
}

const eventListeners = new Map<string, Set<tauriEvent.EventCallback<unknown>>>();

async function listenFixture(event: string, handler: tauriEvent.EventCallback<unknown>): Promise<tauriEvent.UnlistenFn> {
  const listeners = eventListeners.get(event) ?? new Set();
  eventListeners.set(event, listeners);
  listeners.add(handler);
  return () => { listeners.delete(handler); };
}

export function emitNativeEvent(event: string, payload: unknown): void {
  for (const receive of eventListeners.get(event) ?? []) receive({ event, id: 1, payload });
}

type DaemonInvocation =
  | ["register_daemon_request", { handle: CancellationHandle }]
  | ["cancel_daemon_request", { handle: CancellationHandle }]
  | ["acknowledge_daemon_stream", { handle: CancellationHandle; sequence: number }]
  | ["watch_bot_screen", { handle: CancellationHandle; bot: string; grant: ScreenGrant | null; frames: FixtureChannel<ArrayBuffer> }]
  | ["stream_daemon_events", { handle: CancellationHandle; request: StreamRequest; frames: FixtureChannel<StreamFrame> }]
  | ["probe_daemon_protocol", { scope: ConnectionScope; cancellationId: string | null }]
  | ["daemon_json_request", { scope: ConnectionScope; cancellationId: string | null; request: JsonRequest }];

async function invokeFixture(command: string, args?: Record<string, unknown>) {
  const handler = fixture.handlers?.[command];
  if (handler) return handler(args ?? {});
  switch (command) {
    case "bootstrap": return bootstrapFixture();
    case "pending_pairing_request":
    case "set_desktop_tools_enabled":
    case "show_device_notification": return null;
    case "register_daemon_request":
    case "cancel_daemon_request":
    case "acknowledge_daemon_stream":
    case "watch_bot_screen":
    case "stream_daemon_events":
    case "probe_daemon_protocol":
    case "daemon_json_request":
      return invokeDaemonFixture(...([command, args] as DaemonInvocation));
    default: throw new Error(`Unexpected native command: ${command}`);
  }
}

// Drive existing HTTP fixtures from the native side of the invoke boundary.
async function invokeDaemonFixture(...invocation: DaemonInvocation) {
  const [command, args] = invocation;
  if (command === "register_daemon_request") {
    cancellations.set(args.handle.cancellationId, new AbortController());
    return null;
  }
  if (command === "cancel_daemon_request") {
    cancellations.get(args.handle.cancellationId)?.abort();
    cancellations.delete(args.handle.cancellationId);
    return null;
  }
  if (command === "acknowledge_daemon_stream") {
    const pending = pendingFrames.get(args.handle.cancellationId);
    if (pending?.sequence === args.sequence) pending.received();
    return null;
  }
  const current = bootstrapFixture();
  const { protocol } = current;
  const stream = command === "stream_daemon_events" ? args : undefined;
  const scope = "scope" in args ? args.scope : args.handle;
  const cancellationId = "cancellationId" in args ? args.cancellationId : args.handle.cancellationId;
  const signal = cancellationId ? cancellations.get(cancellationId)?.signal : undefined;
  const { expectedOrigin, connectionGeneration } = scope;
  const request = command === "daemon_json_request" ? args.request : undefined;
  if ((request || stream) && (!current.paired || current.baseUrl !== expectedOrigin || current.connectionGeneration !== connectionGeneration)) {
    throw { code: "shell_connection_changed", message: "Connection changed" };
  }
  const headers = new Headers();
  if (stream) {
    headers.set("accept", "text/event-stream");
    if (stream.request.lastEventId !== null) headers.set("last-event-id", stream.request.lastEventId);
  }
  if (request || stream) {
    headers.set("authorization", "Bearer fixture-pairing");
    headers.set(protocolHeader, String(protocol.version));
    if (request?.body) headers.set("content-type", "application/json");
  }
  const options: RequestInit = { headers, redirect: "error", cache: "no-store" };
  if (signal) options.signal = signal;
  if (request) {
    if (request.method !== "GET") options.method = request.method;
    if (request.body !== null) options.body = request.body;
  }
  try {
    if (command === "watch_bot_screen") {
      if (!fixture.watchScreen || !signal) throw invalidResponse;
      const id = args.handle.cancellationId;
      let sequence = 0;
      try {
        await fixture.watchScreen(args.bot, args.grant, signal, async bytes => {
          const ack = Promise.withResolvers<void>();
          pendingFrames.set(id, { sequence: sequence++, received: ack.resolve });
          args.frames.onmessage(bytes);
          await ack.promise;
        });
      } finally { pendingFrames.delete(id); }
      return { connectionGeneration, status: 101, outcome: { kind: "empty" } } satisfies JsonResponse;
    }
    const response = await globalThis.fetch(`${expectedOrigin}${request?.path ?? stream?.request.path ?? "/health"}`, options).catch(async () => {
      if (fixture.certificateUntrusted) {
        throw { code: "shell_daemon_certificate_untrusted", message: "Certificate is untrusted" };
      }
      throw unreachable;
    });
    const { status } = response;
    if (stream && response.ok) {
      if (!signal) throw new Error("Missing cancellation for stream fixture");
      await deliverFixtureEvents(response, stream.handle, stream.frames, signal);
      return { connectionGeneration, status, outcome: { kind: "empty" } } satisfies JsonResponse;
    }
    if (response.ok && (status === 204 || (request?.method === "POST" && request.path.endsWith("/messages")))) {
      void response.body?.cancel();
      return { connectionGeneration, status, outcome: { kind: "empty" } } satisfies JsonResponse;
    }
    if ((request || stream) && status === 401) {
      return { connectionGeneration, status, outcome: {
        kind: "problem", problem: { code: "device_pairing_required", message: "Pair this device again" },
      } } satisfies JsonResponse;
    }
    const text = await response.text().catch(() => { throw unreachable; });
    let body: unknown;
    try { body = JSON.parse(text); } catch { /* invalid fixture response */ }
    const record = typeof body === "object" && body !== null ? body as Record<string, unknown> : {};
    if (!request && !stream) {
      if (!response.ok || body === undefined) throw invalidResponse;
      if (record.service !== "metheus-agent-daemon") throw { ...invalidResponse, field: "baseUrl" };
      const { instanceId, protocolVersion = 0 } = record;
      if (typeof instanceId !== "string" || typeof protocolVersion !== "number") throw invalidResponse;
      if (protocolVersion < protocol.minDaemonVersion) {
        throw { code: "protocol_version_mismatch", baseUrl: expectedOrigin, protocolVersion };
      }
      return { connectionGeneration, protocolVersion, instanceId } satisfies DaemonHealthObservation;
    }
    let outcome: JsonResponse["outcome"];
    if (response.ok && text === "") outcome = { kind: "empty" };
    else if (response.ok && body !== undefined) outcome = { kind: "json", body };
    else if (status === 409 && record.code === "protocol_version_mismatch" && typeof record.protocolVersion === "number") {
      outcome = { kind: "protocol_mismatch", protocolVersion: record.protocolVersion };
    } else {
      const decoded = decodeDaemonProblem(body);
      outcome = decoded?.code === "desktop_unknown_daemon_problem"
        ? { kind: "unknown_daemon_problem", code: decoded.daemonCode, message: String(record.message) }
        : { kind: "problem", problem: decoded ?? invalidResponse };
    }
    return { connectionGeneration, status, outcome } satisfies JsonResponse;
  } finally {
    if (cancellationId) cancellations.delete(cancellationId);
  }
}

async function deliverFixtureEvents(response: Response, handle: CancellationHandle, frames: FixtureChannel<StreamFrame>, signal: AbortSignal) {
  if (!response.body || !response.headers.get("content-type")?.startsWith("text/event-stream")) throw invalidResponse;
  const reader = response.body.getReader();
  const decoder = new TextDecoder();
  const { cancellationId, connectionGeneration } = handle;
  const stop = () => {
    pendingFrames.get(cancellationId)?.received();
    void reader.cancel().catch(() => {});
  };
  signal.addEventListener("abort", stop, { once: true });
  let sequence = 0;
  const deliver = async (payload: StreamFrame["payload"]) => {
    signal.throwIfAborted();
    const { promise, resolve } = Promise.withResolvers<void>();
    pendingFrames.set(cancellationId, { sequence, received: resolve });
    frames.onmessage({ connectionGeneration, sequence, payload });
    await promise;
    pendingFrames.delete(cancellationId);
    signal.throwIfAborted();
    sequence++;
  };
  try {
    await deliver({ kind: "connected" });
    let pending = "";
    while (true) {
      const chunk = await reader.read();
      if (chunk.done) return;
      pending += decoder.decode(chunk.value, { stream: true });
      for (let end = pending.indexOf("\n\n"); end >= 0; end = pending.indexOf("\n\n")) {
        const fields = pending.slice(0, end).split("\n");
        pending = pending.slice(end + 2);
        const event = fields.find(line => line.startsWith("event: "))?.slice(7);
        if (!event) continue;
        const id = fields.find(line => line.startsWith("id: "))?.slice(4) ?? null;
        const data = fields.filter(line => line.startsWith("data: ")).map(line => line.slice(6)).join("\n");
        await deliver({ kind: "event", id, event, data });
      }
    }
  } finally {
    signal.removeEventListener("abort", stop);
    pendingFrames.delete(cancellationId);
    void reader.cancel().catch(() => {});
  }
}

class FixtureChannel<T> {
  onmessage: (message: T) => void = () => {};
}

mock.module("@tauri-apps/api/core", () => ({ ...tauriCore, Channel: FixtureChannel, invoke: invokeFixture }));
mock.module("@tauri-apps/api/event", () => ({ ...tauriEvent, listen: listenFixture }));
mock.module("@tauri-apps/api/webview", () => ({
  ...tauriWebview,
  getCurrentWebview: () => ({ listen: listenFixture }),
}));
