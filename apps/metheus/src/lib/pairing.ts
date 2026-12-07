import { nativeProtocolMismatch, ProtocolMismatch, reportProtocolMismatch } from "./daemonProtocol.ts";
import { resultOf } from "./daemonIpc.ts";
import { commands, events, type BootstrapState, type ConnectionScope, type PairingRequest } from "./generated/bindings.ts";
import { desktopTimelineCache } from "./indexedTimelineCache.ts";
import { subscribeNativeEvent } from "./nativeEvents.ts";
import type { DisplayProblem } from "./i18n/problems/types.ts";
import { decodeShellProblem, problemFromError, ProblemError, shellNotice } from "./problems.ts";

interface ConnectionState {
  paired: boolean;
  pending: boolean;
  serviceUrl: string;
  problem?: DisplayProblem;
}

const revokedProblem = { code: "device_pairing_required" } as const;

let state: ConnectionState | undefined;
let startupProblem: BootstrapState["problem"];
const listeners = new Set<() => void>();

export function initializeConnection(bootstrap: BootstrapState): void {
  const { paired, baseUrl, revokedOrigin, localDaemon, problem } = bootstrap;
  startupProblem = problem;
  publish({
    paired,
    pending: false,
    serviceUrl: baseUrl ?? revokedOrigin ?? localDaemon.baseUrl,
    ...(problem ? { problem: problemFromError(problem) } : {}),
  });
}

export function connectionState(): ConnectionState {
  if (!state) throw new Error("Desktop connection bootstrap has not completed.");
  return state;
}

export function subscribePairingRequests(receive: (request: PairingRequest) => void, onError: (error: unknown) => void): () => void {
  const take = () => {
    void resultOf(commands.takePairingRequest()).then(request => {
      if (request) receive(request);
    }, onError);
  };
  // Subscribe first so links arriving during startup are either queued or signalled.
  return subscribeNativeEvent(events.pairingRequestAvailable, take, onError, take);
}
export function subscribeConnection(listener: () => void): () => void {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}
function publish(next: ConnectionState): void {
  state = next;
  for (const listener of listeners) listener();
}

function removeDaemonCache(serviceUrl: string): Promise<void> {
  return desktopTimelineCache.remove(serviceUrl).catch(error => {
    console.warn("Could not remove cached Conversations for the daemon.", error);
  });
}

export async function pairService(
  { serviceUrl, code, localInstanceId }: PairingRequest,
  onProblem?: (problem: DisplayProblem) => void,
): Promise<void> {
  const current = connectionState();
  if (current.pending) return;
  publish(current.paired ? { paired: true, pending: true, serviceUrl: current.serviceUrl } : { paired: false, pending: true, serviceUrl });
  try {
    if (startupProblem && startupProblem.code !== "device_pairing_required") throw startupProblem;
    const address = URL.parse(serviceUrl.trim());
    if (!address || !/^https?:$/.test(address.protocol) || address.username || address.password || address.pathname !== "/"
      || address.href !== `${address.origin}/`) {
      throw new ProblemError({ code: "shell_daemon_address_invalid", field: "baseUrl" });
    }
    const pairingCode = code.trim();
    if (!pairingCode || new TextEncoder().encode(pairingCode).length > 256 || /\p{Cc}/u.test(pairingCode)) {
      throw new ProblemError({ code: "shell_pairing_code_invalid", field: "code" });
    }
    if (current.paired && current.serviceUrl !== address.origin) await removeDaemonCache(current.serviceUrl);
    if (address.protocol === "http:") {
      await resultOf(commands.pairLocalConnection(address.origin, pairingCode, localInstanceId ?? null));
      publish({ ...current, pending: false });
      return;
    }
    try {
      await resultOf(commands.pairRemoteConnection(address.origin, pairingCode));
    } catch (cause) {
      const problem = decodeShellProblem(cause);
      if (problem?.code === "shell_daemon_response_invalid" && problem.field === "baseUrl") {
        throw new ProblemError({ code: "desktop_not_agent_daemon", field: "baseUrl" });
      }
      throw cause;
    }
    publish({ ...current, pending: false });
  } catch (error) {
    const nativeMismatch = nativeProtocolMismatch(error, undefined, false);
    const mismatch = nativeMismatch ?? (error instanceof ProtocolMismatch ? error : undefined);
    const active = connectionState();
    const result = { paired: active.paired, pending: false, serviceUrl: active.paired ? active.serviceUrl : serviceUrl };
    if (mismatch && (!active.paired || mismatch.baseUrl === active.serviceUrl)) {
      reportProtocolMismatch(mismatch.baseUrl, mismatch.daemonVersion);
      publish({ ...result, serviceUrl: mismatch.baseUrl });
      return;
    }
    const problem: DisplayProblem = mismatch ? { code: "desktop_pairing_protocol_mismatch" } : problemFromError(error);
    if (onProblem && !problem.code.startsWith("shell_")) {
      onProblem(problem);
      publish(result);
    } else {
      publish({ ...result, problem });
    }
  }
}

export async function disconnectService(): Promise<void> {
  const current = connectionState();
  const disconnecting = { ...current, pending: true };
  publish(disconnecting);
  try {
    // The native clear command restarts the app. Finish the cache removal first.
    await removeDaemonCache(current.serviceUrl);
    if (connectionState() !== disconnecting) return;
    await resultOf(commands.clearConnection(false, null));
    publish({ paired: false, pending: false, serviceUrl: current.serviceUrl });
  } catch (error) {
    if (connectionState() === disconnecting) publish(current);
    throw error;
  }
}

export function deviceRevoked(scope?: ConnectionScope): void {
  if (!state?.paired) return;
  const { serviceUrl } = state;
  if (scope && serviceUrl !== scope.expectedOrigin) return;
  publish({ paired: false, pending: true, serviceUrl, problem: revokedProblem });
  void removeDaemonCache(serviceUrl).then(() => resultOf(commands.clearConnection(true, scope ?? null))).then(
    () => publish({ ...connectionState(), pending: false }),
    error => {
      const problem = shellNotice(error, { code: "shell_saved_connection_invalid" });
      const { serviceUrl } = connectionState();
      publish({ paired: false, pending: false, serviceUrl, problem });
    },
  );
}
