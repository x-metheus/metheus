import { DaemonError, invalidDaemonResponse, readDaemonJson, serviceFetch } from "./serviceFetch.ts";
import { getShell } from "./shell.ts";

export const protocolMismatchCode = "protocol_version_mismatch";

export class ProtocolMismatch extends Error {
  readonly appVersion = getShell().protocol.version;

  constructor(readonly baseUrl: string, readonly daemonVersion: number) {
    super("Metheus and the Agent Daemon use different protocol versions.");
  }
}

const mismatches = new Map<string, ProtocolMismatch>();
const listeners = new Set<() => void>();

export function protocolMismatch(baseUrl: string): ProtocolMismatch | undefined {
  return mismatches.get(baseUrl);
}

export function subscribeProtocolMismatch(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function reportProtocolMismatch(baseUrl: string, daemonVersion: number): ProtocolMismatch {
  const previous = mismatches.get(baseUrl);
  if (previous?.daemonVersion === daemonVersion) return previous;
  const mismatch = new ProtocolMismatch(baseUrl, daemonVersion);
  mismatches.set(baseUrl, mismatch);
  for (const listener of listeners) listener();
  return mismatch;
}

export function clearProtocolMismatch(checked: ProtocolMismatch): void {
  if (mismatches.get(checked.baseUrl) !== checked) return;
  mismatches.delete(checked.baseUrl);
  for (const listener of listeners) listener();
}

export function nativeProtocolMismatch(error: unknown, baseUrl?: string, trackMismatch = true): ProtocolMismatch | undefined {
  if (typeof error !== "object" || !error || !("code" in error) || error.code !== protocolMismatchCode
    || !("baseUrl" in error) || typeof error.baseUrl !== "string" || (baseUrl !== undefined && error.baseUrl !== baseUrl)
    || !("protocolVersion" in error) || !isProtocolVersion(error.protocolVersion)) return;
  return trackMismatch ? reportProtocolMismatch(error.baseUrl, error.protocolVersion) : new ProtocolMismatch(error.baseUrl, error.protocolVersion);
}

export function isProtocolVersion(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

export async function probeDaemonProtocol(baseUrl: string, { signal, trackMismatch = true }: { signal?: AbortSignal | undefined; trackMismatch?: boolean } = {}): Promise<true> {
  const controller = new AbortController();
  const abort = () => controller.abort();
  if (signal?.aborted) abort();
  signal?.addEventListener("abort", abort, { once: true });
  const timer = setTimeout(abort, 5000);
  try {
    const response = await serviceFetch(`${baseUrl}/health`, {
      signal: controller.signal, cache: "no-store", credentials: "omit", redirect: "error",
    });
    if (!response.ok) throw invalidDaemonResponse(response);
    const health = await readDaemonJson<{ service?: unknown; protocolVersion?: unknown } | null>(response, controller.signal);
    controller.signal.throwIfAborted();
    if (health?.service !== "metheus-agent-daemon") {
      throw new DaemonError(response.status, { code: "desktop_not_agent_daemon" });
    }
    const version = health.protocolVersion === undefined ? 0 : health.protocolVersion;
    if (!isProtocolVersion(version)) throw invalidDaemonResponse(response);
    if (version !== getShell().protocol.version) {
      throw trackMismatch ? reportProtocolMismatch(baseUrl, version) : new ProtocolMismatch(baseUrl, version);
    }
    return true;
  } catch (cause) {
    if (controller.signal.aborted && !signal?.aborted) {
      throw new DaemonError(undefined, { code: "shell_daemon_unreachable" }, { cause });
    }
    throw cause;
  } finally {
    clearTimeout(timer);
    signal?.removeEventListener("abort", abort);
  }
}
