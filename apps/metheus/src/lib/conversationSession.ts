import type { AvatarFrame } from "@metheus/avatar";
import { useCallback, useEffect, useLayoutEffect, useMemo, useState, useSyncExternalStore } from "react";
import { maxAttachments, type DraftAttachment, type MessageSubmission } from "./agentAttachments.ts";
import {
  agentDaemon,
  DaemonError,
  followConversation,
  itemWork,
  probePairedDaemonProtocol,
  workNeedsProvider,
  type ActivityStatusUpdate,
  type AgentBot,
  type AgentMessage,
  type AgentWork,
  type ApprovalDecision,
  type BotApproval,
  type BotQuestion,
  type CardOutcome,
  type CardReceipt,
  type CardState,
  type CardResponseInput,
  type CardResponseRequest,
  type Collaboration,
  type ConversationFrame,
  type ConversationItem,
  type ReplyCard,
  type WireConversationSnapshot,
  type WireTimelineItem,
  type WireTimelinePage,
} from "./agentDaemon.ts";
import { ConversationActivity } from "./conversationActivity.ts";
import { cardSelector, forgetCardSubmission, reconcileCardSubmission, reconcileDecisions, rememberCardSubmission, restoreCardSubmissions, submissionKey, type Decision } from "./conversationCards.ts";
import { upsertCredentialRequest, type CredentialRequest } from "./credentialRequests.ts";
import { followWithReconnect, isTerminalDaemonError } from "./daemonReconnect.ts";
import { daemonSupportsProtocol, ProtocolMismatch, subscribeDaemonHealthProtocol } from "./daemonProtocol.ts";
import type { ConnectionScope } from "./generated/bindings.ts";
import type { ComputerHelp } from "./generated/daemonApi.ts";
import type { DisplayProblem } from "./i18n/problems/types.ts";
import { decodeDaemonProblem, isRetryableInfrastructure, problemFromError } from "./problems.ts";
import type { CachedConversationTimeline } from "./timelineCache.ts";

type ConversationConnection = "connecting" | "connected" | "offline";

export interface ConversationCard<T extends ReplyCard = ReplyCard> {
  card: T;
  messageId: number;
  outcome: T extends BotQuestion ? CardOutcome : CardOutcome | undefined;
  decisions?: ReadonlyMap<string, Decision> | undefined;
  work?: AgentWork | undefined;
}

export type ConversationQuestion = ConversationCard<BotQuestion>;

export interface CardResponseFeedback {
  input: CardResponseInput;
  problem: DisplayProblem;
}

type OnAccepted = (() => void) & { editIds?: string[] };

export interface CardControls {
  disabled: boolean;
  attempt: CardResponseInput | undefined;
  feedback?: CardResponseFeedback | undefined;
  reload?: () => void;
  respond: (input: CardResponseInput, onAccepted?: OnAccepted) => Promise<void>;
}

const timelinePageSize = 30;

type ConversationTimelinePart = { liveArrival?: true } & (
  | { kind: "message"; message: AgentMessage; cards?: ConversationCard[] }
  | { kind: "approval"; approval: BotApproval }
  | { kind: "collaboration"; collaboration: Collaboration }
  | { kind: "computer_help"; help: ComputerHelp }
  | { kind: "credential_request"; request: CredentialRequest }
);

type ItemPlacement = { position: bigint; outsidePage?: true };
type FetchTimelinePage = (before: string, limit: number, signal: AbortSignal) => Promise<WireTimelinePage>;
type TimelineRequest = { controller: AbortController; items: Map<string, WireTimelineItem> };

export interface ConversationFeed {
  cursor: string;
  bot?: AgentBot;
  messages: Map<number, AgentMessage>;
  placements: Map<number | string, ItemPlacement>;
  before?: string;
  timelineRequest?: TimelineRequest;
  earlierSourceLinks: Map<string, Set<string>>;
  timelineError?: DisplayProblem;
  cardOutcomes: Map<number, CardState[]>;
  work: Map<number, AgentWork>;
  approvals: Map<string, BotApproval>;
  collaborations: Map<string, Extract<ConversationItem, { kind: "collaboration" }>>;
  computerHelp: Map<string, ComputerHelp>;
  credentialRequests: Map<string, CredentialRequest>;
  activityStatus: ActivityStatusUpdate | null;
  nativeDesktopConsentPending: boolean;
  error: { problem: DisplayProblem; messageId?: number } | undefined;
  draft: string;
  attachments: DraftAttachment[];
  failure: "" | DisplayProblem;
  submitting: boolean;
  submission?: MessageSubmission & { text: string; attachments: DraftAttachment[] };
  drafts?: { scope: ConnectionScope; botId: string } | undefined;
  cardSubmissions: Map<string, { request: CardResponseRequest; submitting: boolean; onAccepted?: OnAccepted | undefined }>;
  cardResponseFeedback: Map<string, CardResponseFeedback>;
  version: number;
  listeners: Set<() => void>;
}

