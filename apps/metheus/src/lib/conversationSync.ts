import { DaemonError, type DeviceNotification, type MessageHistoryFrame } from "./agentDaemon.ts";
import { ProtocolMismatch } from "./daemonProtocol.ts";

type MessageDelivery = Extract<MessageHistoryFrame, { event: "message" }> & {
  phase: "replay" | "live";
};

type FollowMessageHistory = (
  cursor: string,
  signal: AbortSignal,
  received: (frame: MessageHistoryFrame) => void,
) => Promise<void>;

/** Follow the daemon's Message History for the lifetime of a paired connection. */
export async function syncConversations(
  follow: FollowMessageHistory,
  signal: AbortSignal,
  { receive, notify, reconnectDelayMs = 1000 }: {
    receive: (delivery: MessageDelivery) => void;
    notify?: (notification: DeviceNotification) => void;
    reconnectDelayMs?: number;
  },
): Promise<void> {
  let cursor = "0";
  let lastNotification = 0n;
  while (!signal.aborted) {
    let phase: MessageDelivery["phase"] = "replay";
    try {
      await follow(cursor, signal, frame => {
        if (signal.aborted) return;
        if (frame.event === "caught_up") {
          phase = "live";
        } else if (frame.event === "device_notification") {
          const { sequence } = frame.data;
          if (!/^\d+$/.test(sequence) || BigInt(sequence) <= lastNotification) return;
          lastNotification = BigInt(sequence);
          if (phase === "live") notify?.(frame.data);
        } else if (BigInt(frame.id) > BigInt(cursor)) {
          receive({ ...frame, phase });
          cursor = frame.id;
        }
      });
    } catch (error) {
      if (error instanceof ProtocolMismatch || (error instanceof DaemonError && error.status === 401)) return;
    }
    if (signal.aborted) return;
    const { promise, resolve } = Promise.withResolvers<void>();
    const timer = setTimeout(resolve, reconnectDelayMs);
    const cancel = () => { clearTimeout(timer); resolve(); };
    signal.addEventListener("abort", cancel, { once: true });
    await promise;
    signal.removeEventListener("abort", cancel);
  }
}
