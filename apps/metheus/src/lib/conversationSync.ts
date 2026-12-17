import { DaemonError, type ConversationSyncFrame, type DeviceNotification } from "./agentDaemon.ts";
import type { ConversationPreview, LibraryChanged } from "./generated/daemonApi.ts";
import type { CredentialRequest } from "./credentialRequests.ts";
import { followWithReconnect } from "./daemonReconnect.ts";
import type { DisplayProblem } from "./i18n/problems/types.ts";

type FollowConversationSync = (
  signal: AbortSignal,
  received: (frame: ConversationSyncFrame) => void,
) => Promise<void>;

/** Follow workspace changes for all Bots on the paired daemon. */
export async function syncConversations(
  follow: FollowConversationSync,
  signal: AbortSignal,
  { notify, refreshBots, refreshLibraries, previews, credentials, onProblem, reconnectDelayMs = 1000 }: {
    refreshLibraries?: (change?: LibraryChanged) => void;
    previews?: (changes: ConversationPreview[]) => void;
    refreshBots?: (event: "caught_up" | "bot_list_changed" | "bot_profile_changed") => void;
    notify?: (notification: DeviceNotification) => void;
    onProblem?: (problem: DisplayProblem | undefined) => void;
    credentials?: {
      loadPending: (signal: AbortSignal) => Promise<CredentialRequest[]>;
      receive: (request: CredentialRequest) => boolean;
      attention: (pending: ReadonlyMap<string, CredentialRequest>) => void;
    };
    reconnectDelayMs?: number;
  },
): Promise<void> {
  let lastNotification = 0n;
  const pending = new Map<string, CredentialRequest>();
  await followWithReconnect(async () => {
    let caughtUp = false;
    const catchUp = new AbortController();
    const catchUpSignal = AbortSignal.any([signal, catchUp.signal]);
    const liveBots = new Set<string>();
    const report = (error: unknown) => {
      if (!catchUpSignal.aborted && error instanceof DaemonError) onProblem?.(error.problem);
    };
    try {
      await follow(signal, frame => {
        if (catchUpSignal.aborted) return;
        if (frame.event === "caught_up") {
          caughtUp = true;
          onProblem?.(undefined);
          lastNotification = 0n;
          refreshBots?.(frame.event);
          refreshLibraries?.();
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
        } else if (frame.event === "library_changed") {
          if (caughtUp) refreshLibraries?.(frame.data);
        } else if (frame.event === "conversation_previews") {
          if (caughtUp) previews?.(frame.data);
        } else if (frame.event === "bot_profile_changed" || frame.event === "bot_list_changed") {
          if (caughtUp) refreshBots?.(frame.event);
        } else if (frame.event === "device_notification") {
          if (!caughtUp) return;
          const { sequence } = frame.data;
          if (!/^\d+$/.test(sequence) || BigInt(sequence) <= lastNotification) return;
          lastNotification = BigInt(sequence);
          notify?.(frame.data);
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
    } finally {
      catchUp.abort();
    }
  }, signal, {
    delayMs: reconnectDelayMs,
    onError: error => { if (error instanceof DaemonError) onProblem?.(error.problem); },
  });
}
