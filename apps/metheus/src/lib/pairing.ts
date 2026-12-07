import { clearProtocolMismatch, nativeProtocolMismatch, probeDaemonProtocol, protocolMismatch, ProtocolMismatch, reportProtocolMismatch } from "./daemonProtocol.ts";
import { desktopTimelineCache } from "./indexedTimelineCache.ts";
import { getShell, type PairingRequest } from "./shell.ts";
import type { DisplayProblem } from "./i18n/problems/types.ts";
import { decodeProblem, decodeShellProblem, problemFromError, ProblemError, shellNotice } from "./problems.ts";
import { invalidDaemonResponse, readDaemonJson, serviceFetch } from "./serviceFetch.ts";

interface ConnectionState {
  paired: boolean;
  pending: boolean;
  serviceUrl: string;
  problem?: DisplayProblem;
}

const revokedProblem = { code: "desktop_pairing_revoked" } as const;

let state: ConnectionState | undefined;
const listeners = new Set<() => void>();
export function connectionState(): ConnectionState {
  if (state) return state;
  const service = getShell().service;
  const startupStatus = service.status();
  const problem = startupStatus.error ?? (startupStatus.revoked ? revokedProblem : undefined);
  return state = {
    paired: Boolean(service.deviceToken()),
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
    const service = getShell().service;
    if (service.pair) {
      try {
        await service.pair(address.origin, pairingCode);
      } catch (cause) {
        if (decodeShellProblem(cause)?.code === "shell_daemon_response_invalid") {
          // The shell uses one code for invalid health and pairing responses. Check
          // health without resubmitting the one-time pairing code.
          await probeDaemonProtocol(address.origin, { trackMismatch: false });
        }
        throw cause;
      }
      publish({ ...current, pending: false });
      return;
    }
    const mismatch = protocolMismatch(address.origin);
    await probeDaemonProtocol(address.origin, { trackMismatch: false });
    if (mismatch) clearProtocolMismatch(mismatch);
    const response = await serviceFetch(`${address.origin}/api/pairing/exchange`, {
      method: "POST",
      redirect: "error",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ code: pairingCode }),
    });
    if (response.status === 401) throw new ProblemError({ code: "shell_pairing_code_rejected", field: "code" });
    const body = await readDaemonJson<{ token?: unknown } | null>(response);
    if (!response.ok) {
      const problem = decodeProblem(body);
      throw problem ? new ProblemError(problem, problem.message) : invalidDaemonResponse(response);
    }
    if (typeof body?.token !== "string" || !body.token) throw invalidDaemonResponse(response);
    try {
      await service.store(address.origin, body.token);
    } catch (cause) {
      throw new ProblemError(shellNotice(cause, { code: "shell_pairing_save_failed" }));
    }
    publish({ paired: true, pending: false, serviceUrl: address.origin });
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

export function deviceRevoked(): void {
  if (!connectionState().paired) return;
  const serviceUrl = getShell().service.baseUrl();
  publish({ paired: false, pending: true, serviceUrl, problem: revokedProblem });
  void removeDaemonCache(serviceUrl).then(() => getShell().service.clear()).then(
    () => publish({ ...connectionState(), pending: false }),
    error => {
      const problem = shellNotice(error, { code: "shell_saved_connection_invalid" });
      const { serviceUrl } = connectionState();
      publish({ paired: false, pending: false, serviceUrl, problem });
    },
  );
}
