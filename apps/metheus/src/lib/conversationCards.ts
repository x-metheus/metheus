import type { AgentMessage, BotCardPart, CardOutcome, CardResponse, CardResponseInput, CardState, ReplyCard } from "./agentDaemon.ts";
import { actionMetadata } from "./botCardActions.ts";
import { draftKey, onDraftAccepted, pendingActions } from "./botCardDrafts.ts";
import { buildCardGraph, readCardSurface } from "./botCardGraph.ts";
import type { CardResponseFeedback, ConversationCard, ConversationFeed } from "./conversationSession.ts";

type Rule = NonNullable<BotCardPart["responses"]>[number];

export interface Decision {
  outcome: CardOutcome;
  available: boolean;
  blocking: boolean;
  attempt: CardResponseInput | undefined;
  submitting: boolean;
  feedback: CardResponseFeedback | undefined;
}

function scope(rule: Rule | undefined, itemKey?: string) {
  return rule?.lifetime === "single_use" ? undefined : itemKey;
}

export function decisionKey(rule: Rule, itemKey?: string) {
  return JSON.stringify([rule.groupId, scope(rule, itemKey)]);
}

function key(cardId: string, groupId?: string, itemKey?: string) {
  return groupId === undefined ? cardId : JSON.stringify([cardId, groupId, itemKey]);
}

export function isQuestionResponse(response: CardResponse | undefined) {
  return response !== undefined && !("actionName" in response.botAuthored);
}

function responseKey({ card, selection }: CardResponse, rule?: Rule) {
  if (!("groupId" in selection)) return key(card.cardId);
  return key(card.cardId, selection.groupId, scope(rule, selection.itemKey));
}

function submissionId(input: CardResponseInput, rule?: Rule) {
  return key(input.card.cardId, rule?.groupId, scope(rule, actionMetadata(input.action?.action)?.itemKey));
}

function ruleFor(feed: ConversationFeed, input: CardResponseInput) {
  const source = feed.messages.get(input.card.messageId)?.cards?.find(card => card.id === input.card.cardId);
  if (source?.kind === "bot_card") return source.responses?.find(rule => rule.componentId === input.action?.action.sourceComponentId);
}

// Synced card states carry the exact original decision scope. Applying today's
// rule to a historical receipt could close a different request after a refresh.
function hasSyncedDecision(feed: ConversationFeed, message: AgentMessage) {
  const response = message.cardResponse;
  return response && "groupId" in response.selection && feed.placements.has(message.id) &&
    feed.cardOutcomes.get(response.card.messageId)?.some(state => state.cardId === response.card.cardId);
}

function closes(feed: ConversationFeed, message: AgentMessage, input: CardResponseInput, rule: Rule | undefined) {
  if (message.role !== "user" || message.id <= input.card.messageId) return false;
  const response = message.cardResponse;
  if (!response) return !input.action || rule?.blocking;
  return !hasSyncedDecision(feed, message) && rule?.lifetime !== "repeatable" && response.card.messageId === input.card.messageId &&
    responseKey(response, rule) === submissionId(input, rule);
}

// A refreshed rule cannot reopen an already settled decision. Only the daemon
// can mark a stored receipt as repeatable.
function available(outcome: CardOutcome, rule?: Rule, state?: CardState) {
  if (outcome === "pending") return true;
  if (outcome === "skipped" || rule?.lifetime !== "repeatable") return false;
  return !state || state.outcome === "pending" || Boolean(state.repeatRequestId);
}

export function submissionKey(feed: ConversationFeed, input: CardResponseInput) {
  const rule = ruleFor(feed, input);
  if (input.action && !rule) return;
  const id = submissionId(input, rule);
  const state = feed.cardOutcomes.get(input.card.messageId)?.find(state => key(state.cardId, state.groupId, state.itemKey) === id);
  if (state && !available(state.outcome, rule, state)) return;
  for (const message of feed.messages.values()) {
    // The originating message predates requests introduced by a later refresh.
    if (state && input.action && !message.cardResponse) continue;
    if (closes(feed, message, input, rule)) return;
  }
  return id;
}