export interface ConversationTransport {
  verifyConnection?: (signal: AbortSignal) => Promise<true>;
  conversation: (botId: string, signal?: AbortSignal) => Promise<WireConversationSnapshot>;
  timelinePage: (botId: string, before: string, limit: number, signal: AbortSignal) => Promise<WireTimelinePage>;
  follow: (
    botId: string,
    cursor: string,
    signal: AbortSignal,
    connected: () => void,
    received: (frame: ConversationFrame) => void,
  ) => Promise<void>;
  send: (
    botId: string,
    text: string,
    selected: readonly DraftAttachment[],
    submission: MessageSubmission,
  ) => Promise<void>;
  retry: (botId: string, messageId: number) => Promise<void>;
  respondApproval?: (botId: string, approval: string, decision: ApprovalDecision) => Promise<void>;
  respondToCard?: (botId: string, request: CardResponseRequest) => Promise<CardReceipt>;
}

export function createConversationFeed(drafts?: ConversationFeed["drafts"]): ConversationFeed {
  return {
    drafts,
    cursor: "0",
    messages: new Map(),
    placements: new Map(),
    earlierSourceLinks: new Map(),
    cardOutcomes: new Map(),
    cardSubmissions: new Map(),
    cardResponseFeedback: new Map(),
    work: new Map(),
    approvals: new Map(),
    collaborations: new Map(),
    computerHelp: new Map(),
    credentialRequests: new Map(),
    activityStatus: null,
    nativeDesktopConsentPending: false,
    error: undefined,
    draft: "",
    attachments: [],
    failure: "",
    submitting: false,
    version: 0,
    listeners: new Set(),
  };
}

export function conversationFeed(feeds: Map<string, ConversationFeed>, botId: string): ConversationFeed {
  let feed = feeds.get(botId);
  if (!feed) {
    feed = createConversationFeed();
    feeds.set(botId, feed);
  }
  return feed;
}

function notifyConversationFeed(feed: ConversationFeed): void {
  feed.version += 1;
  for (const listener of feed.listeners) listener();
}

/** Merge a paired-client update and report whether the request is still pending. */
export function receiveCredentialRequest(feeds: Map<string, ConversationFeed>, request: CredentialRequest): boolean {
  const feed = conversationFeed(feeds, request.bot);
  if (upsertCredentialRequest(feed.credentialRequests, request)) notifyConversationFeed(feed);
  return feed.credentialRequests.get(request.id)?.status === "pending";
}

export function applyConversationFrame(
  feed: ConversationFeed, frame: ConversationFrame, recordItem?: (item: WireTimelineItem) => void,
  activity?: ConversationActivity,
): boolean {
  if (frame.id === undefined) {
    if (frame.event === "caught_up" || frame.event === "chat_wait") return true;
    if (frame.event === "error") {
      const problem = decodeDaemonProblem(frame.data);
      if (problem?.code !== "turn_result_unsaved" && problem?.code !== "desktop_unknown_daemon_problem") return false;
      // An unnumbered failure can have no durable item to restore or retry.
      feed.error = { problem };
      return true;
    }
    if (frame.event === "activity_status") {
      const status = frame.data;
      const clear = status !== null && status.text === null && !status.kind;
      if (clear && feed.activityStatus?.turnId !== status.turnId) return false;
      feed.activityStatus = clear ? null : status;
      return true;
    }
    if (frame.event === "native_desktop_consent") {
      feed.nativeDesktopConsentPending = frame.data;
      return true;
    }
    return false;
  }
  if (BigInt(frame.id) <= BigInt(feed.cursor)) return false;
  feed.cursor = frame.id;
  switch (frame.event) {
    case "item": {
      const wireItem = frame.data as WireTimelineItem | null;
      if (!wireItem || typeof wireItem.kind !== "string" || typeof wireItem.position !== "string"
        || !/^\d+$/.test(wireItem.position) || typeof wireItem.settled !== "boolean") return false;
      const item = decodeTimelineItem(wireItem, feed, "live");
      if (!item && wireItem.kind === "collaboration") return false;
      recordItem?.(wireItem);
      const outsidePage = feed.before !== undefined && BigInt(wireItem.position) < BigInt(feed.before);
      if (outsidePage && wireItem.kind !== "collaboration") feed.timelineRequest?.items.set(wireItem.position, wireItem);
      if (!item) return false;
      if (outsidePage && item.kind === "message" && item.message.role === "assistant") {
        feed.earlierSourceLinks.set(item.position, new Set(item.message.sourceLinks?.map(link => link.id)));
      }
      const failedId = feed.error?.messageId;
      const clearedError = failedId !== undefined && item.kind === "message" && (
        (item.message.id === failedId && !item.work) || itemWork(item).some(work =>
          work.messageId === failedId && (!getWorkNoticeProblem(work) || workNeedsProvider(work))));
      if (clearedError) feed.error = undefined;
      // Updates for an unsettled item outside the page keep it in the pending area.
      // A settled item outside the page will be shown in its place when paged in.
      const id = timelineItemId(item);
      if (!feed.placements.has(id)) {
        if (outsidePage && item.settled) {
          // A replacement may precede its page by several requests. Keep the version
          // without placing it until the matching position enters loaded history.
          if (item.kind === "collaboration") feed.collaborations.set(item.collaboration.id, item);
          return clearedError;
        }
        if (!outsidePage) activity?.recordArrival(id);
      }
      placeTimelineItem(feed, item, outsidePage ? { outsidePage: true } : {});
      return true;
    }
    case "bot":
      feed.bot = frame.data as AgentBot;
      return true;
    case "committed":
      if ((frame.data as { background?: true }).background) return false;
      if (feed.error?.messageId === undefined) feed.error = undefined;
      return true;
    case "error": {
      const body = frame.data && typeof frame.data === "object" ? frame.data as Record<string, unknown> : undefined;
      // Old Conversations can replay this retired code for an ordinary Bot failure.
      if (body?.code === "turn_failed") return false;
      const problem = decodeDaemonProblem(body);
      if (!isTurnNotice(problem)) return false;
      const id = body?.messageId;
      feed.error = typeof id === "number" && Number.isSafeInteger(id) && id > 0
        ? { problem, messageId: id }
        : { problem };
      return true;
    }
    default:
      return false;
  }
}

