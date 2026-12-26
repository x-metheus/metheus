import {
  assertActiveScope, connectionChanged, currentConnectionSnapshot, DaemonError, desktopProtocolVersion, normalizeNotAgentDaemon,
  withDaemonCancellation, type ActiveConnectionSnapshot,
} from "./daemonIpc.ts";
import { commands, type ConnectionGeneration, type ConnectionScope, type DaemonHealthObservation } from "./generated/bindings.ts";
import { problemFromError } from "./problems.ts";

const protocolMismatchCode = "protocol_version_mismatch";
type ProtocolMismatchReason = "daemon-too-old" | "app-too-old";

export class ProtocolMismatch extends Error {
  constructor(readonly reason: ProtocolMismatchReason, readonly baseUrl: string, readonly daemonVersion: number,
    readonly appVersion = desktopProtocolVersion(),
    readonly connectionGeneration: ConnectionGeneration = "0") {
    super("Metheus and the Agent Daemon use different protocol versions.");
  }
}

export type ProtocolBlock = { mismatch: ProtocolMismatch; local: boolean };

const mismatches = new Map<string, ProtocolMismatch>();
const listeners = new Set<() => void>();
const healthProtocols = new Map<ConnectionGeneration, Map<string, number>>();
const healthListeners = new Set<() => void>();

export function daemonHealthProtocol({ expectedOrigin, connectionGeneration }: ConnectionScope): number | undefined {
  return healthProtocols.get(connectionGeneration)?.get(expectedOrigin);
}

export function subscribeDaemonHealthProtocol(listener: () => void): () => void {
  healthListeners.add(listener);
  return () => healthListeners.delete(listener);
}

export function recordDaemonHealthProtocol({ expectedOrigin, connectionGeneration }: ConnectionScope, version: number): void {
  const protocols = healthProtocols.get(connectionGeneration) ?? new Map<string, number>();
  if (protocols.get(expectedOrigin) === version) return;
  protocols.set(expectedOrigin, version);
  healthProtocols.set(connectionGeneration, protocols);
  for (const listener of healthListeners) listener();
}

const mismatchKey = (baseUrl: string, generation: ConnectionGeneration) => JSON.stringify([baseUrl, generation]);

export function protocolMismatch(baseUrl: string, generation?: ConnectionGeneration): ProtocolMismatch | undefined {
  if (generation !== undefined) return mismatches.get(mismatchKey(baseUrl, generation));
  return [...mismatches.values()].findLast(mismatch => mismatch.baseUrl === baseUrl);
}

export function activeProtocolMismatch(baseUrl: string, generation: ConnectionGeneration, unpairedLocalUrl?: string): ProtocolMismatch | undefined {
  return protocolMismatch(baseUrl, generation) ??
    (unpairedLocalUrl === undefined ? undefined : protocolMismatch(unpairedLocalUrl, generation));
}