function localKey(feed: ConversationFeed, messageId: number, cardId: string) {
  const drafts = feed.drafts;
  return drafts && draftKey(drafts.scope, drafts.botId, messageId, cardId);
}

// Restore before reconciling the first receipt, including when the card is
// loaded by paging. Restoration never sends a request.
export function restoreCardSubmissions(feed: ConversationFeed, message: AgentMessage, states?: CardState[]) {
  for (const card of message.cards ?? []) {
    const storageKey = localKey(feed, message.id, card.id);
    if (!storageKey || card.kind === "question") continue;
    const pending = pendingActions(storageKey);
    if (card.kind === "withdrawn") {
      pending.clear();
      continue;
    }
    for (const { id, request, editIds } of pending.read()) {
      if (feed.cardSubmissions.has(id) || request.card.messageId !== message.id || request.card.cardId !== card.id) continue;
      // A receipt describes the original scope even if a refresh has since
      // replaced the button. Only a still-matching live rule can offer a retry.
      const accepted = states?.some(state => state.outcome !== "pending" && state.repeatRequestId === request.requestId
        && key(state.cardId, state.groupId, state.itemKey) === id);
      const rule = ruleFor(feed, request);
      if (!accepted && (!rule || submissionId(request, rule) !== id)) continue;
      feed.cardSubmissions.set(id, { request, submitting: false, onAccepted: onDraftAccepted(storageKey, editIds) });
      feed.cardResponseFeedback.set(id, { input: request, problem: { code: "desktop_card_response_unconfirmed" } });
    }
  }
}

export function rememberCardSubmission(feed: ConversationFeed, id: string) {
  const attempt = feed.cardSubmissions.get(id);
  if (!attempt?.request.action) return;
  const { request, onAccepted } = attempt;
  const storageKey = localKey(feed, request.card.messageId, request.card.cardId);
  if (storageKey) pendingActions(storageKey).add({ id, request, editIds: onAccepted?.editIds ?? [] });
}

export function forgetCardSubmission(feed: ConversationFeed, id: string) {
  const request = feed.cardSubmissions.get(id)?.request;
  if (request?.action) {
    const storageKey = localKey(feed, request.card.messageId, request.card.cardId);
    if (storageKey) pendingActions(storageKey).remove(request.requestId);
  }
  feed.cardSubmissions.delete(id);
}

export function reconcileCardSubmission(feed: ConversationFeed, message: AgentMessage) {
  if (message.role !== "user") {
    for (const card of message.cards ?? []) {
      if (card.kind !== "withdrawn") continue;
      const removed = (input: CardResponseInput) => input.card.messageId === message.id && input.card.cardId === card.id;
      for (const [id, attempt] of feed.cardSubmissions) {
        if (!removed(attempt.request)) continue;
        attempt.onAccepted = undefined;
        forgetCardSubmission(feed, id);
      }
      for (const [id, { input }] of feed.cardResponseFeedback) {
        if (removed(input)) feed.cardResponseFeedback.delete(id);
      }
    }
    return;
  }
  for (const [id, { request }] of feed.cardSubmissions) {
    if (closes(feed, message, request, ruleFor(feed, request))) forgetCardSubmission(feed, id);
  }
  for (const [id, { input }] of feed.cardResponseFeedback) {
    if (closes(feed, message, input, ruleFor(feed, input))) feed.cardResponseFeedback.delete(id);
  }
}

export function reconcileDecisions(feed: ConversationFeed, states: CardState[]) {
  for (const state of states) {
    if (state.outcome === "pending") continue;
    const id = key(state.cardId, state.groupId, state.itemKey);
    // A previous refresh, including one from another device, cannot acknowledge this attempt.
    const attempt = feed.cardSubmissions.get(id);
    if (state.repeatRequestId && state.repeatRequestId !== attempt?.request.requestId) continue;
    if (state.repeatRequestId && attempt) {
      attempt.onAccepted?.();
      attempt.onAccepted = undefined;
    }
    forgetCardSubmission(feed, id);
    feed.cardResponseFeedback.delete(id);
  }
}