function isTurnNotice(problem: DisplayProblem | undefined): problem is DisplayProblem {
  return problem !== undefined && (problem.code === "desktop_unknown_daemon_problem" || isRetryableInfrastructure(problem));
}

export function getWorkNoticeProblem(work: AgentWork): DisplayProblem | undefined {
  if (work.status === "queued" && work.reason === "provider_unconfigured") return { code: "provider_unconfigured" };
  if (work.status !== "interrupted" && work.status !== "failed") return;
  if (work.problem) {
    const problem = decodeDaemonProblem(work.problem);
    if (isTurnNotice(problem)) return problem;
  } else if (work.status === "interrupted") return { code: "turn_daemon_interrupted" };
}

function validProvenance({ progress, source, referencesUnavailable }: Collaboration) {
  if (progress.status !== "completed") return true;
  const { citations, extraction_methods: methods } = progress;
  if (!Array.isArray(citations) || !Array.isArray(methods) ||
    !methods.every(method => ["parser", "os_ocr", "vlm", "unknown"].includes(method))) return false;
  // Retirement keeps the original uncertainty even after all locators are erased.
  if (referencesUnavailable) return citations.length === 0;
  return citations.length === methods.length && (source ? citations.length > 0 : citations.length === 0);
}

function decodeTimelineItem(wire: WireTimelineItem, feed: ConversationFeed, source: "live" | "page" = "page"): ConversationItem | undefined {
  const item = wire as ConversationItem;
  switch (item.kind) {
    case "message": {
      const { cards } = item.message;
      const known = cards?.filter(card => card?.kind === "question" || card?.kind === "bot_card" || card?.kind === "withdrawn");
      return known && known.length !== cards?.length ? { ...item, message: { ...item.message, cards: known } } : item;
    }
    case "collaboration": {
      const card = item.collaboration;
      if (!card || !feed.bot || !Number.isSafeInteger(card.version) || card.version < 1 || card.sender === card.recipient) return;
      const bot = card.direction === "outgoing" ? card.sender : card.direction === "incoming" ? card.recipient : undefined;
      if (bot !== feed.bot.id || !validProvenance(card) || (card.direction === "incoming" && (card.deadline === null ||
        card.progress.status === "awaiting_approval" || card.progress.status === "reviewing"))) return;
      const previous = feed.collaborations.get(card.id);
      if (!previous) return item;
      if (previous.position !== item.position || previous.collaboration.sender !== card.sender ||
        previous.collaboration.recipient !== card.recipient) return;
      if (card.version > previous.collaboration.version) return item;
      // A page fetched before a live update can still bring the position into view.
      return source === "page" ? previous : undefined;
    }
    case "approval":
    case "computer_help":
    case "credential_request":
      return item;
  }
}

function timelineItemId(item: ConversationItem): number | string {
  switch (item.kind) {
    case "message": return item.message.id;
    case "approval": return item.approval.id;
    case "collaboration": return item.collaboration.id;
    case "computer_help": return item.help.id;
    case "credential_request": return item.credentialRequest.id;
  }
}