export function subscribeProtocolMismatch(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function mismatchReason(daemonVersion: number, appVersion = desktopProtocolVersion()): ProtocolMismatchReason {
  return daemonVersion < appVersion ? "daemon-too-old" : "app-too-old";
}

function reportProtocolMismatch(reason: ProtocolMismatchReason, baseUrl: string, daemonVersion: number,
  appVersion = desktopProtocolVersion(), generation: ConnectionGeneration = "0"): ProtocolMismatch {
  const key = mismatchKey(baseUrl, generation);
  const previous = mismatches.get(key);
  if (previous?.reason === reason && previous.daemonVersion === daemonVersion && previous.appVersion === appVersion) return previous;
  const mismatch = new ProtocolMismatch(reason, baseUrl, daemonVersion, appVersion, generation);
  mismatches.set(key, mismatch);
  for (const listener of listeners) listener();
  return mismatch;
}

export function reportRequestProtocolMismatch(baseUrl: string, daemonVersion: number, appVersion?: number, generation?: ConnectionGeneration): ProtocolMismatch {
  return reportProtocolMismatch(mismatchReason(daemonVersion, appVersion), baseUrl, daemonVersion, appVersion, generation);
}

export function reportHealthProtocolMismatch(baseUrl: string, daemonVersion: number, appVersion?: number, generation: ConnectionGeneration = "0"): ProtocolMismatch {
  recordDaemonHealthProtocol({ expectedOrigin: baseUrl, connectionGeneration: generation }, daemonVersion);
  return reportProtocolMismatch(mismatchReason(daemonVersion, appVersion), baseUrl, daemonVersion, appVersion, generation);
}

export function clearProtocolMismatch(checked: ProtocolMismatch): void {
  const key = mismatchKey(checked.baseUrl, checked.connectionGeneration);
  if (mismatches.get(key) !== checked) return;
  mismatches.delete(key);
  for (const listener of listeners) listener();
}

export function clearPreviousProtocolObservations(generation: ConnectionGeneration): void {
  let removedHealthProtocol = false;
  for (const previous of healthProtocols.keys()) {
    if (previous !== generation) removedHealthProtocol = healthProtocols.delete(previous) || removedHealthProtocol;
  }
  if (removedHealthProtocol) for (const listener of healthListeners) listener();
  for (const mismatch of mismatches.values()) {
    if (mismatch.connectionGeneration !== generation) clearProtocolMismatch(mismatch);
  }
}

export function nativeProtocolMismatch(error: unknown, baseUrl?: string, trackMismatch = true, appVersion?: number, generation?: ConnectionGeneration): ProtocolMismatch | undefined {
  if (typeof error !== "object" || !error || !("code" in error) || error.code !== protocolMismatchCode
    || !("baseUrl" in error) || typeof error.baseUrl !== "string" || (baseUrl !== undefined && error.baseUrl !== baseUrl)
    || !("protocolVersion" in error) || !isProtocolVersion(error.protocolVersion)) return;
  return trackMismatch ? reportHealthProtocolMismatch(error.baseUrl, error.protocolVersion, appVersion, generation)
    : new ProtocolMismatch(mismatchReason(error.protocolVersion, appVersion), error.baseUrl, error.protocolVersion, appVersion, generation);
}

function isProtocolVersion(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

export async function probeDaemonProtocol(baseUrl: string, {
  signal, pairedScope, connectionGeneration,
}: { signal?: AbortSignal | undefined; pairedScope?: ConnectionScope; connectionGeneration?: ConnectionGeneration } = {}): Promise<true> {
  signal?.throwIfAborted();
  const snapshot = await currentConnectionSnapshot();
  const scope = pairedScope ?? { expectedOrigin: baseUrl, connectionGeneration: connectionGeneration ?? snapshot.connectionGeneration };
  const observation = await probeDaemonHealth(scope, snapshot, signal, pairedScope ? "paired" : "connect");
  if (observation instanceof ProtocolMismatch) throw observation;
  return true;
}

/** Read the blocked daemon's /health without changing which mismatch owns the recovery screen. */
export async function refreshDaemonHealthProtocol(scope: ConnectionScope, signal: AbortSignal): Promise<number> {
  signal.throwIfAborted();
  const observation = await probeDaemonHealth(scope, await currentConnectionSnapshot(), signal, "refresh");
  return observation instanceof ProtocolMismatch ? observation.daemonVersion : observation.protocolVersion;
}

/** Verify the paired daemon's identity even when its protocol differs. */
export async function observePairedDaemonHealth(scope: ConnectionScope, signal: AbortSignal): Promise<DaemonHealthObservation> {
  await assertActiveScope(scope);
  const health = await probeDaemonHealth(scope, await currentConnectionSnapshot(), signal, "refresh");
  await assertActiveScope(scope);
  signal.throwIfAborted();
  if (health instanceof ProtocolMismatch) throw health;
  return health;
}

async function probeDaemonHealth(scope: ConnectionScope, snapshot: ActiveConnectionSnapshot, signal: AbortSignal | undefined,
  purpose: "paired" | "connect" | "refresh"): Promise<DaemonHealthObservation | ProtocolMismatch> {
  const checkScope = (current: typeof snapshot) => {
    signal?.throwIfAborted();
    if (current.connectionGeneration !== scope.connectionGeneration ||
      (purpose === "paired" && !current.paired) || (current.paired && current.baseUrl !== scope.expectedOrigin)) throw connectionChanged();
  };
  checkScope(snapshot);
  let health: DaemonHealthObservation;
  try {
    health = await withDaemonCancellation(scope, signal, cancellationId => commands.probeDaemonProtocol(scope, cancellationId));
  } catch (cause) {
    checkScope(await currentConnectionSnapshot());
    const mismatch = nativeProtocolMismatch(cause, scope.expectedOrigin, purpose !== "refresh", snapshot.protocolVersion, scope.connectionGeneration);
    if (mismatch) {
      if (purpose === "refresh") recordDaemonHealthProtocol(scope, mismatch.daemonVersion);
      return mismatch;
    }
    const problem = normalizeNotAgentDaemon(cause) ?? problemFromError(cause);
    throw new DaemonError(undefined, problem, { cause });
  }
  checkScope(await currentConnectionSnapshot());
  if (health.connectionGeneration !== scope.connectionGeneration) throw connectionChanged();
  if (purpose !== "refresh" && health.protocolVersion !== snapshot.protocolVersion) {
    return reportHealthProtocolMismatch(scope.expectedOrigin, health.protocolVersion, snapshot.protocolVersion, scope.connectionGeneration);
  }
  if (purpose === "refresh" || snapshot.paired) recordDaemonHealthProtocol(scope, health.protocolVersion);
  return health;
}
