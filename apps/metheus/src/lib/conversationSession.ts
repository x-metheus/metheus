import { useCallback, useEffect, useState, useSyncExternalStore } from "react";
import { maxAttachments, type DraftAttachment } from "./agentAttachments.ts";
import {
  agentDaemon,
  DaemonError,
  followConversation,
  MessageSendUnconfirmed,
  probePairedDaemonProtocol,
  workNeedsProvider,
  type ActivityStatus,
  type AgentBot,
  type AgentMessage,
  type AgentWork,
  type ApprovalDecision,
  type BotApproval,
  type BotQuestion,
  type CardOutcome,
  type CardState,
  type CardResponseInput,
  type CardResponseRequest,
  type ConversationFrame,
  type ConversationItem,
  type ConversationSnapshot,
  type ConversationTimelinePage,
  type ReplyCard,
  type ToolProgress,
} from "./agentDaemon.ts";
import { isInteractiveCard } from "./botCardGraph.ts";
import { upsertCredentialRequest, type CredentialRequest } from "./credentialRequests.ts";
import { waitFor } from "./daemonIpc.ts";
import { ProtocolMismatch } from "./daemonProtocol.ts";
import type { ConnectionScope } from "./generated/bindings.ts";
import type { ProblemBody } from "./generated/bindings.ts";
import type { DisplayProblem } from "./i18n/problems/types.ts";
import { decodeProblem, isRetryableInfrastructure, problemFromError } from "./problems.ts";
import type { CachedConversationTimeline } from "./timelineCache.ts";

export type ConversationConnection = "connecting" | "connected" | "offline";
export type TraceStatus = "running" | "error" | "pending" | undefined;

export interface ConversationCard<T extends ReplyCard = ReplyCard> {
  card: T;
  messageId: number;
  outcome: T extends BotQuestion ? CardOutcome : CardOutcome | undefined;
}

export type ConversationQuestion = ConversationCard<BotQuestion>;

export interface CardResponseFeedback {
  input: CardResponseInput;
  problem: DisplayProblem;
}

export interface CardControls {
  disabled: boolean;
  attempt: CardResponseInput | undefined;
  feedback?: CardResponseFeedback | undefined;
  reload?: () => void;
  respond: (input: CardResponseInput) => Promise<void>;
}

const timelinePageSize = 30;

type ConversationTimelinePart =
  | { kind: "message"; message: AgentMessage; cards?: ConversationCard[] }
  | { kind: "response-work"; work: AgentWork }
  | { kind: "tools"; tools: ToolProgress[] }
  | { kind: "approval"; approval: BotApproval }
  | { kind: "credential_request"; request: CredentialRequest };

type ItemPlacement = { position: bigint; outsidePage?: true; pageBefore?: string };
type FetchTimelinePage = (before: string, limit: number, signal: AbortSignal) => Promise<ConversationTimelinePage>;
type TimelineRequest = { controller: AbortController; items: Map<string, ConversationItem> };
type ProvisionalReply = ConversationSnapshot["provisional"][number];
const replyKey = ({ turnId, segment }: ProvisionalReply) => `${turnId}:${segment}`;

export interface ConversationFeed {
  cursor: string;
  bot?: AgentBot;
  messages: Map<number, AgentMessage>;
  placements: Map<number | string, ItemPlacement>;
  before?: string;
  timelineRequest?: TimelineRequest;
  timelineError?: DisplayProblem;
  cardOutcomes: Map<number, CardState[]>;
  work: Map<number, AgentWork>;
  tools: Map<string, ToolProgress>;
  approvals: Map<string, BotApproval>;
  credentialRequests: Map<string, CredentialRequest>;
  provisional: Map<string, ProvisionalReply>;
  closedSegments: Map<string, number>;
  activityStatus: ActivityStatus | null;
  nativeDesktopConsentPending: boolean;
  settledTurns: Set<string>;
  error: { problem: ProblemBody; messageId?: number } | undefined;
  draft: string;
  attachments: DraftAttachment[];
  failure: "" | DisplayProblem;
  submitting: boolean;
  cardSubmission?: { request: CardResponseRequest; submitting: boolean };
  cardResponseFeedback?: CardResponseFeedback;
  version: number;
  listeners: Set<() => void>;
}