function placeTimelineItem(
  feed: ConversationFeed,
  item: ConversationItem,
  { outsidePage }: Pick<ItemPlacement, "outsidePage"> = {},
): void {
  switch (item.kind) {
    case "message": {
      const id = item.message.id;
      feed.messages.set(id, item.message);
      restoreCardSubmissions(feed, item.message, item.cardStates);
      for (const work of itemWork(item)) feed.work.set(work.messageId, work);
      if (!item.cardStates) feed.cardOutcomes.delete(id);
      else {
        feed.cardOutcomes.set(id, item.cardStates);
        reconcileDecisions(feed, item.cardStates);
      }
      reconcileCardSubmission(feed, item.message);
      break;
    }
    case "collaboration":
      feed.collaborations.set(item.collaboration.id, item);
      break;
    case "approval":
      feed.approvals.set(item.approval.id, item.approval);
      break;
    case "computer_help":
      feed.computerHelp.set(item.help.id, item.help);
      break;
    case "credential_request":
      upsertCredentialRequest(feed.credentialRequests, item.credentialRequest);
      break;
  }
  const id = timelineItemId(item);
  feed.placements.set(id, {
    position: BigInt(item.position),
    ...(outsidePage && { outsidePage }),
  });
}

export function reconcileConversationSnapshot(
  feed: ConversationFeed, snapshot: WireConversationSnapshot, cache?: CachedConversationTimeline,
): void {
  feed.timelineRequest?.controller.abort();
  void cache?.saveSnapshot({ items: snapshot.items, unsettled: snapshot.unsettled, hasEarlier: snapshot.hasEarlier });
  delete feed.timelineRequest;
  delete feed.timelineError;
  const oldest = snapshot.items[0]?.position;
  if (snapshot.hasEarlier && oldest !== undefined) feed.before = oldest;
  else delete feed.before;
  feed.messages.clear();
  feed.placements.clear();
  feed.earlierSourceLinks.clear();
  feed.cardOutcomes.clear();
  feed.work.clear();
  feed.approvals.clear();
  feed.collaborations.clear();
  feed.computerHelp.clear();
  feed.activityStatus = snapshot.activityStatus ?? (snapshot.activityStep ? { ...snapshot.activityStep, text: null } : null);
  feed.nativeDesktopConsentPending = snapshot.nativeDesktopConsentPending;
  if (feed.error?.problem.code !== "turn_result_unsaved") feed.error = undefined;

  feed.bot = snapshot.bot;
  feed.cursor = snapshot.cursor;
  for (const work of snapshot.work) feed.work.set(work.messageId, work);
  for (const wire of snapshot.items) {
    const item = decodeTimelineItem(wire, feed);
    if (item) placeTimelineItem(feed, item);
  }
  for (const wire of snapshot.unsettled) {
    const item = decodeTimelineItem(wire, feed);
    if (item) placeTimelineItem(feed, item, { outsidePage: true });
  }
}

export async function loadEarlierTimelinePage(
  feed: ConversationFeed, fetchPage: FetchTimelinePage, cache?: CachedConversationTimeline,
): Promise<void> {
  const before = feed.before;
  if (before === undefined || feed.timelineRequest) return;
  const request: TimelineRequest = { controller: new AbortController(), items: new Map() };
  feed.timelineRequest = request;
  delete feed.timelineError;
  notifyConversationFeed(feed);
  try {
    const cached = cache ? await cache.readBefore(before, timelinePageSize) : undefined;
    if (request.controller.signal.aborted) return;
    const page = cached ?? await fetchPage(before, timelinePageSize, request.controller.signal);
    if (request.controller.signal.aborted) return;
    // Keep item updates delivered while the older page was in flight.
    const items = page.items.map(row => {
      const item = request.items.get(row.position) ?? row;
      // A saved discovery link may also have been retired before this request began.
      const retained = feed.earlierSourceLinks.get(row.position);
      feed.earlierSourceLinks.delete(row.position);
      if (!retained || !("message" in item) || !item.message.sourceLinks) return item;
      const sourceLinks = item.message.sourceLinks.filter(link => retained.has(link.id));
      return { ...item, message: { ...item.message, sourceLinks } };
    });
    if (!cached) void cache?.savePage(before, { ...page, items });
    for (const wire of items) {
      const item = decodeTimelineItem(wire, feed);
      if (item) placeTimelineItem(feed, item);
    }
    if (page.hasEarlier && page.items[0]) feed.before = page.items[0].position;
    else delete feed.before;
  } catch (error) {
    if (!request.controller.signal.aborted) {
      feed.timelineError = problemFromError(error);
    }
  } finally {
    if (feed.timelineRequest === request) {
      delete feed.timelineRequest;
      notifyConversationFeed(feed);
    }
  }
}

export function selectOrderedMessages(feed: ConversationFeed): AgentMessage[] {
  return [...feed.messages.values()].sort((a, b) => a.id - b.id);
}

function blockingDecision({ card, outcome, decisions }: ConversationCard) {
  return card.kind === "question" ? outcome === "pending" && card.blocking :
    decisions && [...decisions.values()].some(group => group.blocking && group.available);
}

