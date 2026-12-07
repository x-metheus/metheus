import { clearProtocolMismatch, nativeProtocolMismatch, probeDaemonProtocol, protocolMismatch, ProtocolMismatch, reportProtocolMismatch } from "./daemonProtocol.ts";
import type { ProblemBody } from "./generated/problems.ts";
import { desktopTimelineCache } from "./indexedTimelineCache.ts";
import { getShell, type PairingRequest } from "./shell.ts";
import { decodeProblem, decodeShellProblem, type ProblemNotice } from "./problems.ts";
import { serviceFetch } from "./serviceFetch.ts";

interface ConnectionState {
  paired: boolean;
  pending: boolean;
  serviceUrl: string;
  message?: string;
  problem?: ProblemNotice;
}

let state: ConnectionState | undefined;
const listeners = new Set<() => void>();
export function connectionState(): ConnectionState {
  if (state) return state;
  const service = getShell().service;
  const startupStatus = service.status();
  const message = !startupStatus.error && startupStatus.revoked ? "This app's pairing was revoked. Pair again with a new code from the Service Host." : undefined;
  return state = {
    paired: Boolean(service.deviceToken()),
    pending: false,
    serviceUrl: service.baseUrl(),
    ...(message === undefined ? {} : { message }),
    ...(startupStatus.error ? { problem: startupStatus.error } : {}),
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
  onProblem?: (problem: ProblemBody) => void,
): Promise<void> {
  const current = connectionState();
  if (current.pending) return;
  publish(current.paired ? { paired: true, pending: true, serviceUrl: current.serviceUrl } : { paired: false, pending: true, serviceUrl });
  try {
    const startupError = getShell().service.status().error;
    if (startupError) throw startupError;
    let address: URL;
    try { address = new URL(serviceUrl.trim()); } catch { throw new Error("Enter a valid HTTP or HTTPS Service address."); }
    if (!/^https?:$/.test(address.protocol) || address.username || address.password || address.pathname !== "/" || address.search || address.hash) {
      throw new Error("Enter an HTTP or HTTPS Service address without a path or credentials.");
    }
    if (current.paired && current.serviceUrl !== address.origin) await removeDaemonCache(current.serviceUrl);
    if (address.protocol === "http:") {
      await getShell().agentDaemon.pair(address.origin, code.trim(), localInstanceId);
      publish({ ...current, pending: false });
      return;
    }
    const service = getShell().service;
    if (service.pair) {
      await service.pair(address.origin, code.trim());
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
      body: JSON.stringify({ code: code.trim() }),
    }).catch((error: unknown) => {
      if (error instanceof Error && error.name === "TlsCertificateError") throw error;
      throw new Error("Could not reach the Service. Check the address and connection.");
    });
    if (response.status === 401) throw new Error("This pairing code is invalid or has expired. Ask the Service Host for a new code.");
    const body: { token?: unknown } = await response.json();
    if (!response.ok || typeof body.token !== "string" || body.token.length === 0) {
      throw decodeProblem(body) ?? new Error("The Service could not pair this device. Ask the Service Host for a new code.");
    }
    await service.store(address.origin, body.token).catch((error: unknown) => {
      if (decodeShellProblem(error)) throw error;
      const reason = error instanceof Error ? ` ${error.message}` : typeof error === "string" ? ` ${error}` : "";
      throw new Error(`The code was used, but this device could not store its token.${reason} Ask the Service Host for a new code.`);
    });
    publish({ paired: true, pending: false, serviceUrl: address.origin });
  } catch (error) {
    const nativeMismatch = nativeProtocolMismatch(error, undefined, false);
    const mismatch = nativeMismatch ?? (error instanceof ProtocolMismatch ? error : undefined);
    const active = connectionState();
    const result = { paired: active.paired, pending: false, serviceUrl: active.paired ? active.serviceUrl : serviceUrl };
    if (mismatch && (active.paired ? mismatch.baseUrl === active.serviceUrl : nativeMismatch !== undefined)) {
      reportProtocolMismatch(mismatch.baseUrl, mismatch.daemonVersion);
      publish({ ...result, serviceUrl: mismatch.baseUrl });
      return;
    }
    const coded = decodeProblem(error);
    if (coded && onProblem && !decodeShellProblem(error)) {
      onProblem(coded);
      publish(result);
      return;
    }
    const problem = coded ?? (nativeMismatch ? { fallback: "pairingProtocolMismatch" as const } : undefined);
    if (problem) {
      publish({ ...result, problem });
      return;
    }
    const message = mismatch?.message ?? (error instanceof Error ? error.message : typeof error === "string" ? error : "Pairing failed.");
    publish({ ...result, message });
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
  publish({ paired: false, pending: true, serviceUrl, message: "This app's pairing was revoked. Pair again with a new code from the Service Host." });
  void removeDaemonCache(serviceUrl).then(() => getShell().service.clear()).then(
    () => publish({ ...connectionState(), pending: false }),
    error => {
      const problem = decodeShellProblem(error);
      const { serviceUrl } = connectionState();
      publish({ paired: false, pending: false, serviceUrl, ...(problem ? { problem } : {
        message: "This app's pairing was revoked, but its stored token could not be cleared. Close the app and clear its connection before pairing again.",
      }) });
    },
  );
}
