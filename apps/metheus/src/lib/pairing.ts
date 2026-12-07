import { nativeProtocolMismatch, ProtocolMismatch, reportProtocolMismatch } from "./daemonProtocol.ts";
import type { ConnectionScope } from "./generated/bindings.ts";
import { desktopTimelineCache } from "./indexedTimelineCache.ts";
import { getShell, type PairingRequest } from "./shell.ts";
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
const listeners = new Set<() => void>();
export function connectionState(): ConnectionState {
  if (state) return state;
  const service = getShell().service;
  const startupStatus = service.status();
  const problem = startupStatus.error ?? (startupStatus.revoked ? revokedProblem : undefined);
  return state = {
    paired: service.paired(),
    pending: false,
    serviceUrl: service.baseUrl(),
    ...(problem ? { problem } : {}),
  };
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
    const startupError = getShell().service.status().error;
    if (startupError) throw startupError;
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
      await getShell().agentDaemon.pair(address.origin, pairingCode, localInstanceId);
      publish({ ...current, pending: false });
      return;
    }
    try {
      await getShell().service.pair(address.origin, pairingCode);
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
    await getShell().service.clear(false);
    publish({ paired: false, pending: false, serviceUrl: current.serviceUrl });
  } catch (error) {
    if (connectionState() === disconnecting) publish(current);
    throw error;
  }
}

export function deviceRevoked(scope?: ConnectionScope): void {
  if (!connectionState().paired) return;
  const serviceUrl = getShell().service.baseUrl();
  if (scope && serviceUrl !== scope.expectedOrigin) return;
  publish({ paired: false, pending: true, serviceUrl, problem: revokedProblem });
  void removeDaemonCache(serviceUrl).then(() => getShell().service.clear(true, scope)).then(
    () => publish({ ...connectionState(), pending: false }),
    error => {
      const problem = shellNotice(error, { code: "shell_saved_connection_invalid" });
      const { serviceUrl } = connectionState();
      publish({ paired: false, pending: false, serviceUrl, problem });
    },
  );
}