function selectUserInput(feed: ConversationFeed, timeline = selectConversationTimeline(feed), pending = selectConversationTimeline(feed, "pending")) {
  const waitingForUser = feed.nativeDesktopConsentPending ||
    [...feed.computerHelp.values()].some(help => help.status === "pending" || help.status === "waiting_for_handback") ||
    [...feed.approvals.values()].some(approval => approval.status === "pending") ||
    [...feed.credentialRequests.values()].some(request => request.status === "pending" && feed.placements.has(request.id));
  // Cards can require an answer without hiding the existing Activity Status.
  const needsAnswer = (part: ConversationTimelinePart) => part.kind === "message" && part.cards?.some(blockingDecision);
  return { waitingForUser, attention: waitingForUser || timeline.some(needsAnswer) || pending.some(needsAnswer) };
}

export function selectConversationTimeline(
  feed: ConversationFeed, area: "page" | "pending" = "page", arrivals?: ReadonlySet<string | number>,
): ConversationTimelinePart[] {
  if (!feed.placements.size) return [];
  const entries: { placement: ItemPlacement; part: ConversationTimelinePart }[] = [];
  function add(key: string | number, part: ConversationTimelinePart, pending: boolean) {
    const placement = feed.placements.get(key);
    if (!placement) return;
    if (area === "page" ? !placement.outsidePage : placement.outsidePage && pending) {
      if (arrivals?.has(key)) part.liveArrival = true;
      entries.push({ placement, part });
    }
  }

  const messages = selectOrderedMessages(feed);
  const selectCard = cardSelector(feed, messages);
  for (const message of messages) {
    const work = feed.work.get(message.id);
    const pendingWork = work !== undefined && work.status !== "completed" && work.status !== "failed";
    const cards = message.cards?.map(card => selectCard(card, message.id));
    const visibleCards = area === "page" ? cards : cards?.filter(card =>
      blockingDecision(card) || (card.work && getWorkNoticeProblem(card.work)));
    add(message.id, visibleCards?.length ? { kind: "message", message, cards: visibleCards } : { kind: "message", message },
      pendingWork || Boolean(visibleCards?.length));
  }
  for (const { collaboration, settled } of feed.collaborations.values()) {
    add(collaboration.id, { kind: "collaboration", collaboration }, !settled);
  }
  for (const approval of feed.approvals.values()) {
    add(approval.id, { kind: "approval", approval }, approval.status === "pending");
  }
  for (const help of feed.computerHelp.values()) {
    add(help.id, { kind: "computer_help", help }, help.status === "pending" || help.status === "waiting_for_handback");
  }
  for (const request of feed.credentialRequests.values()) {
    add(request.id, { kind: "credential_request", request }, request.status === "pending");
  }
  entries.sort(({ placement: a }, { placement: b }) =>
    a.position < b.position ? -1 : a.position > b.position ? 1 : 0,
  );
  return entries.map(({ part }) => part);
}

export async function submitCardResponse(
  feed: ConversationFeed,
  input: CardResponseInput,
  submit: (request: CardResponseRequest) => Promise<CardReceipt>,
  onAccepted?: OnAccepted,
): Promise<void> {
  const id = submissionKey(feed, input);
  if (!id) return;
  const previous = feed.cardSubmissions.get(id);
  if (previous && (previous.submitting ||
    previous.request.card.messageId !== input.card.messageId ||
    JSON.stringify(previous.request.answers ?? previous.request.selection ?? previous.request.action) !==
      JSON.stringify(input.answers ?? input.selection ?? input.action))) return;
  const attempt = previous ?? { request: { ...input, requestId: crypto.randomUUID() }, submitting: true, onAccepted };
  attempt.submitting = true;
  feed.cardSubmissions.set(id, attempt);
  if (!previous) rememberCardSubmission(feed, id);
  feed.cardResponseFeedback.delete(id);
  notifyConversationFeed(feed);
  try {
    const receipt = await submit(attempt.request);
    if ("role" in receipt) {
      if (!feed.messages.has(receipt.id)) feed.messages.set(receipt.id, receipt);
    } else {
      const { messageId, cardId } = receipt.cardResponse.card;
      const states = feed.cardOutcomes.get(messageId) ?? [];
      const state = states.find(state => state.cardId === cardId);
      // A live update may already have attached running or interrupted work.
      if (!state) feed.cardOutcomes.set(messageId, [...states, { cardId, outcome: receipt.cardResponse }]);
      else if (state.outcome === "pending") state.outcome = receipt.cardResponse;
    }
    // A single-use decision can already be closed by the synced message.
    attempt.onAccepted?.();
    if (feed.cardSubmissions.get(id) === attempt) forgetCardSubmission(feed, id);
    if ("role" in receipt) reconcileCardSubmission(feed, receipt);
  } catch (error) {
    if (feed.cardSubmissions.get(id) !== attempt) return;
    if (isTerminalDaemonError(error)) {
      forgetCardSubmission(feed, id);
    } else if (error instanceof DaemonError && (error.code === "provider_unconfigured" ||
      error.code === "shell_daemon_certificate_untrusted" || error.code === "desktop_connection_changed" ||
      (error.status !== undefined && error.status >= 400 && error.status < 500 && error.status !== 408))) {
      forgetCardSubmission(feed, id);
      feed.cardResponseFeedback.set(id, { input, problem: error.problem });
    } else {
      attempt.submitting = false;
      const problem = error instanceof DaemonError && error.code !== "shell_daemon_unreachable"
        && error.code !== "shell_daemon_response_invalid" ? error.problem : { code: "desktop_card_response_unconfirmed" } as const;
      feed.cardResponseFeedback.set(id, { input, problem });
    }
  } finally {
    notifyConversationFeed(feed);
  }
}