export function cardSelector(feed: ConversationFeed, messages: AgentMessage[]) {
  const answers = new Map<string, CardResponse>();
  let latestText = 0;
  for (const message of messages) {
    if (message.cardResponse) {
      if (hasSyncedDecision(feed, message)) continue;
      const { card, selection } = message.cardResponse;
      const source = feed.messages.get(card.messageId)?.cards?.find(c => c.id === card.cardId);
      const rule = source?.kind === "bot_card" && "groupId" in selection
        ? source.responses?.find(rule => rule.groupId === selection.groupId) : undefined;
      answers.set(responseKey(message.cardResponse, rule), message.cardResponse);
    } else if (message.role === "user") latestText = message.id;
  }
  return (card: ReplyCard, messageId: number): ConversationCard => {
    const saved = feed.cardOutcomes.get(messageId)?.filter(state => state.cardId === card.id);
    function outcome(groupId?: string, skip = true, itemKey?: string): CardOutcome {
      const answer = answers.get(key(card.id, groupId, itemKey));
      if (answer?.card.messageId === messageId) return answer;
      const stored = saved?.find(state => state.groupId === groupId && state.itemKey === itemKey)?.outcome;
      if (stored !== undefined) return stored;
      return skip && latestText > messageId ? "skipped" : "pending";
    }
    if (card.kind === "question") return { card, messageId, outcome: outcome() };
    if (card.kind === "withdrawn") return { card, messageId, outcome: undefined };
    const rejected = [...feed.cardResponseFeedback.values()].filter(({ input }) =>
      input.card.messageId === messageId && input.card.cardId === card.id);
    if (!card.responses?.length && !rejected.length) return { card, messageId, outcome: undefined };
    const decisions = new Map<string, Decision>();
    // Sync retains receipts for removed records. Only live placements offer decisions.
    const surface = readCardSurface(card);
    const graph = surface && buildCardGraph(surface.components, surface.dataModel);
    for (const rule of card.responses ?? []) {
      const { groupId, componentId, blocking } = rule;
      const placement = graph?.placements.get(componentId);
      const records = !graph ? saved?.filter(state => state.groupId === groupId).map(state => state.itemKey) ?? []
        : placement?.outside ? [undefined] : placement?.template?.keys ?? [];
      for (const record of records) {
        const itemKey = scope(rule, record);
        const state = saved?.find(state => state.groupId === groupId && state.itemKey === itemKey);
        if (saved && !state) continue;
        const group = decisionKey(rule, itemKey);
        if (decisions.has(group)) continue;
        const id = key(card.id, groupId, itemKey);
        const submission = feed.cardSubmissions.get(id);
        const result = outcome(groupId, blocking, itemKey);
        decisions.set(group, {
          outcome: result, available: available(result, rule, state), blocking,
          attempt: submission?.request, submitting: Boolean(submission?.submitting), feedback: feed.cardResponseFeedback.get(id),
        });
      }
    }
    const groups = [...decisions.values()];
    const status = groups.some(group => group.available) ? "pending" : groups[0]?.outcome;
    // A sync may have already removed the row when the daemon rejects its click.
    // Keep the explanation on the card without enabling a replacement row.
    for (const feedback of rejected) {
      if (groups.some(group => group.feedback === feedback)) continue;
      const event = feedback.input.action?.action;
      const id = JSON.stringify(["removed", event?.sourceComponentId, actionMetadata(event)?.itemKey]);
      decisions.set(id, { outcome: "pending", available: false, blocking: false, submitting: false, attempt: undefined, feedback });
    }
    return { card, messageId, outcome: status, decisions };
  };
}
