import { connectionChanged, daemonBootstrap, DaemonError, desktopProtocolVersion, withDaemonCancellation } from "./daemonIpc.ts";
import { commands, type ConnectionGeneration, type ConnectionScope } from "./generated/bindings.ts";
import { problemFromError } from "./problems.ts";

export const protocolMismatchCode = "protocol_version_mismatch";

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

export function isProtocolVersion(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

export async function probeDaemonProtocol(baseUrl: string, {
  signal, trackMismatch = true, pairedScope, connectionGeneration,
}: { signal?: AbortSignal | undefined; trackMismatch?: boolean; pairedScope?: ConnectionScope; connectionGeneration?: ConnectionGeneration } = {}): Promise<true> {
  signal?.throwIfAborted();
  const snapshot = await daemonBootstrap();
  const { protocol } = snapshot;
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
    checkGeneration(await daemonBootstrap());
    const mismatch = nativeProtocolMismatch(cause, baseUrl, trackMismatch, protocol.version, scope.connectionGeneration);
    if (mismatch) throw mismatch;
    const problem = problemFromError(cause);
    if (problem.code === "shell_daemon_response_invalid" && problem.field === "baseUrl") {
      throw new DaemonError(undefined, { code: "desktop_not_agent_daemon" }, { cause });
    }
    throw new DaemonError(undefined, problem, { cause });
  }
  checkGeneration(await daemonBootstrap());
  return true;
}
