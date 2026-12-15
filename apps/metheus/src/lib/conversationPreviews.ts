import { useCallback, useEffect, useMemo, useState } from "react";
import type { ConnectionScope } from "./generated/bindings.ts";
import type { ConversationPreview } from "./generated/daemonApi.ts";
import { isCurrentConnection } from "./pairing.ts";

export type BotPreview = ConversationPreview & { unread: boolean };

// Keep only the timeline position on disk. The first snapshot establishes a baseline
// for this device so installing an update doesn't flag every old reply as unread.
function readPositions(origin: string, persist: boolean) {
  const seen = new Map<string, string>();
  const key = (bot: string) => `metheus.last-read:${origin}:${bot}`;
  function mark({ bot, position }: ConversationPreview) {
    if (seen.get(bot) === position) return;
    seen.set(bot, position);
    if (persist) {
      try { localStorage.setItem(key(bot), position); } catch { /* Session only. */ }
    }
  }
  function preview(row: ConversationPreview): BotPreview {
    if (!seen.has(row.bot) && persist) {
      try {
        const saved = localStorage.getItem(key(row.bot));
        if (saved && /^\d+$/.test(saved)) seen.set(row.bot, saved);
      } catch { /* Session only. */ }
    }
    const last = seen.get(row.bot);
    const unread = row.role === "assistant" && last !== undefined && BigInt(row.position) > BigInt(last);
    if (!unread) mark(row);
    return { ...row, unread };
  }
  return { mark, preview };
}

export function useConversationPreviews(scope: ConnectionScope, selected: string | undefined, persist: boolean) {
  const positions = useMemo(() => readPositions(scope.expectedOrigin, persist), [scope, persist]);
  const [snapshot, setSnapshot] = useState(() => ({ positions, rows: new Map<string, BotPreview>() }));
  const rows = snapshot.positions === positions ? snapshot.rows : undefined;
  const receive = useCallback((changes: ConversationPreview[]) => {
    if (!isCurrentConnection(scope)) return;
    const updates = changes.map(positions.preview);
    setSnapshot(previous => {
      const rows = new Map(previous.positions === positions ? previous.rows : undefined);
      for (const row of updates) rows.set(row.bot, row);
      return { positions, rows };
    });
  }, [positions, scope]);

  const current = selected ? rows?.get(selected) : undefined;
  useEffect(() => {
    if (!current?.unread) return;
    function markVisible() {
      if (!current || document.hidden || !isCurrentConnection(scope)) return;
      positions.mark(current);
      setSnapshot(previous => previous.rows.get(current.bot) === current
        ? { positions, rows: new Map(previous.rows).set(current.bot, { ...current, unread: false }) }
        : previous);
    }
    markVisible();
    document.addEventListener("visibilitychange", markVisible);
    return () => document.removeEventListener("visibilitychange", markVisible);
  }, [current, positions, scope]);
  return { rows, receive };
}
