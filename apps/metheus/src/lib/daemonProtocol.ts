import { serviceFetch } from "./serviceFetch.ts";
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
    if (!response.ok) throw new Error("Could not check the Agent Daemon protocol version.");
    const health: { service?: unknown; protocolVersion?: unknown } = await response.json();
    if (health?.service !== "metheus-agent-daemon") throw new Error("This address did not respond as an Agent Daemon.");
    const version = health.protocolVersion === undefined ? 0 : health.protocolVersion;
    if (!isProtocolVersion(version)) throw new Error("The Agent Daemon reported an invalid protocol version.");
    if (controller.signal.aborted) throw new DOMException("Protocol check cancelled.", "AbortError");
    if (version !== getShell().protocol.version) {
      throw trackMismatch ? reportProtocolMismatch(baseUrl, version) : new ProtocolMismatch(baseUrl, version);
    }
    return true;
  } finally {
    clearTimeout(timer);
    signal?.removeEventListener("abort", abort);
  }
}