export interface ConversationTransport {
  verifyConnection?: (signal: AbortSignal) => Promise<true>;
  conversation: (botId: string, signal?: AbortSignal) => Promise<ConversationSnapshot>;
  timelinePage: (botId: string, before: string, limit: number, signal: AbortSignal) => Promise<ConversationTimelinePage>;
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
  ) => Promise<void>;
  retry: (botId: string, messageId: number) => Promise<void>;
  retryTool?: (botId: string, call: string) => Promise<void>;
  respondApproval?: (botId: string, approval: string, decision: ApprovalDecision) => Promise<void>;
  respondToCard?: (botId: string, request: CardResponseRequest) => Promise<AgentMessage>;
}

export function createConversationFeed(): ConversationFeed {
  return {
    cursor: "0",
    messages: new Map(),
    placements: new Map(),
    cardOutcomes: new Map(),
    work: new Map(),
    tools: new Map(),
    approvals: new Map(),
    credentialRequests: new Map(),
    provisional: new Map(),
    closedSegments: new Map(),
    activityStatus: null,
    nativeDesktopConsentPending: false,
    settledTurns: new Set(),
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

function reconcileCardSubmission(feed: ConversationFeed, message: AgentMessage): void {
  if (message.role !== "user") return;
  if (feed.cardSubmission && message.id > feed.cardSubmission.request.card.messageId) delete feed.cardSubmission;
  if (feed.cardResponseFeedback && message.id > feed.cardResponseFeedback.input.card.messageId) delete feed.cardResponseFeedback;
}

/** Merge a paired-client update and report whether the request is still pending. */
export function receiveCredentialRequest(feeds: Map<string, ConversationFeed>, request: CredentialRequest): boolean {
  const feed = conversationFeed(feeds, request.bot);
  if (upsertCredentialRequest(feed.credentialRequests, request)) notifyConversationFeed(feed);
  return feed.credentialRequests.get(request.id)?.status === "pending";
}

function removeProvisionalText(feed: ConversationFeed, turnId: string, through: number): boolean {
  let changed = false;
  for (const [key, reply] of feed.provisional) {
    if (reply.turnId === turnId && reply.segment <= through) {
      changed = feed.provisional.delete(key) || changed;
    }
  }
  return changed;
}

function closeReplySegment(feed: ConversationFeed, turnId: string, segment: number): boolean {
  if (feed.settledTurns.has(turnId)) return false;
  const closed = Math.max(feed.closedSegments.get(turnId) ?? -1, segment);
  feed.closedSegments.set(turnId, closed);
  return removeProvisionalText(feed, turnId, closed);
}

function settleProvisionalReply(feed: ConversationFeed, data: unknown): boolean {
  if (!data || typeof data !== "object" || !("turnId" in data) || typeof data.turnId !== "string") return false;
  const { turnId } = data;
  if ("interim" in data && data.interim === true) {
    return "segment" in data && typeof data.segment === "number" && closeReplySegment(feed, turnId, data.segment);
  }
  feed.settledTurns.add(turnId);
  feed.closedSegments.delete(turnId);
  return removeProvisionalText(feed, turnId, Infinity);
}

export function applyConversationFrame(
  feed: ConversationFeed, frame: ConversationFrame, recordItem?: (item: ConversationItem) => void,
): boolean {
  if (frame.id === undefined) {
    if (frame.event === "error") {
      const problem = decodeProblem(frame.data);
      if (problem?.code !== "turn_result_unsaved") return false;
      // A storage failure can have no durable item to restore or retry.
      settleProvisionalReply(feed, frame.data);
      feed.error = { problem };
      return true;
    }
    if (frame.event === "activity_status") {
      const status = frame.data;
      if (status !== null && status.text === null && feed.activityStatus?.turnId !== status.turnId) return false;
      feed.activityStatus = status !== null && status.text !== null ? { turnId: status.turnId, text: status.text } : null;
      return true;
    }
    if (frame.event === "native_desktop_consent") {
      feed.nativeDesktopConsentPending = frame.data;
      return true;
    }
    const { turnId, segment } = frame.data;
    if (frame.event === "fragment_discarded") return closeReplySegment(feed, turnId, segment);
    if (feed.settledTurns.has(turnId) || segment <= (feed.closedSegments.get(turnId) ?? -1)) return false;
    const key = replyKey(frame.data);
    const previous = frame.event === "fragment" ? feed.provisional.get(key)?.text ?? "" : "";
    feed.provisional.set(key, { ...frame.data, text: previous + frame.data.text });
    if (feed.error?.messageId === undefined) feed.error = undefined;
    return true;
  }
  if (BigInt(frame.id) <= BigInt(feed.cursor)) return false;
  feed.cursor = frame.id;
  switch (frame.event) {
    case "item": {
      const item = frame.data as ConversationItem;
      recordItem?.(item);
      const clearedError = feed.error?.messageId !== undefined && item.kind === "message" && item.message.id === feed.error.messageId
        && (!item.work || !getWorkNoticeProblem(item.work) || workNeedsProvider(item.work));
      if (clearedError) feed.error = undefined;
      const outsidePage = feed.before !== undefined && BigInt(item.position) < BigInt(feed.before);
      if (outsidePage) feed.timelineRequest?.items.set(item.position, item);
      // Updates for an unsettled item outside the page keep it in the pending area.
      // A settled item outside the page will be shown in its place when paged in.
      if (outsidePage && item.settled && !feed.placements.has(timelineItemId(item))) return clearedError;
      placeTimelineItem(feed, item, outsidePage ? { outsidePage: true } : {});
      return true;
    }
    case "bot":
      feed.bot = frame.data as AgentBot;
      return true;
    case "committed": {
      const cleared = settleProvisionalReply(feed, frame.data);
      if ((frame.data as { background?: true }).background) return cleared;
      if (feed.error?.messageId === undefined) feed.error = undefined;
      return true;
    }
    case "settled":
      return settleProvisionalReply(feed, frame.data);
    case "error": {
      const cleared = settleProvisionalReply(feed, frame.data);
      const body = frame.data && typeof frame.data === "object" ? frame.data as Record<string, unknown> : undefined;
      const problem = decodeProblem(body);
      if (!problem || !isRetryableInfrastructure(problem)) return cleared;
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

export function getWorkNoticeProblem(work: AgentWork): DisplayProblem | undefined {
  if (work.status === "queued" && work.reason === "provider_unconfigured") return { code: "provider_unconfigured" };
  if (work.status !== "interrupted" && work.status !== "failed") return;
  if (work.problem) return isRetryableInfrastructure(work.problem) ? work.problem : undefined;
  if (work.status === "interrupted") return { code: "turn_daemon_interrupted" };
}

function timelineItemId(item: ConversationItem): number | string {
  switch (item.kind) {
    case "message": return item.message.id;
    case "tool": return item.tool.id;
    case "approval": return item.approval.id;
    case "credential_request": return item.credentialRequest.id;
  }
}

function placeTimelineItem(
  feed: ConversationFeed,
  item: ConversationItem,
  { outsidePage, pageBefore }: Pick<ItemPlacement, "outsidePage" | "pageBefore"> = {},
): void {
  switch (item.kind) {
    case "message": {
      const id = item.message.id;
      feed.messages.set(id, item.message);
      if (item.work) feed.work.set(id, item.work);
      // Events and cached pages from protocol 4 carry question states under `questions`.
      const { questions } = item as typeof item & { questions?: CardState[] };
      const states = item.cardStates ?? questions;
      if (states) feed.cardOutcomes.set(id, states);
      reconcileCardSubmission(feed, item.message);
      break;
    }
    case "tool":
      feed.tools.set(item.tool.id, item.tool);
      break;
    case "approval":
      feed.approvals.set(item.approval.id, item.approval);
      break;
    case "credential_request":
      upsertCredentialRequest(feed.credentialRequests, item.credentialRequest);
      break;
  }
  const id = timelineItemId(item);
  const page = pageBefore ?? feed.placements.get(id)?.pageBefore;
  feed.placements.set(id, {
    position: BigInt(item.position),
    ...(outsidePage && { outsidePage }), ...(page !== undefined && { pageBefore: page }),
  });
}

export function reconcileConversationSnapshot(
  feed: ConversationFeed, snapshot: ConversationSnapshot, cache?: CachedConversationTimeline,
): void {
  feed.timelineRequest?.controller.abort();
  void cache?.saveSnapshot(snapshot);
  delete feed.timelineRequest;
  delete feed.timelineError;
  const oldest = snapshot.items[0]?.position;
  if (snapshot.hasEarlier && oldest !== undefined) feed.before = oldest;
  else delete feed.before;
  feed.messages.clear();
  feed.placements.clear();
  feed.cardOutcomes.clear();
  feed.work.clear();
  feed.tools.clear();
  feed.approvals.clear();
  feed.provisional = new Map(snapshot.provisional.map(reply => [replyKey(reply), reply]));
  feed.closedSegments.clear();
  feed.activityStatus = snapshot.activityStatus;
  feed.nativeDesktopConsentPending = snapshot.nativeDesktopConsentPending;
  feed.settledTurns.clear();
  if (feed.error?.problem.code !== "turn_result_unsaved") feed.error = undefined;

  feed.bot = snapshot.bot;
  feed.cursor = snapshot.cursor;
  for (const work of snapshot.work) feed.work.set(work.messageId, work);
  for (const item of snapshot.items) placeTimelineItem(feed, item);
  for (const item of snapshot.unsettled) placeTimelineItem(feed, item, { outsidePage: true });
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
    const items = page.items.map(item => request.items.get(item.position) ?? item);
    if (!cached) void cache?.savePage(before, { ...page, items });
    for (const item of items) placeTimelineItem(feed, item, { pageBefore: before });
    if (page.hasEarlier && items[0]) feed.before = items[0].position;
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

export function selectConversationTimeline(feed: ConversationFeed, area: "page" | "pending" = "page"): ConversationTimelinePart[] {
  if (!feed.placements.size) return [];
  const entries: { placement: ItemPlacement; part: ConversationTimelinePart }[] = [];
  function add(key: string | number, part: ConversationTimelinePart, pending: boolean) {
    const placement = feed.placements.get(key);
    if (!placement) return;
    if (area === "page" ? !placement.outsidePage : placement.outsidePage && pending) {
      entries.push({ placement, part });
    }
  }

  const messages = selectOrderedMessages(feed);
  const nextUser = messages.filter(message => message.role === "user");
  let userIndex = 0;
  for (const message of messages) {
    const work = feed.work.get(message.id);
    const pendingWork = work !== undefined && work.status !== "completed" && work.status !== "failed";
    if (message.cardResponse) {
      if (work && getWorkNoticeProblem(work)) add(message.id, { kind: "response-work", work }, pendingWork);
      continue;
    }
    while (nextUser[userIndex] && nextUser[userIndex]!.id <= message.id) userIndex++;
    const following = nextUser[userIndex];
    const saved = feed.cardOutcomes.get(message.id);
    const cards = message.cards?.map((card): ConversationCard => {
      const savedOutcome = saved?.find(state => state.cardId === card.id)?.outcome;
      const response = following?.cardResponse;
      const answered = response?.card.messageId === message.id && response.card.cardId === card.id ? response : undefined;
      let outcome = savedOutcome ?? answered ?? (isInteractiveCard(card) ? "pending" : undefined);
      if (outcome === "pending" && following) outcome = answered ?? "skipped";
      return { card, messageId: message.id, outcome };
    });
    add(message.id, cards?.length ? { kind: "message", message, cards } : { kind: "message", message },
      pendingWork || Boolean(cards?.some(card => card.outcome === "pending")));
  }
  for (const approval of feed.approvals.values()) {
    add(approval.id, { kind: "approval", approval }, approval.status === "pending");
  }
  for (const request of feed.credentialRequests.values()) {
    add(request.id, { kind: "credential_request", request }, request.status === "pending");
  }
  const retried = new Set([...feed.tools.values()].map(tool => tool.retryOf));
  for (const tool of feed.tools.values()) {
    const visible = { ...tool };
    if (retried.has(tool.id)) delete visible.retry;
    add(tool.id, { kind: "tools", tools: [visible] }, tool.status === "running");
  }

  entries.sort(({ placement: a }, { placement: b }) =>
    a.position < b.position ? -1 : a.position > b.position ? 1 : 0,
  );
  const parts: ConversationTimelinePart[] = [];
  let previousPage: string | undefined;
  for (const { placement, part } of entries) {
    const previous = parts.at(-1);
    // Keep the first tool group on the current page mounted when older rows are prepended.
    if (part.kind === "tools" && previous?.kind === "tools" && placement.pageBefore === previousPage) {
      previous.tools.push(...part.tools);
    } else parts.push(part);
    previousPage = placement.pageBefore;
  }
  return parts;
}

export async function submitCardResponse(
  feed: ConversationFeed,
  input: CardResponseInput,
  submit: (request: CardResponseRequest) => Promise<AgentMessage>,
): Promise<void> {
  const { card } = input;
  const previous = feed.cardSubmission;
  if (previous && (previous.submitting || previous.request.card.cardId !== card.cardId ||
    previous.request.card.messageId !== card.messageId ||
    JSON.stringify(previous.request.answers ?? previous.request.selection ?? previous.request.action) !==
      JSON.stringify(input.answers ?? input.selection ?? input.action))) return;
  for (const message of feed.messages.values()) {
    if (message.role === "user" && message.id > card.messageId) return;
  }

  const attempt = { request: previous?.request ?? { ...input, requestId: crypto.randomUUID() }, submitting: true };
  feed.cardSubmission = attempt;
  delete feed.cardResponseFeedback;
  notifyConversationFeed(feed);
  try {
    const message = await submit(attempt.request);
    if (!feed.messages.has(message.id)) feed.messages.set(message.id, message);
    reconcileCardSubmission(feed, message);
  } catch (error) {
    if (feed.cardSubmission !== attempt) return;
    const daemonError = error instanceof DaemonError ? error : undefined;
    if (error instanceof ProtocolMismatch || daemonError?.status === 401) {
      delete feed.cardSubmission;
    } else if (error instanceof DaemonError && (error.code === "provider_unconfigured" ||
      error.code === "shell_daemon_certificate_untrusted" || error.code === "desktop_connection_changed" ||
      (error.status !== undefined && error.status >= 400 && error.status < 500 && error.status !== 408))) {
      delete feed.cardSubmission;
      feed.cardResponseFeedback = { input, problem: error.problem };
    } else {
      attempt.submitting = false;
      const problem = error instanceof DaemonError && error.code !== "shell_daemon_unreachable"
        && error.code !== "shell_daemon_response_invalid" ? error.problem : { code: "desktop_card_response_unconfirmed" } as const;
      feed.cardResponseFeedback = { input, problem };
    }
  } finally {
    notifyConversationFeed(feed);
  }
}

export function mapToolStatusToTrace(status: ToolProgress["status"]): TraceStatus {
  switch (status) {
    case "running":
      return "running";
    case "failed":
    case "interrupted":
      return "error";
    case "cancelled":
    case "completed":
      return undefined;
  }
}

function appendDraftAttachments(
  current: readonly DraftAttachment[],
  incoming: readonly DraftAttachment[],
): { next: DraftAttachment[]; error?: DisplayProblem } {
  if (!incoming.length) return { next: [...current] };
  if (current.length + incoming.length > maxAttachments) {
    return {
      next: [...current],
      error: { code: "attachment_count_exceeded", params: { max_count: maxAttachments }, field: "attachments" },
    };
  }
  return { next: [...current, ...incoming] };
}

function createDaemonConversationTransport(scope?: ConnectionScope): ConversationTransport {
  return {
    verifyConnection: signal => probePairedDaemonProtocol(signal, scope),
    conversation: (botId, signal) => agentDaemon.conversation(botId, signal, scope),
    timelinePage: (botId, before, limit, signal) => agentDaemon.timelinePage(botId, before, limit, signal, scope),
    follow: (botId, cursor, signal, connected, received) => followConversation(botId, cursor, signal, connected, received, scope),
    send: (botId, text, selected) => agentDaemon.send(botId, text, selected, scope),
    retry: (botId, messageId) => agentDaemon.retry(botId, messageId, scope),
    retryTool: (botId, call) => agentDaemon.retryTool(botId, call, scope),
    respondApproval: (botId, approval, decision) => agentDaemon.respondApproval(botId, approval, decision, scope),
    respondToCard: (botId, response) => agentDaemon.respondToCard(botId, response, scope),
  };
}

export function useConversationSession(
  botId: string,
  feed: ConversationFeed,
  {
    onMissing,
    onScheduledTasksChanged,
    onBotChanged,
    transport,
    scope,
    cache,
    target,
    reconnectDelayMs = 1000,
  }: {
    onMissing: (botId: string, problem?: DisplayProblem) => void;
    onScheduledTasksChanged?: (botId: string) => void;
    onBotChanged?: ((bot: AgentBot) => void) | undefined;
    transport?: ConversationTransport;
    scope?: ConnectionScope | undefined;
    cache?: CachedConversationTimeline | undefined;
    target?: { messageId: string } | undefined;
    reconnectDelayMs?: number;
  },
) {
  const [connection, setConnection] = useState<ConversationConnection>("connecting");
  const [reloadCount, setReloadCount] = useState(0);
  const [connectionProblem, setConnectionProblem] = useState<DisplayProblem>();
  const [defaultTransport] = useState(() => transport ?? createDaemonConversationTransport(scope));
  const activeTransport = transport ?? defaultTransport;

  const subscribe = useCallback((listener: () => void) => {
    feed.listeners.add(listener);
    return () => { feed.listeners.delete(listener); };
  }, [feed]);
  const getVersion = useCallback(() => feed.version, [feed]);
  useSyncExternalStore(subscribe, getVersion, getVersion);

  const notify = useCallback(() => notifyConversationFeed(feed), [feed]);

  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;

    async function connect() {
      while (!signal.aborted) {
        try {
          await activeTransport.verifyConnection?.(signal);
          if (signal.aborted) return;
          const result = await activeTransport.conversation(botId, signal);
          if (signal.aborted) return;
          reconcileConversationSnapshot(feed, result, cache);
          onBotChanged?.(result.bot);
          notify();
          let latest = result.items.at(-1)?.position ?? "0";
          const recordItem = cache && ((item: ConversationItem) => {
            void cache.saveLive(latest, item);
            if (BigInt(item.position) > BigInt(latest)) latest = item.position;
          });
          await activeTransport.follow(
            botId,
            result.cursor,
            signal,
            () => {
              if (signal.aborted) return;
              setConnectionProblem(undefined);
              setConnection("connected");
              onScheduledTasksChanged?.(botId);
            },
            frame => {
              if (signal.aborted) return;
              if (frame.event === "scheduled_tasks") onScheduledTasksChanged?.(botId);
              if (applyConversationFrame(feed, frame, recordItem)) {
                if (frame.event === "bot" && feed.bot) onBotChanged?.(feed.bot);
                notify();
              }
            },
          );
        } catch (error) {
          if (signal.aborted) return;
          if (error instanceof ProtocolMismatch || (error instanceof DaemonError && error.status === 401)) return;
          if (error instanceof DaemonError && error.code === "desktop_connection_changed") {
            setConnection("offline");
            return;
          }
          if (error instanceof DaemonError && error.code === "bot_not_found") {
            onMissing(botId, error.problem);
            return;
          }
          setConnectionProblem(problemFromError(error));
        }
        if (signal.aborted) return;
        setConnection("offline");
        await waitFor(reconnectDelayMs, signal);
      }
    }

    void connect();
    return () => {
      controller.abort();
      feed.timelineRequest?.controller.abort();
    };
  }, [activeTransport, botId, cache, feed, notify, onBotChanged, onMissing, onScheduledTasksChanged, reconnectDelayMs, reloadCount]);

  const reloadConversation = useCallback(() => {
    delete feed.cardResponseFeedback;
    setConnection("connecting");
    setReloadCount(count => count + 1);
  }, [feed]);

  const loadEarlier = useCallback(() => {
    if (connection !== "connected") return;
    void loadEarlierTimelinePage(feed, (before, limit, signal) => activeTransport.timelinePage(botId, before, limit, signal), cache);
  }, [activeTransport, botId, cache, connection, feed]);

  const timeline = selectConversationTimeline(feed);
  const pending = selectConversationTimeline(feed, "pending");
  const targetPart = target && [...timeline, ...pending].find(part => {
    if (part.kind === "tools") return part.tools.some(tool => `tool-${tool.id}` === target.messageId);
    return part.kind === "credential_request" && `credential-request-${part.request.id}` === target.messageId;
  });
  const targetAnchor = targetPart?.kind === "tools" ? `tools-${targetPart.tools[0]?.id}` : targetPart && target.messageId;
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
    feed.attachments = feed.attachments.filter((_, position) => position !== index);
    feed.failure = "";
    notify();
  }, [feed, notify]);

  const send = useCallback(async (text = feed.draft) => {
    if (!text.trim() || feed.submitting || connection !== "connected") return;
    const selectedAttachments = [...feed.attachments];
    feed.submitting = true;
    feed.draft = "";
    feed.failure = "";
    notify();
    try {
      await activeTransport.send(botId, text, selectedAttachments);
      feed.attachments = [];
    } catch (error) {
      if (error instanceof MessageSendUnconfirmed) {
        feed.attachments = [];
      } else if (!feed.draft) {
        feed.draft = text;
      }
      if (!(error instanceof ProtocolMismatch)) feed.failure = problemFromError(error);
    } finally {
      feed.submitting = false;
      notify();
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

  const retryTool = useCallback(async (tool: ToolProgress) => {
    if (connection !== "connected" || !tool.retry || !activeTransport.retryTool) return;
    feed.failure = "";
    notify();
    try {
      await activeTransport.retryTool(botId, tool.id);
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

  const respondToCard = useCallback(async (input: CardResponseInput) => {
    const submit = activeTransport.respondToCard;
    if (connection !== "connected" || feed.submitting || !submit) return;
    await submitCardResponse(feed, input, request => submit(botId, request));
  }, [activeTransport, botId, connection, feed]);

  return {
    bot: feed.bot,
    timeline,
    targetAnchor,
    loadingEarlier: Boolean(timelineRequest),
    loadEarlier,
    work: feed.work,
    provisional: new Map([...feed.provisional].map(([key, reply]) => [key, reply.text])),
    activityStatus: feed.activityStatus,
    pending,
    waitingForUser: feed.nativeDesktopConsentPending ||
      [...feed.approvals.values()].some(approval => approval.status === "pending") ||
      [...feed.credentialRequests.values()].some(request => request.status === "pending" && feed.placements.has(request.id)),
    connection,
    connectionProblem,
    submitting: feed.submitting,
    cardSubmission: feed.cardSubmission,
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
    send,
    retry,
    retryTool,
    respondApproval,
    respondToCard,
  };
}