function appendDraftAttachments(
  current: DraftAttachment[],
  incoming: readonly DraftAttachment[],
): { next: DraftAttachment[]; error?: DisplayProblem } {
  if (current.length + incoming.length > maxAttachments) {
    return {
      next: current,
      error: { code: "attachment_count_exceeded", params: { max_count: maxAttachments }, field: "attachments" },
    };
  }
  return { next: [...current, ...incoming] };
}

function discardUpload(feed: ConversationFeed, file: File) {
  const upload = feed.submission?.uploads.get(file);
  feed.submission?.uploads.delete(file);
  if (feed.drafts && upload?.assetId && !upload.mayBeCommitted) {
    const { scope, botId } = feed.drafts;
    // The daemon also sweeps abandoned stages if the old connection is gone.
    void agentDaemon.cancelUpload(botId, upload.assetId, undefined, scope).catch(() => undefined);
    delete upload.assetId;
  }
}

function cancelSubmission(feed: ConversationFeed) {
  const submission = feed.submission;
  if (!submission) return;
  submission.controller.abort();
  if (feed.submitting) {
    feed.submitting = false;
    if (!feed.draft) feed.draft = submission.text;
    if (submission.posting) {
      feed.failure = { code: "desktop_message_send_unconfirmed" };
    }
  }
  for (const [file, upload] of submission.uploads) {
    if (!upload.mayBeCommitted) discardUpload(feed, file);
  }
}

function createDaemonConversationTransport(scope: ConnectionScope): ConversationTransport {
  return {
    verifyConnection: signal => probePairedDaemonProtocol(signal, scope),
    conversation: (botId, signal) => agentDaemon.conversation(botId, signal, scope),
    timelinePage: (botId, before, limit, signal) => agentDaemon.timelinePage(botId, before, limit, signal, scope),
    follow: (botId, cursor, signal, connected, received) => followConversation(botId, cursor, signal, connected, received, scope),
    send: (botId, text, selected, submission) => agentDaemon.send(botId, text, selected, scope, submission),
    retry: (botId, messageId) => agentDaemon.retry(botId, messageId, scope),
    respondApproval: (botId, approval, decision) => agentDaemon.respondApproval(botId, approval, decision, scope),
    respondToCard: (botId, response) => agentDaemon.respondToCard(botId, response, scope),
  };
}

