import { DaemonError, type DeviceNotification, type MessageHistoryFrame } from "./agentDaemon.ts";
import type { CredentialRequest } from "./credentialRequests.ts";

type MessageDelivery = Extract<MessageHistoryFrame, { event: "message" }> & {
  phase: "replay" | "live";
};

type FollowMessageHistory = (
  cursor: string,
  signal: AbortSignal,
  received: (frame: MessageHistoryFrame) => void,
) => Promise<void>;

/** Follow the daemon's Message History and live events for a paired connection. */
export async function syncConversations(
  follow: FollowMessageHistory,
  signal: AbortSignal,
  { receive, notify, credentials, reconnectDelayMs = 1000 }: {
    receive: (delivery: MessageDelivery) => void;
    notify?: (notification: DeviceNotification) => void;
    credentials?: {
      loadPending: (signal: AbortSignal) => Promise<CredentialRequest[]>;
      receive: (request: CredentialRequest) => boolean;
      attention: (pending: ReadonlyMap<string, CredentialRequest>) => void;
    };
    reconnectDelayMs?: number;
  },
): Promise<void> {
  let cursor = "0";
  let lastNotification = 0n;
  const pending = new Map<string, CredentialRequest>();
  while (!signal.aborted) {
    let phase: MessageDelivery["phase"] = "replay";
    const catchUp = new AbortController();
    const catchUpSignal = AbortSignal.any([signal, catchUp.signal]);
    const liveBots = new Set<string>();
    try {
      await follow(cursor, signal, frame => {
        if (signal.aborted) return;
        if (frame.event === "caught_up") {
          phase = "live";
          if (credentials) void credentials.loadPending(catchUpSignal).then(snapshot => {
            if (catchUpSignal.aborted) return;
            // Live events can arrive after the snapshot was read and before it was delivered.
            for (const bot of pending.keys()) {
              if (!liveBots.has(bot)) pending.delete(bot);
            }
            for (const request of snapshot) {
              if (!liveBots.has(request.bot) && credentials.receive(request)) pending.set(request.bot, request);
            }
            credentials.attention(new Map(pending));
          }, () => { /* Keep the live feed usable if catch-up fails. */ });
        } else if (frame.event === "device_notification") {
          const { sequence } = frame.data;
          if (!/^\d+$/.test(sequence) || BigInt(sequence) <= lastNotification) return;
          lastNotification = BigInt(sequence);
          if (phase === "live") notify?.(frame.data);
        } else if (frame.event === "credential_request") {
          if (phase !== "live" || !credentials) return;
          const request = frame.data;
          liveBots.add(request.bot);
          if (credentials.receive(request)) {
            if (pending.get(request.bot)?.id === request.id) return;
            pending.set(request.bot, request);
          } else {
            if (pending.get(request.bot)?.id !== request.id) return;
            pending.delete(request.bot);
          }
          credentials.attention(new Map(pending));
        } else if (BigInt(frame.id) > BigInt(cursor)) {
          receive({ ...frame, phase });
          cursor = frame.id;
        }
      });
    } catch (error) {
      if (error instanceof DaemonError && error.status === 401) return;
    } finally {
      catchUp.abort();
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
