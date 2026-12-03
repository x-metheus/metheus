import { serviceFetch } from "./serviceFetch.ts";

export const protocolVersion = 1;
export const protocolVersionHeader = "x-metheus-protocol-version";
export const protocolMismatchCode = "protocol_version_mismatch";

export class ProtocolMismatch extends Error {
  constructor(readonly baseUrl: string, readonly daemonVersion: number) {
    super("Metheus and the Agent Daemon use different protocol versions.");
  }
}

let mismatch: ProtocolMismatch | undefined;
const listeners = new Set<() => void>();

export function protocolMismatch(): ProtocolMismatch | undefined {
  return mismatch;
}

export function subscribeProtocolMismatch(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function reportProtocolMismatch(baseUrl: string, daemonVersion: number): ProtocolMismatch {
  if (mismatch?.baseUrl === baseUrl && mismatch.daemonVersion === daemonVersion) return mismatch;
  mismatch = new ProtocolMismatch(baseUrl, daemonVersion);
  for (const listener of listeners) listener();
  return mismatch;
}

export function clearProtocolMismatch(checked: ProtocolMismatch): void {
  if (mismatch !== checked) return;
  mismatch = undefined;
  for (const listener of listeners) listener();
}

export function nativeProtocolMismatch(error: unknown, baseUrl?: string): ProtocolMismatch | undefined {
  if (typeof error !== "object" || !error || !("code" in error) || error.code !== protocolMismatchCode
    || !("baseUrl" in error) || typeof error.baseUrl !== "string" || (baseUrl !== undefined && error.baseUrl !== baseUrl)
    || !("protocolVersion" in error) || !isProtocolVersion(error.protocolVersion)) return;
  return reportProtocolMismatch(error.baseUrl, error.protocolVersion);
}

export function isProtocolVersion(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

export async function probeDaemonProtocol(baseUrl: string, signal?: AbortSignal): Promise<true> {
  const timeout = AbortSignal.timeout(5000);
  const probeSignal = signal ? AbortSignal.any([signal, timeout]) : timeout;
  const response = await serviceFetch(`${baseUrl}/health`, {
    signal: probeSignal, cache: "no-store", credentials: "omit", redirect: "error",
  });
  if (!response.ok) throw new Error("Could not check the Agent Daemon protocol version.");
  const health: { protocolVersion?: unknown } = await response.json();
  const version = health.protocolVersion === undefined ? 0 : health.protocolVersion;
  if (!isProtocolVersion(version)) throw new Error("The Agent Daemon reported an invalid protocol version.");
  probeSignal.throwIfAborted();
  if (version !== protocolVersion) throw reportProtocolMismatch(baseUrl, version);
  return true;
}
