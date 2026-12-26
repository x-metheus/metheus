import { clearPreviousProtocolObservations, nativeProtocolMismatch, ProtocolMismatch, reportHealthProtocolMismatch, reportRequestProtocolMismatch } from "./daemonProtocol.ts";
import {
  connectionChanged, daemonBootstrap, desktopProtocolVersion, normalizeNotAgentDaemon, resultOf,
  setDesktopProtocol, setWatchedConnection,
} from "./daemonIpc.ts";
import { commands, events, type BootstrapState, type ConnectionLoadAction, type ConnectionScope, type PairingDecision, type PairingRequest, type PendingPairingInfo } from "./generated/bindings.ts";
import { removeCardDrafts } from "./botCardDrafts.ts";
import { desktopTimelineCache } from "./indexedTimelineCache.ts";
import { subscribeNativeEvent } from "./nativeEvents.ts";
import type { DisplayProblem } from "./i18n/problems/types.ts";
import { problemFromError, ProblemError, shellNotice } from "./problems.ts";

interface ConnectionState {
  paired: boolean;
  pending: boolean;
  serviceUrl: string;
  connectionGeneration: BootstrapState["connectionGeneration"];
  localDaemon: BootstrapState["localDaemon"];
  cacheReset?: Promise<void>;
  problem?: DisplayProblem;
}

let state: ConnectionState | undefined;
let startupProblem: BootstrapState["problem"];
const connectionWatchers = new Set<() => void>();
const listeners = new Set<() => void>();

function publishSnapshot(bootstrap: BootstrapState, cacheReset?: Promise<void>, previousAddress?: string): void {
  const { paired, baseUrl, revokedOrigin, localDaemon, problem, connectionGeneration, protocol } = bootstrap;
  setDesktopProtocol(protocol);
  startupProblem = connectionGeneration === "0" ? problem : null;
  publish({
    paired, pending: false, connectionGeneration, localDaemon,
    serviceUrl: baseUrl ?? revokedOrigin ?? previousAddress ?? localDaemon.baseUrl,
    ...(cacheReset && { cacheReset }),
    ...(problem && { problem: problemFromError(problem) }),
  });
}

export function initializeConnection(bootstrap: BootstrapState, cacheReset?: Promise<void>): void {
  removeCardDrafts(origin => origin !== bootstrap.baseUrl, bootstrap.connectionGeneration);
  publishSnapshot(bootstrap, cacheReset);
}

function applyConnectionSnapshot(bootstrap: BootstrapState): void {
  const previous = connectionState();
  if (bootstrap.connectionGeneration === previous.connectionGeneration) {
    // A successful login-startup retry clears only the problem on the existing connection.
    if (previous.problem?.code === "shell_local_login_autostart_failed" && bootstrap.problem === null) {
      const next = { ...previous };
      delete next.problem;
      if (startupProblem?.code === "shell_local_login_autostart_failed") startupProblem = null;
      publish(next);
    }
    return;
  }
  if (BigInt(bootstrap.connectionGeneration) < BigInt(previous.connectionGeneration)) return;
  removeCardDrafts(() => true);
  const cacheReset = previous.paired
    ? (previous.cacheReset ?? Promise.resolve()).then(() => desktopTimelineCache.remove(previous.serviceUrl)).catch(error => {
      console.warn("Could not remove cached Conversations for the daemon.", error);
    }) : previous.cacheReset;
  publishSnapshot(bootstrap, cacheReset, previous.paired ? previous.serviceUrl : undefined);
  clearPreviousProtocolObservations(bootstrap.connectionGeneration);
}

function syncWatchedConnection(): void {
  setWatchedConnection(connectionWatchers.size > 0 && state ? {
    paired: state.paired,
    local: state.localDaemon.paired,
    baseUrl: state.paired ? state.serviceUrl : null,
    connectionGeneration: state.connectionGeneration,
    protocolVersion: desktopProtocolVersion(),
  } : undefined);
}

export function watchConnection(onError: (error: unknown) => void): () => void {
  let active = true;
  const stop = subscribeNativeEvent(events.connectionChanged, applyConnectionSnapshot, onError, () => {
    // Cache only after both registration and reconciliation succeed. Otherwise
    // requests must keep checking the native connection generation directly.
    void daemonBootstrap().then(snapshot => {
      if (!active) return;
      connectionWatchers.add(stop);
      applyConnectionSnapshot(snapshot);
      syncWatchedConnection();
    }, error => { if (active) onError(error); });
  });
  return () => {
    if (!active) return;
    active = false;
    connectionWatchers.delete(stop);
    syncWatchedConnection();
    stop();
  };
}

export function connectionState(): ConnectionState {
  if (!state) throw new Error("Desktop connection bootstrap has not completed.");
  return state;
}

export function isCurrentConnection(scope: ConnectionScope): boolean {
  return state?.paired === true && state.serviceUrl === scope.expectedOrigin &&
    state.connectionGeneration === scope.connectionGeneration;
}

export function subscribePairingRequests(
  receive: (request: PendingPairingInfo) => void,
  onError: (error: unknown) => void,
  onChecked?: () => void,
): () => void {
  let active = true;
  let latest = 0;
  let seen: string | undefined;
  const refresh = () => {
    const sequence = ++latest;
    void resultOf(commands.pendingPairingRequest()).then(request => {
      if (!active || sequence !== latest) return;
      if (request && request.id !== seen) {
        seen = request.id;
        receive(request);
      }
      onChecked?.();
    }, error => { if (active && sequence === latest) onError(error); });
  };
  const stop = subscribeNativeEvent(events.pairingRequestAvailable, refresh, onError, refresh);
  return () => { active = false; stop(); };
}

