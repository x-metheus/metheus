import {
  connectionChanged, daemonBootstrap, DaemonError, desktopProtocolVersion, normalizeNotAgentDaemon,
  withDaemonCancellation,
} from "./daemonIpc.ts";
import { commands, type ConnectionGeneration, type ConnectionScope } from "./generated/bindings.ts";
import { activeConnectionSnapshot } from "./pairing.ts";
import { problemFromError } from "./problems.ts";

const protocolMismatchCode = "protocol_version_mismatch";

export class ProtocolMismatch extends Error {
  constructor(readonly baseUrl: string, readonly daemonVersion: number, readonly appVersion = desktopProtocolVersion(),
    readonly connectionGeneration: ConnectionGeneration = "0") {
    super("Metheus and the Agent Daemon use different protocol versions.");
  }
}

const mismatches = new Map<string, ProtocolMismatch>();
const listeners = new Set<() => void>();

const mismatchKey = (baseUrl: string, generation: ConnectionGeneration) => JSON.stringify([baseUrl, generation]);

export function protocolMismatch(baseUrl: string, generation?: ConnectionGeneration): ProtocolMismatch | undefined {
  if (generation !== undefined) return mismatches.get(mismatchKey(baseUrl, generation));
  return [...mismatches.values()].findLast(mismatch => mismatch.baseUrl === baseUrl);
}

export function subscribeProtocolMismatch(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function reportProtocolMismatch(baseUrl: string, daemonVersion: number, appVersion = desktopProtocolVersion(), generation: ConnectionGeneration = "0"): ProtocolMismatch {
  const key = mismatchKey(baseUrl, generation);
  const previous = mismatches.get(key);
  if (previous?.daemonVersion === daemonVersion && previous.appVersion === appVersion) return previous;
  const mismatch = new ProtocolMismatch(baseUrl, daemonVersion, appVersion, generation);
  mismatches.set(key, mismatch);
  for (const listener of listeners) listener();
  return mismatch;
}

export function clearProtocolMismatch(checked: ProtocolMismatch): void {
  const key = mismatchKey(checked.baseUrl, checked.connectionGeneration);
  if (mismatches.get(key) !== checked) return;
  mismatches.delete(key);
  for (const listener of listeners) listener();
}

export function clearPreviousProtocolMismatches(generation: ConnectionGeneration): void {
  for (const mismatch of mismatches.values()) {
    if (mismatch.connectionGeneration !== generation) clearProtocolMismatch(mismatch);
  }
}

export function nativeProtocolMismatch(error: unknown, baseUrl?: string, trackMismatch = true, appVersion?: number, generation?: ConnectionGeneration): ProtocolMismatch | undefined {
  if (typeof error !== "object" || !error || !("code" in error) || error.code !== protocolMismatchCode
    || !("baseUrl" in error) || typeof error.baseUrl !== "string" || (baseUrl !== undefined && error.baseUrl !== baseUrl)
    || !("protocolVersion" in error) || !isProtocolVersion(error.protocolVersion)) return;
  return trackMismatch ? reportProtocolMismatch(error.baseUrl, error.protocolVersion, appVersion, generation)
    : new ProtocolMismatch(error.baseUrl, error.protocolVersion, appVersion, generation);
}

function isProtocolVersion(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

async function currentConnectionSnapshot() {
  const active = activeConnectionSnapshot();
  if (active) return active;
  const snapshot = await daemonBootstrap();
  return {
    paired: snapshot.paired,
    baseUrl: snapshot.baseUrl,
    connectionGeneration: snapshot.connectionGeneration,
    protocolVersion: snapshot.protocol.version,
  };
}

export async function probeDaemonProtocol(baseUrl: string, {
  signal, trackMismatch = true, pairedScope, connectionGeneration,
}: { signal?: AbortSignal | undefined; trackMismatch?: boolean; pairedScope?: ConnectionScope; connectionGeneration?: ConnectionGeneration } = {}): Promise<true> {
  signal?.throwIfAborted();
  const snapshot = await currentConnectionSnapshot();
  const scope = pairedScope ?? { expectedOrigin: baseUrl, connectionGeneration: connectionGeneration ?? snapshot.connectionGeneration };
  const checkGeneration = (current: typeof snapshot) => {
    signal?.throwIfAborted();
    if (current.connectionGeneration !== scope.connectionGeneration ||
      (pairedScope && (!current.paired || current.baseUrl !== scope.expectedOrigin))) throw connectionChanged();
  };
  checkGeneration(snapshot);
  try {
    const generation = await withDaemonCancellation(scope, signal, cancellationId => commands.probeDaemonProtocol(scope, cancellationId));
    if (generation !== scope.connectionGeneration) throw connectionChanged();
  } catch (cause) {
    signal?.throwIfAborted();
    checkGeneration(await currentConnectionSnapshot());
    const mismatch = nativeProtocolMismatch(cause, baseUrl, trackMismatch, snapshot.protocolVersion, scope.connectionGeneration);
    if (mismatch) throw mismatch;
    const problem = normalizeNotAgentDaemon(cause) ?? problemFromError(cause);
    throw new DaemonError(undefined, problem, { cause });
  }
  checkGeneration(await currentConnectionSnapshot());
  return true;
}
