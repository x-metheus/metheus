import { useLayoutEffect, useMemo, useRef, useState } from "react";
import type { BotCardValue } from "./agentDaemon.ts";
import { instanceKey } from "./botCardGraph.ts";
import type { Decision } from "./conversationCards.ts";
import type { ConnectionScope } from "./generated/bindings.ts";

const prefix = "metheus.cardDraft.v1:";

export function draftKey(scope: ConnectionScope, botId: string, messageId: number, cardId: string) {
  return prefix + JSON.stringify([scope.expectedOrigin, botId, messageId, cardId, scope.connectionGeneration]);
}

// The native generation starts over on launch. Rebind the surviving pairing's
// drafts only at bootstrap. A live pairing change always purges the old drafts.
export function removeCardDrafts(remove: (origin: string, botId: string) => boolean, startupGeneration?: string) {
  try {
    const storage = window.localStorage;
    for (let index = storage.length - 1; index >= 0; index--) {
      const key = storage.key(index);
      if (!key?.startsWith(prefix)) continue;
      let identity;
      try {
        identity = JSON.parse(key.slice(prefix.length));
      } catch {
        storage.removeItem(key);
        continue;
      }
      if (!Array.isArray(identity)) continue;
      const [origin, botId, messageId, cardId, generation] = identity;
      if (!remove(origin, botId)) {
        if (startupGeneration === undefined || startupGeneration === generation) continue;
        const next = draftKey({ expectedOrigin: origin, connectionGeneration: startupGeneration }, botId, messageId, cardId);
        const saved = storage.getItem(key);
        if (saved && !storage.getItem(next)) storage.setItem(next, saved);
      }
      storage.removeItem(key);
    }
  } catch { /* Storage may be unavailable in this client. */ }
}

export type DraftField = {
  decision: string;
  identity: string;
  baseline: string;
  label: string;
};

type Edit = DraftField & { id: string; instance: string; value: BotCardValue; removed?: boolean };

function isValue(value: unknown): value is BotCardValue {
  return typeof value === "string" || typeof value === "boolean" || (typeof value === "number" && Number.isFinite(value))
    || (Array.isArray(value) && value.every(item => typeof item === "string"));
}

function loadDraft(key: string): Edit[] {
  try {
    const saved = window.localStorage.getItem(key);
    if (saved) {
      const edits = JSON.parse(saved);
      if (Array.isArray(edits)) return edits.filter(edit => typeof edit?.id === "string" && typeof edit.instance === "string"
        && typeof edit.decision === "string" && typeof edit.identity === "string" && typeof edit.baseline === "string" && typeof edit.label === "string" && isValue(edit.value));
    }
  } catch { /* An unreadable draft must not break the card. */ }
  return [];
}

function saveDraft(key: string, edits: Edit[]) {
  try {
    if (edits.length) window.localStorage.setItem(key, JSON.stringify(edits));
    else window.localStorage.removeItem(key);
  } catch { /* Keep edits available in memory when storage is unavailable. */ }
}

export function clearCardDraft(key: string) {
  saveDraft(key, []);
}

// A receipt can arrive after the user has left or reopened this Conversation.
const mounted = new Map<string, (ids: string[]) => void>();

export function onDraftAccepted(key: string, ids: string[]) {
  return () => {
    const edits = loadDraft(key);
    const remaining = edits.filter(edit => !ids.includes(edit.id));
    if (remaining.length !== edits.length) saveDraft(key, remaining);
    mounted.get(key)?.(ids);
  };
}

export function useCardDraft(key: string, fields: ReadonlyMap<string, DraftField> | undefined,
  decisions: ReadonlyMap<string, Decision> | undefined) {
  const [saved, setSaved] = useState(() => loadDraft(key));
  const persisted = useRef(saved);
  const { edits, active, removed, conflicts } = useMemo(() => {
    const active = new Map<string, Edit>();
    const removed: Edit[] = [];
    const conflicts = new Set<string>();
    const edits: Edit[] = [];
    for (const edit of saved) {
      const field = fields?.get(edit.instance);
      const decision = decisions?.get(edit.decision);
      if (decision && !decision.available) continue;
      if (!edit.removed && field?.identity === edit.identity && !decision) continue;
      if (edit.removed || field?.identity !== edit.identity) {
        // Never reattach a removed edit, even if a later revision reuses the same ID.
        const detached = !fields || edit.removed ? edit : { ...edit, removed: true };
        removed.push(detached);
        edits.push(detached);
        continue;
      }
      active.set(edit.instance, edit);
      if (field.baseline !== edit.baseline) conflicts.add(edit.instance);
      edits.push(edit);
    }
    const changed = edits.length !== saved.length || edits.some((edit, index) => edit !== saved[index]);
    return { edits: changed ? edits : saved, active, removed, conflicts };
  }, [saved, fields, decisions]);
  useLayoutEffect(() => {
    if (edits !== saved) setSaved(edits);
    if (edits !== persisted.current) {
      saveDraft(key, edits);
      persisted.current = edits;
    }
  }, [key, edits, saved]);

  function change(id: string, itemKey: string | undefined, value: BotCardValue) {
    const instance = instanceKey(id, itemKey);
    const field = fields?.get(instance);
    if (!field) return;
    const edit = { ...field, instance, id: crypto.randomUUID(), value };
    setSaved(previous => [...previous.filter(item => item.removed || item.instance !== instance), edit]);
  }

  function discard(ids: string[]) {
    setSaved(previous => previous.filter(edit => !ids.includes(edit.id)));
  }
  useLayoutEffect(() => {
    mounted.set(key, discard);
    return () => { mounted.delete(key); };
  }, [key]);
  return { active, removed, conflicts, change, discard };
}
