import { DaemonError, waitFor } from "./daemonIpc.ts";
import { ProtocolMismatch } from "./daemonProtocol.ts";

export function isTerminalDaemonError(error: unknown): boolean {
  return error instanceof ProtocolMismatch || (error instanceof DaemonError && error.status === 401);
}

export async function followWithReconnect(
  follow: () => Promise<void>,
  signal: AbortSignal,
  { delayMs = 1000, onError, onOffline }: {
    delayMs?: number;
    onError?: (error: unknown) => "stop" | void;
    onOffline?: () => void;
  } = {},
): Promise<void> {
  while (!signal.aborted) {
    try {
      await follow();
    } catch (error) {
      if (signal.aborted || isTerminalDaemonError(error)) return;
      if (error instanceof DaemonError && error.code === "desktop_connection_changed") {
        onOffline?.();
        return;
      }
      if (onError?.(error) === "stop") return;
    }
    if (signal.aborted) return;
    onOffline?.();
    await waitFor(delayMs, signal);
  }
}
