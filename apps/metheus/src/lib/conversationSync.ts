import { DaemonError, type ConversationSyncFrame, type CredentialRecovery, type DeviceNotification } from "./agentDaemon.ts";
import type { CredentialRequest } from "./credentialRequests.ts";
import { ProtocolMismatch } from "./daemonProtocol.ts";
import type { DisplayProblem } from "./i18n/problems/types.ts";

type FollowConversationSync = (
  signal: AbortSignal,
  received: (frame: ConversationSyncFrame) => void,
) => Promise<void>;

/** Follow live Device Notifications and Credential Request status. */
export async function syncConversations(
  follow: FollowConversationSync,
  signal: AbortSignal,
  { notify, credentials, recoveries, onProblem, reconnectDelayMs = 1000 }: {
    notify?: (notification: DeviceNotification) => void;
    onProblem?: (problem: DisplayProblem | undefined) => void;
    credentials?: {
      loadPending: (signal: AbortSignal) => Promise<CredentialRequest[]>;
      receive: (request: CredentialRequest) => boolean;
      attention: (pending: ReadonlyMap<string, CredentialRequest>) => void;
    };
    recoveries?: {
      loadPending: (signal: AbortSignal) => Promise<CredentialRecovery[]>;
      attention: (pending: CredentialRecovery[]) => void;
    };
    reconnectDelayMs?: number;
  },
): Promise<void> {
  let lastNotification = 0n;
  const pending = new Map<string, CredentialRequest>();
  const recoveryItems = new Map<string, CredentialRecovery>();
  while (!signal.aborted) {
    let caughtUp = false;
    const catchUp = new AbortController();
    const catchUpSignal = AbortSignal.any([signal, catchUp.signal]);
    const liveBots = new Set<string>();
    const liveRecoveries = new Map<string, CredentialRecovery>();
    const report = (error: unknown) => {
      if (!catchUpSignal.aborted && error instanceof DaemonError) onProblem?.(error.problem);
    };
    try {
      await follow(signal, frame => {
        if (signal.aborted) return;
        if (frame.event === "caught_up") {
          caughtUp = true;
          onProblem?.(undefined);
          lastNotification = 0n;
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
          }, report);
          if (recoveries) void recoveries.loadPending(catchUpSignal).then(snapshot => {
            if (catchUpSignal.aborted) return;
            recoveryItems.clear();
            for (const entry of [...liveRecoveries.values(), ...snapshot]) recoveryItems.set(entry.toolId, entry);
            recoveries.attention([...recoveryItems.values()]);
          }, report);
        } else if (frame.event === "device_notification") {
          if (!caughtUp) return;
          const { sequence } = frame.data;
          if (!/^\d+$/.test(sequence) || BigInt(sequence) <= lastNotification) return;
          lastNotification = BigInt(sequence);
          const item = frame.data;
          if (recoveries && item.kind === "actionable_failure" && item.toolId) {
            liveRecoveries.set(item.toolId, item);
            recoveryItems.set(item.toolId, item);
            recoveries.attention([...recoveryItems.values()]);
          }
          notify?.(item);
        } else if (frame.event === "credential_request") {
          if (!caughtUp || !credentials) return;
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
        }
      });
    } catch (error) {
      if (error instanceof ProtocolMismatch || (error instanceof DaemonError &&
        (error.status === 401 || error.code === "desktop_connection_changed"))) return;
      report(error);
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
