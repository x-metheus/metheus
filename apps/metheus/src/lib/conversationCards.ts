import type { AgentMessage, BotCardPart, CardOutcome, CardResponse, CardResponseInput, CardState, ReplyCard } from "./agentDaemon.ts";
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

function key(cardId: string, groupId?: string) {
  return groupId === undefined ? cardId : `${cardId}:${groupId}`;
}

function responseKey({ card, selection }: CardResponse) {
  return key(card.cardId, "groupId" in selection ? selection.groupId : undefined);
}

function ruleFor(feed: ConversationFeed, input: CardResponseInput) {
  const source = feed.messages.get(input.card.messageId)?.cards?.find(card => card.id === input.card.cardId);
  if (source?.kind === "bot_card") return source.responses?.find(rule => rule.componentId === input.action?.action.sourceComponentId);
}

function closes(message: AgentMessage, input: CardResponseInput, rule: Rule | undefined) {
  if (message.role !== "user" || message.id <= input.card.messageId) return false;
  const response = message.cardResponse;
  if (!response) return !input.action || rule?.blocking;
  return rule?.lifetime !== "repeatable" && response.card.messageId === input.card.messageId &&
    responseKey(response) === key(input.card.cardId, rule?.groupId);
}

export function submissionKey(feed: ConversationFeed, input: CardResponseInput) {
  const rule = ruleFor(feed, input);
  if (input.action && !rule) return;
  const id = key(input.card.cardId, rule?.groupId);
  const state = feed.cardOutcomes.get(input.card.messageId)?.find(state => key(state.cardId, state.groupId) === id);
  if (state && (state.outcome === "skipped" || (state.outcome !== "pending" && rule?.lifetime !== "repeatable"))) return;
  for (const message of feed.messages.values()) if (closes(message, input, rule)) return;
  return id;
}

export function reconcileCardSubmission(feed: ConversationFeed, message: AgentMessage) {
  if (message.role !== "user") return;
  for (const [id, { request }] of feed.cardSubmissions) {
    if (closes(message, request, ruleFor(feed, request))) feed.cardSubmissions.delete(id);
  }
  for (const [id, { input }] of feed.cardResponseFeedback) {
    if (closes(message, input, ruleFor(feed, input))) feed.cardResponseFeedback.delete(id);
  }
}

export function reconcileDecisions(feed: ConversationFeed, states: CardState[]) {
  for (const state of states) {
    if (state.outcome === "pending") continue;
    const id = key(state.cardId, state.groupId);
    // A previous refresh, including one from another device, cannot acknowledge this attempt.
    const attempt = feed.cardSubmissions.get(id);
    if (state.repeatRequestId && state.repeatRequestId !== attempt?.request.requestId) continue;
    if (state.repeatRequestId && attempt) {
      attempt.onAccepted?.();
      attempt.onAccepted = undefined;
    }
    feed.cardSubmissions.delete(id);
    feed.cardResponseFeedback.delete(id);
  }
}

export function cardSelector(feed: ConversationFeed, messages: AgentMessage[]) {
  const answers = new Map<string, CardResponse>();
  let latestText = 0;
  for (const message of messages) {
    if (message.cardResponse) answers.set(responseKey(message.cardResponse), message.cardResponse);
    else if (message.role === "user") latestText = message.id;
  }
  return (card: ReplyCard, messageId: number): ConversationCard => {
    const saved = feed.cardOutcomes.get(messageId)?.filter(state => state.cardId === card.id);
    function outcome(groupId?: string, skip = true): CardOutcome {
      const answer = answers.get(key(card.id, groupId));
      if (answer?.card.messageId === messageId) return answer;
      const stored = saved?.find(state => state.groupId === groupId)?.outcome ?? "pending";
      return stored === "pending" && skip && latestText > messageId ? "skipped" : stored;
    }
    if (card.kind === "question") return { card, messageId, outcome: outcome() };
    if (!card.responses?.length) return { card, messageId, outcome: undefined };
    const decisions = new Map<string, Decision>();
    // Sync supplies only available groups. A newly committed reply may precede its timeline item.
    const surface = !saved ? readCardSurface(card) : undefined;
    const graph = surface && buildCardGraph(surface.components, surface.dataModel);
    for (const { groupId, componentId, lifetime, blocking } of card.responses) {
      if (decisions.has(groupId)) continue;
      const placement = graph?.placements.get(componentId);
      if (saved ? !saved.some(state => state.groupId === groupId) : !placement?.outside && !placement?.template?.items.length) continue;
      const id = key(card.id, groupId);
      const submission = feed.cardSubmissions.get(id);
      const result = outcome(groupId, blocking);
      decisions.set(groupId, {
        outcome: result, available: result === "pending" || (result !== "skipped" && lifetime === "repeatable"), blocking,
        attempt: submission?.request, submitting: Boolean(submission?.submitting), feedback: feed.cardResponseFeedback.get(id),
      });
    }
    const groups = [...decisions.values()];
    const status = groups.some(group => group.available) ? "pending" : groups[0]?.outcome;
    return { card, messageId, outcome: status, decisions };
  };
}