export function useConversationSession(
  botId: string,
  feed: ConversationFeed,
  options: {
    onMissing: (botId: string, problem?: DisplayProblem) => void;
    onScheduledTasksChanged?: (botId: string) => void;
    onBotChanged?: ((bot: AgentBot, source: "snapshot" | "event") => void) | undefined;
    cache?: CachedConversationTimeline | undefined;
    target?: { messageId: string } | undefined;
    reconnectDelayMs?: number;
    providerMissing?: boolean;
  } & ({ transport: ConversationTransport; scope?: ConnectionScope } | { transport?: undefined; scope: ConnectionScope }),
) {
  const { onMissing, onScheduledTasksChanged, onBotChanged, cache, target, reconnectDelayMs } = options;
  const [reloadCount, setReloadCount] = useState(0);
  const [connectionProblem, setConnectionProblem] = useState<DisplayProblem>();
  const { transport, scope } = options;
  const source = useMemo(() => ({ botId, feed, scope, transport: transport ?? createDaemonConversationTransport(scope) }),
    [botId, feed, scope, transport]);
  const activeTransport = source.transport;
  const [stream, setStream] = useState<"connecting" | "offline" | { source: typeof source; activity: ConversationActivity }>("connecting");
  const activity = typeof stream === "object" && stream.source === source ? stream.activity : undefined;
  const connection: ConversationConnection = typeof stream === "string" ? stream : activity ? "connected" : "connecting";

  const subscribe = useCallback((listener: () => void) => {
    feed.listeners.add(listener);
    return () => { feed.listeners.delete(listener); };
  }, [feed]);
  const getVersion = useCallback(() => feed.version, [feed]);
  useSyncExternalStore(subscribe, getVersion, getVersion);

  const notify = useCallback(() => notifyConversationFeed(feed), [feed]);

  // Drafts belong to a single Bot and pairing, independently of stream reconnects.
  useLayoutEffect(() => {
    const previous = feed.drafts;
    if (previous && (previous.botId !== botId || previous.scope.expectedOrigin !== scope?.expectedOrigin ||
      previous.scope.connectionGeneration !== scope?.connectionGeneration)) {
      feed.draft = "";
      feed.attachments = [];
      feed.failure = "";
      delete feed.submission;
      notify();
    }
    if (scope) feed.drafts = { scope, botId };
    return () => cancelSubmission(feed);
  }, [botId, feed, notify, scope?.expectedOrigin, scope?.connectionGeneration]);

  useLayoutEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    const supportsChatWait = () => scope && daemonSupportsProtocol(scope, 19);
    let live: ConversationActivity | undefined;
    const unsubscribe = subscribeDaemonHealthProtocol(() => {
      if (live?.chatWait && !supportsChatWait()) {
        live.chatWait = null;
        notify();
      }
    });
    setStream("connecting");

    void followWithReconnect(async () => {
    await activeTransport.verifyConnection?.(signal);
    if (signal.aborted) return;
    const result = await activeTransport.conversation(botId, signal);
    if (signal.aborted) return;
    reconcileConversationSnapshot(feed, result, cache);
    onBotChanged?.(result.bot, "snapshot");
    notify();
    let latest = result.items.at(-1)?.position ?? "0";
    const recordItem = cache && ((item: WireTimelineItem) => {
      void cache.saveLive(latest, item);
      if (BigInt(item.position) > BigInt(latest)) latest = item.position;
    });
    let following = true;
    await activeTransport.follow(
      botId,
      result.cursor,
      signal,
      () => {
        if (signal.aborted || !following) return;
        live = new ConversationActivity(feed, supportsChatWait() ? result.chatWait : null);
        setConnectionProblem(undefined);
        setStream({ source, activity: live });
        onScheduledTasksChanged?.(botId);
      },
      frame => {
        if (signal.aborted || !following) return;
        if (frame.event === "chat_wait" && !supportsChatWait()) return;
        if (frame.event === "scheduled_tasks") onScheduledTasksChanged?.(botId);
        if (applyConversationFrame(feed, frame, recordItem, live)) {
          // Check requests at completion, before a later delivery in the same render can close them.
          const completed = live?.observe(frame);
          if (completed && live?.pose(selectUserInput(feed).attention) === "idle") {
            live.cue = { kind: "done", id: completed };
          }
          if (frame.event === "bot" && feed.bot) onBotChanged?.(feed.bot, "event");
          notify();
        }
      },
    ).finally(() => {
      following = false;
      live = undefined;
      if (!signal.aborted) setStream("offline");
    });
    }, signal, {
      ...(reconnectDelayMs !== undefined && { delayMs: reconnectDelayMs }),
      onError: error => {
        if (error instanceof DaemonError && error.code === "bot_not_found") {
          onMissing(botId, error.problem);
          return "stop";
        }
        setConnectionProblem(problemFromError(error));
      },
      onOffline: () => setStream("offline"),
    });
    return () => {
      unsubscribe();
      controller.abort();
      feed.timelineRequest?.controller.abort();
    };
  }, [activeTransport, botId, cache, feed, notify, onBotChanged, onMissing, onScheduledTasksChanged, reconnectDelayMs, reloadCount, scope, source]);

  const reloadConversation = useCallback(() => {
    setStream("connecting");
    setReloadCount(count => count + 1);
  }, [feed]);

  const loadEarlier = useCallback(() => {
    if (connection !== "connected") return;
    void loadEarlierTimelinePage(feed, (before, limit, signal) => activeTransport.timelinePage(botId, before, limit, signal), cache);
  }, [activeTransport, botId, cache, connection, feed]);

  const timeline = selectConversationTimeline(feed, "page", activity?.arrivals);
  // Keep first deliveries through batched updates, even when work settles immediately.
  useLayoutEffect(() => { activity?.arrivals.clear(); });
  const pending = selectConversationTimeline(feed, "pending");
  // A revisited Bot may still have the target in its old feed until the snapshot replaces it.
  const targetAnchor = target && [...timeline, ...pending].some(part =>
    (connection === "connected" && part.kind === "message" && String(part.message.id) === target.messageId) ||
    (connection === "connected" && part.kind === "collaboration" && `collaboration-${part.collaboration.id}` === target.messageId) ||
    (part.kind === "credential_request" && `credential-request-${part.request.id}` === target.messageId))
    ? target.messageId : undefined;
  const { before, timelineError, timelineRequest } = feed;
  useEffect(() => {
    if (target && !targetAnchor && before !== undefined && !timelineRequest && !timelineError) loadEarlier();
  }, [before, loadEarlier, target, targetAnchor, timelineError, timelineRequest]);

  const composerDisabled = connection !== "connected" || feed.submitting;

  const setDraft = useCallback((value: string) => {
    feed.draft = value;
    notify();
  }, [feed, notify]);

  const attach = useCallback((items: DraftAttachment[]) => {
    if (composerDisabled || !items.length) return;
    const result = appendDraftAttachments(feed.attachments, items);
    feed.attachments = result.next;
    feed.failure = result.error ?? "";
    notify();
  }, [composerDisabled, feed, notify]);

  const removeAttachment = useCallback((index: number) => {
    const removed = feed.attachments[index];
    if (!removed || feed.submitting) return;
    feed.attachments = feed.attachments.filter((_, position) => position !== index);
    if (removed instanceof File && !feed.attachments.includes(removed)) discardUpload(feed, removed);
    // Release the old selection, including any File the user just removed.
    if (feed.submission) feed.submission.attachments = [];
    feed.failure = "";
    notify();
  }, [feed, notify]);

  const cancelSend = useCallback(() => {
    if (!feed.submitting) return;
    cancelSubmission(feed);
    notify();
  }, [feed, notify]);

  const send = useCallback(async (text = feed.draft) => {
    if (!text.trim() || feed.submitting || connection !== "connected") return;
    const previous = feed.submission;
    const submission = feed.submission = {
      text, attachments: feed.attachments, controller: new AbortController(),
      requestId: previous?.text === text && previous.attachments === feed.attachments ? previous.requestId : crypto.randomUUID(),
      uploads: previous?.uploads ?? new Map(),
    };
    feed.submitting = true;
    feed.draft = "";
    feed.failure = "";
    notify();
    try {
      await activeTransport.send(botId, text, submission.attachments, submission);
      if (submission.controller.signal.aborted) return;
      delete feed.submission;
      feed.attachments = [];
    } catch (error) {
      if (submission.controller.signal.aborted) return;
      if (!feed.draft) feed.draft = text;
      if (!(error instanceof ProtocolMismatch)) feed.failure = problemFromError(error);
    } finally {
      if (!submission.controller.signal.aborted) {
        feed.submitting = false;
        notify();
      }
    }
  }, [activeTransport, botId, connection, feed, notify]);

  const retry = useCallback(async (messageId: number) => {
    if (connection !== "connected") return;
    feed.failure = "";
    notify();
    try {
      await activeTransport.retry(botId, messageId);
    } catch (error) {
      if (!(error instanceof ProtocolMismatch)) feed.failure = problemFromError(error);
      notify();
    }
  }, [activeTransport, botId, connection, feed, notify]);

  const respondApproval = useCallback(async (id: string, decision: ApprovalDecision) => {
    if (connection !== "connected" || feed.approvals.get(id)?.status !== "pending" || !activeTransport.respondApproval) return false;
    feed.failure = "";
    notify();
    try {
      await activeTransport.respondApproval(botId, id, decision);
      return true;
    } catch (error) {
      if (!(error instanceof ProtocolMismatch)) feed.failure = problemFromError(error);
      notify();
      return false;
    }
  }, [activeTransport, botId, connection, feed, notify]);

  const respondToCard = useCallback(async (input: CardResponseInput, onAccepted?: OnAccepted) => {
    const submit = activeTransport.respondToCard;
    if (connection !== "connected" || feed.submitting || !submit) return;
    await submitCardResponse(feed, input, request => submit(botId, request), onAccepted);
  }, [activeTransport, botId, connection, feed]);

  const { waitingForUser, attention } = selectUserInput(feed, timeline, pending);
  const chatWait = activity?.caughtUp && !options.providerMissing ? activity.chatWait : null;
  const pose = activity?.pose(attention, options.providerMissing) ?? "unknown";
  const cue = activity?.cue;
  const avatar = useMemo<AvatarFrame>(() => pose === "idle" && cue ? { pose, cue } : { pose }, [pose, cue]);
  // The engine owns the gesture duration. A later mount must only see the sustained pose.
  useEffect(() => {
    if (!activity || !cue || activity.cue !== cue) return;
    activity.cue = undefined;
    notify();
  }, [activity, cue, notify]);
  return {
    avatar,
    bot: feed.bot,
    timeline,
    targetAnchor,
    isCurrentCollaboration: (card: Collaboration) => connection === "connected" && feed.bot?.id === botId &&
      feed.collaborations.get(card.id)?.collaboration === card,
    loadingEarlier: Boolean(timelineRequest),
    loadEarlier,
    work: feed.work,
    activityStatus: feed.activityStatus,
    chatWait: chatWait && !workNeedsProvider(feed.work.get(chatWait.latestMessageId)) ? chatWait : null,
    pending,
    waitingForUser,
    connection,
    connectionProblem,
    submitting: feed.submitting,
    cardSubmissions: feed.cardSubmissions,
    cardResponseFeedback: feed.cardResponseFeedback,
    reloadConversation,
    hasHistory: feed.bot !== undefined,
    composerDisabled,
    draft: feed.draft,
    attachments: feed.attachments,
    error: feed.failure || feed.timelineError,
    turnError: feed.error,
    setDraft,
    attach,
    removeAttachment,
    cancelSend,
    send,
    retry,
    respondApproval,
    respondToCard,
  };
}
