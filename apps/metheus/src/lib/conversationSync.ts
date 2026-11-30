import { DaemonError, type MessageHistoryFrame } from "./agentDaemon.ts";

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
  receive: (delivery: MessageDelivery) => void,
  reconnectDelayMs = 1000,
): Promise<void> {
  let cursor = "0";
  while (!signal.aborted) {
    let phase: MessageDelivery["phase"] = "replay";
    try {
      await follow(cursor, signal, frame => {
        if (signal.aborted) return;
        if (frame.event === "caught_up") {
          phase = "live";
        } else if (BigInt(frame.id) > BigInt(cursor)) {
          receive({ ...frame, phase });
          cursor = frame.id;
        }
      });
    } catch (error) {
      if (error instanceof DaemonError && error.status === 401) return;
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