export function subscribeConnection(listener: () => void): () => void {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

function publish(next: ConnectionState): void {
  state = next;
  syncWatchedConnection();
  for (const listener of listeners) listener();
}

function finishPending(attempt: ConnectionState, result: ConnectionState): void {
  const latest = connectionState();
  // A revocation error can update the same generation while the action is pending.
  if (latest.pending && latest.connectionGeneration === attempt.connectionGeneration) {
    publish(latest === attempt ? result : { ...latest, pending: false });
  }
}

async function pair(
  serviceUrl: string,
  exchange: (current: ConnectionState) => Promise<BootstrapState | null>,
  onProblem?: (problem: DisplayProblem) => void,
): Promise<void> {
  const current = connectionState();
  if (current.pending) return;
  const attempt = { ...current, pending: true, serviceUrl: current.paired ? current.serviceUrl : serviceUrl };
  delete attempt.problem;
  const result = { ...attempt, pending: false };
  publish(attempt);
  try {
    if (startupProblem && startupProblem.code !== "device_pairing_required") throw startupProblem;
    const snapshot = await exchange(current);
    if (snapshot) applyConnectionSnapshot(snapshot);
  } catch (error) {
    if (connectionState() !== attempt) return;
    const healthMismatch = nativeProtocolMismatch(error, undefined, false);
    const mismatch = healthMismatch ?? (error instanceof ProtocolMismatch ? error : undefined);
    if (mismatch && (!current.paired || mismatch.baseUrl === current.serviceUrl)) {
      const reportMismatch = mismatch.reason === "daemon-too-old" ? reportHealthProtocolMismatch : reportRequestProtocolMismatch;
      reportMismatch(mismatch.baseUrl, mismatch.daemonVersion, mismatch.appVersion, current.connectionGeneration);
      result.serviceUrl = mismatch.baseUrl;
      return;
    }
    const failure = problemFromError(error);
    if (failure.code === "desktop_connection_changed") return;
    const problem: DisplayProblem = mismatch ? { code: "desktop_pairing_protocol_mismatch" }
      : normalizeNotAgentDaemon(error, "baseUrl") ?? failure;
    if (onProblem && (!problem.code.startsWith("shell_") || problem.field !== undefined)) onProblem(problem);
    else result.problem = problem;
  } finally {
    finishPending(attempt, result);
  }
}

export async function pairService(
  { serviceUrl, code, localInstanceId }: PairingRequest,
  onProblem?: (problem: DisplayProblem) => void,
  expectedGeneration = connectionState().connectionGeneration,
  remote = false,
): Promise<void> {
  if (connectionState().connectionGeneration !== expectedGeneration) return;
  await pair(serviceUrl, async ({ connectionGeneration }) => {
    const address = URL.parse(serviceUrl.trim());
    const protocol = address?.protocol;
    // Native pairing applies the same private IP policy as the Agent Daemon.
    if (!address || (protocol !== "https:" && protocol !== "http:")
      || address.username || address.password || address.pathname !== "/" || address.href !== `${address.origin}/`) {
      throw new ProblemError({ code: "shell_daemon_address_invalid", field: "baseUrl" });
    }
    const pairingCode = code.trim();
    if (!pairingCode || new TextEncoder().encode(pairingCode).length > 256 || /\p{Cc}/u.test(pairingCode)) {
      throw new ProblemError({ code: "shell_pairing_code_invalid", field: "code" });
    }
    return resultOf(!remote && localInstanceId != null
      ? commands.pairLocalConnection(address.origin, pairingCode, localInstanceId, connectionGeneration)
      : commands.pairRemoteConnection(address.origin, pairingCode, connectionGeneration));
  }, onProblem);
}

export function pairRemoteService(request: PairingRequest, connectionGeneration: BootstrapState["connectionGeneration"]) {
  return pairService(request, undefined, connectionGeneration, true);
}

export async function resolvePairingLink(request: PendingPairingInfo, decision: PairingDecision): Promise<void> {
  if (request.connectionGeneration !== connectionState().connectionGeneration) return;
  if (decision === "cancel") {
    await resultOf(commands.resolvePairingRequest(request.id, decision));
    return;
  }
  await pair(request.serviceUrl, () => resultOf(commands.resolvePairingRequest(request.id, decision)));
}

export async function retryConnectionLoad(action: ConnectionLoadAction): Promise<void> {
  applyConnectionSnapshot(await resultOf(commands.retryConnectionLoad(action)));
}

export async function retryDisableLocalLoginStartup(): Promise<void> {
  applyConnectionSnapshot(await resultOf(commands.retryDisableLocalLoginStartup()));
}

export async function disconnectService(scope: ConnectionScope): Promise<void> {
  const current = connectionState();
  if (!isCurrentConnection(scope) || current.pending) throw connectionChanged();
  const disconnecting = { ...current, pending: true };
  publish(disconnecting);
  try {
    applyConnectionSnapshot(await resultOf(commands.clearConnection("disconnect", scope)));
  } finally {
    finishPending(disconnecting, current);
  }
}

let revoking: ConnectionScope | undefined;

export function deviceRevoked(scope: ConnectionScope): void {
  if (!isCurrentConnection(scope) || revoking?.connectionGeneration === scope.connectionGeneration) return;
  revoking = scope;
  void resultOf(commands.clearConnection("revoked", scope)).then(
    applyConnectionSnapshot,
    error => {
      if (isCurrentConnection(scope)) {
        publish({ ...connectionState(), problem: shellNotice(error, { code: "shell_saved_connection_invalid" }) });
      }
    },
  ).finally(() => { if (revoking === scope) revoking = undefined; });
}
