import { useCallback, useEffect, useState, useSyncExternalStore } from "react";
import { maxAttachments, type DraftAttachment } from "./agentAttachments.ts";
import {
  agentDaemon,
  DaemonError,
  followConversation,
  MessageSendUnconfirmed,
  type AgentBot,
  type AgentMessage,
  type AgentWork,
  type ApprovalDecision,
  type BotApproval,
  type BotQuestion,
  type BotQuestionState,
  type CardResponseRequest,
  type CardSelection,
  type ConversationFrame,
  type ConversationItem,
  type ConversationSnapshot,
  type ConversationTimelinePage,
  type QuestionOutcome,
  type SharedMessage,
  type ToolProgress,
} from "./agentDaemon.ts";
import { upsertCredentialRequest, type CredentialRequest } from "./credentialRequests.ts";
import { probeDaemonProtocol, ProtocolMismatch } from "./daemonProtocol.ts";
import { getShell } from "./shell.ts";

export type ConversationConnection = "connecting" | "connected" | "offline";
export type TraceStatus = "running" | "error" | "pending" | undefined;

export interface ConversationQuestion {
  card: BotQuestion;
  messageId: number;
  outcome: QuestionOutcome;
}

const uncertainCardResponse = "Could not confirm the answer. Retry the same choice or check the Conversation.";
const timelinePageSize = 30;

type ConversationTimelinePart =
  | { kind: "message"; message: AgentMessage; questions?: ConversationQuestion[] }
  | { kind: "response-work"; work: AgentWork }
  | { kind: "tools"; tools: ToolProgress[] }
  | { kind: "approval"; approval: BotApproval }
  | { kind: "credential_request"; request: CredentialRequest };

type ItemPlacement = { source: "snapshot" | "live"; position: bigint; outsidePage?: true; pageBefore?: string };
type FetchTimelinePage = (before: string, limit: number, signal: AbortSignal) => Promise<ConversationTimelinePage>;
type TimelineRequest = { controller: AbortController; frames: ConversationFrame[] };

export interface ConversationFeed {
  cursor: string;
  bot?: AgentBot;
  messages: Map<number, AgentMessage>;
  placements: Map<number | string, ItemPlacement>;
  before?: string;
  timelineRequest?: TimelineRequest;
  timelineError?: string;
  questionOutcomes: Map<number, BotQuestionState[]>;
  work: Map<number, AgentWork>;
  tools: Map<string, ToolProgress>;
  approvals: Map<string, BotApproval>;
  credentialRequests: Map<string, CredentialRequest>;
  delta: string;
  error: string;
  draft: string;
  attachments: DraftAttachment[];
  failure: string;
  submitting: boolean;
  cardSubmission?: { request: CardResponseRequest; submitting: boolean };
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
    questionOutcomes: new Map(),
    work: new Map(),
    tools: new Map(),
    approvals: new Map(),
    credentialRequests: new Map(),
    delta: "",
    error: "",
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
  if (feed.cardSubmission && message.role === "user" && message.id > feed.cardSubmission.request.card.messageId) {
    delete feed.cardSubmission;
    if (feed.failure === uncertainCardResponse) feed.failure = "";
  }
}

export function receiveSharedMessage(feeds: Map<string, ConversationFeed>, { botId, message }: SharedMessage): void {
  const feed = conversationFeed(feeds, botId);
  if (feed.messages.has(message.id)) return;
  // An open Conversation gets its ordered items from its snapshot and Bot stream.
  if (!feed.bot) feed.messages.set(message.id, message);
  reconcileCardSubmission(feed, message);
  notifyConversationFeed(feed);
}

/** Merge a paired-client update and report whether the request is still pending. */
export function receiveCredentialRequest(feeds: Map<string, ConversationFeed>, request: CredentialRequest): boolean {
  const feed = conversationFeed(feeds, request.bot);
  if (upsertCredentialRequest(feed.credentialRequests, request)) notifyConversationFeed(feed);
  return feed.credentialRequests.get(request.id)?.status === "pending";
}

export interface FrameEffect {
  needsRefresh: boolean;
  changed: boolean;
}

function placeLiveItem(feed: ConversationFeed, key: string | number, eventId: string): void {
  if (!feed.placements.has(key)) feed.placements.set(key, { source: "live", position: BigInt(eventId) });
}

function applyTransientFrame(feed: ConversationFeed, frame: ConversationFrame): boolean {
  switch (frame.event) {
    case "delta":
      if (typeof frame.data === "string") feed.delta += frame.data;
      feed.error = "";
      return true;
    case "committed":
      if ((frame.data as AgentMessage).background) return false;
      feed.delta = "";
      feed.error = "";
      return true;
    case "work":
      if ((frame.data as AgentWork).status !== "interrupted") return false;
      feed.delta = "";
      return true;
    case "error":
      feed.delta = "";
      feed.error =
        frame.data &&
        typeof frame.data === "object" &&
        "message" in frame.data &&
        typeof frame.data.message === "string"
          ? frame.data.message
          : "The Agent could not complete the reply.";
      return true;
    default:
      return false;
  }
}

function applyItemFrame(feed: ConversationFeed, frame: ConversationFrame): FrameEffect {
  switch (frame.event) {
    case "work": {
      const work = frame.data as AgentWork;
      placeLiveItem(feed, work.messageId, frame.id);
      feed.work.set(work.messageId, work);
      return { needsRefresh: work.status === "queued", changed: true };
    }
    case "message":
    case "committed": {
      const message = frame.data as AgentMessage;
      placeLiveItem(feed, message.id, frame.id);
      feed.messages.set(message.id, message);
      reconcileCardSubmission(feed, message);
      return { needsRefresh: frame.event === "committed", changed: true };
    }
    case "tool": {
      const tool = frame.data as ToolProgress;
      placeLiveItem(feed, tool.id, frame.id);
      feed.tools.set(tool.id, tool);
      return { needsRefresh: false, changed: true };
    }
    case "approval": {
      const approval = frame.data as BotApproval;
      placeLiveItem(feed, approval.id, frame.id);
      feed.approvals.set(approval.id, approval);
      return { needsRefresh: false, changed: true };
    }
    case "credential_request": {
      const request = frame.data as CredentialRequest;
      const placed = !feed.placements.has(request.id);
      placeLiveItem(feed, request.id, frame.id);
      const updated = upsertCredentialRequest(feed.credentialRequests, request);
      return { needsRefresh: false, changed: placed || updated };
    }
    default:
      return { needsRefresh: false, changed: false };
  }
}

export function applyConversationFrame(feed: ConversationFeed, frame: ConversationFrame): FrameEffect {
  feed.cursor = frame.id;
  const effect = applyItemFrame(feed, frame);
  if (effect.changed) feed.timelineRequest?.frames.push(frame);
  return { ...effect, changed: applyTransientFrame(feed, frame) || effect.changed };
}

function placeTimelineItem(
  feed: ConversationFeed,
  item: ConversationItem,
  { outsidePage, pageBefore }: Pick<ItemPlacement, "outsidePage" | "pageBefore"> = {},
): number | string {
  let id: number | string;
  switch (item.kind) {
    case "message":
      id = item.message.id;
      feed.messages.set(id, item.message);
      if (item.work) feed.work.set(id, item.work);
      if (item.questions) feed.questionOutcomes.set(id, item.questions);
      reconcileCardSubmission(feed, item.message);
      break;
    case "tool":
      id = item.tool.id;
      feed.tools.set(id, item.tool);
      break;
    case "approval":
      id = item.approval.id;
      feed.approvals.set(id, item.approval);
      break;
    case "credential_request":
      id = item.credentialRequest.id;
      upsertCredentialRequest(feed.credentialRequests, item.credentialRequest);
      break;
  }
  const page = pageBefore ?? feed.placements.get(id)?.pageBefore;
  feed.placements.set(id, {
    source: "snapshot", position: BigInt(item.position),
    ...(outsidePage && { outsidePage }), ...(page !== undefined && { pageBefore: page }),
  });
  return id;
}

export function reconcileConversationSnapshot(
  feed: ConversationFeed,
  snapshot: ConversationSnapshot,
  mode: "open" | "refresh" = "open",
): void {
  const oldest = snapshot.items[0]?.position;
  const boundary = oldest === undefined ? undefined : BigInt(oldest);
  // A refresh can keep the history the reader already loaded if the ranges overlap.
  const overlaps = mode === "refresh" && [...feed.placements.values()].some(
    placement => placement.source === "snapshot" && !placement.outsidePage && placement.position === boundary,
  );
  if (overlaps && boundary !== undefined) {
    for (const [id, placement] of feed.placements) {
      if (placement.source === "snapshot" && !placement.outsidePage && placement.position < boundary) continue;
      feed.placements.delete(id);
      if (typeof id === "number") {
        feed.messages.delete(id);
        feed.work.delete(id);
        feed.questionOutcomes.delete(id);
      } else {
        feed.tools.delete(id);
        feed.approvals.delete(id);
      }
    }
  } else {
    feed.timelineRequest?.controller.abort();
    delete feed.timelineRequest;
    delete feed.timelineError;
    if (snapshot.hasEarlier && oldest !== undefined) feed.before = oldest;
    else delete feed.before;
    feed.messages.clear();
    feed.placements.clear();
    feed.questionOutcomes.clear();
    feed.work.clear();
    feed.tools.clear();
    feed.approvals.clear();
  }

  feed.bot = snapshot.bot;
  feed.cursor = snapshot.cursor;
  for (const work of snapshot.work) feed.work.set(work.messageId, work);
  for (const item of snapshot.items) placeTimelineItem(feed, item);
  for (const item of snapshot.unsettled) {
    // A snapshot's pending item can already be in the contiguous history on screen.
    const outsidePage = !overlaps || (feed.before !== undefined && BigInt(item.position) < BigInt(feed.before));
    placeTimelineItem(feed, item, outsidePage ? { outsidePage: true } : {});
  }
}

export async function loadEarlierTimelinePage(feed: ConversationFeed, fetchPage: FetchTimelinePage): Promise<void> {
  const before = feed.before;
  if (before === undefined || feed.timelineRequest) return;
  const request: TimelineRequest = { controller: new AbortController(), frames: [] };
  feed.timelineRequest = request;
  delete feed.timelineError;
  notifyConversationFeed(feed);
  try {
    const page = await fetchPage(before, timelinePageSize, request.controller.signal);
    if (request.controller.signal.aborted) return;
    const ids = new Set(page.items.map(item => placeTimelineItem(feed, item, { pageBefore: before })));
    // Item events delivered during the fetch can be newer than the page's data.
    for (const frame of request.frames) {
      const data = frame.data as { id: string | number; messageId: number };
      if (ids.has(frame.event === "work" ? data.messageId : data.id)) applyItemFrame(feed, frame);
    }
    if (page.hasEarlier && page.items[0]) feed.before = page.items[0].position;
    else delete feed.before;
  } catch {
    if (!request.controller.signal.aborted) feed.timelineError = "Could not load older Conversation items.";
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
      if (work && work.status !== "running" && work.status !== "completed") add(message.id, { kind: "response-work", work }, pendingWork);
      continue;
    }
    while (nextUser[userIndex] && nextUser[userIndex]!.id <= message.id) userIndex++;
    const following = nextUser[userIndex];
    const saved = feed.questionOutcomes.get(message.id);
    const questions = message.cards?.filter(card => card.kind === "question")
      .map((card): ConversationQuestion => {
        let outcome = saved?.find(question => question.cardId === card.id)?.outcome ?? "pending";
        if (outcome === "pending" && following) {
          const response = following.cardResponse;
          outcome = response?.card.messageId === message.id && response.card.cardId === card.id ? response : "skipped";
        }
        return { card, messageId: message.id, outcome };
      });
    add(message.id, questions?.length ? { kind: "message", message, questions } : { kind: "message", message },
      pendingWork || Boolean(questions?.some(question => question.outcome === "pending")));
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

  // Timeline positions and legacy event IDs belong to different sequences.
  // Only the items created after the snapshot use event IDs for ordering.
  entries.sort(({ placement: a }, { placement: b }) => {
    if (a.source !== b.source) return a.source === "snapshot" ? -1 : 1;
    return a.position < b.position ? -1 : a.position > b.position ? 1 : 0;
  });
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
  input: CardSelection,
  submit: (request: CardResponseRequest) => Promise<AgentMessage>,
): Promise<void> {
  const { card, selection } = input;
  const previous = feed.cardSubmission;
  if (previous && (previous.submitting || previous.request.card.cardId !== card.cardId ||
    previous.request.card.messageId !== card.messageId || previous.request.selection.questionId !== selection.questionId ||
    previous.request.selection.optionId !== selection.optionId)) return;
  for (const message of feed.messages.values()) {
    if (message.role === "user" && message.id > card.messageId) return;
  }

  const attempt = { request: previous?.request ?? { ...input, requestId: crypto.randomUUID() }, submitting: true };
  feed.cardSubmission = attempt;
  feed.failure = "";
  notifyConversationFeed(feed);
  try {
    const message = await submit(attempt.request);
    if (!feed.messages.has(message.id)) feed.messages.set(message.id, message);
    reconcileCardSubmission(feed, message);
  } catch (error) {
    if (feed.cardSubmission !== attempt) return;
    if (error instanceof DaemonError && error.status < 500 && error.status !== 408) {
      delete feed.cardSubmission;
      feed.failure = error.message;
    } else {
      attempt.submitting = false;
      feed.failure = uncertainCardResponse;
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

export function appendDraftAttachments(
  current: readonly DraftAttachment[],
  incoming: readonly DraftAttachment[],
): { next: DraftAttachment[]; error?: string } {
  if (!incoming.length) return { next: [...current] };
  if (current.length + incoming.length > maxAttachments) {
    return {
      next: [...current],
      error: `A message can include up to ${maxAttachments} attachments.`,
    };
  }
  return { next: [...current, ...incoming] };
}

function createDaemonConversationTransport(): ConversationTransport {
  return {
    verifyConnection: signal => probeDaemonProtocol(getShell().service.baseUrl(), { signal }),
    conversation: (botId, signal) => agentDaemon.conversation(botId, signal),
    timelinePage: agentDaemon.timelinePage,
    follow: followConversation,
    send: (botId, text, selected) => agentDaemon.send(botId, text, selected),
    retry: (botId, messageId) => agentDaemon.retry(botId, messageId),
    retryTool: (botId, call) => agentDaemon.retryTool(botId, call),
    respondApproval: agentDaemon.respondApproval,
    respondToCard: agentDaemon.respondToCard,
  };
}

export function useConversationSession(
  botId: string,
  feed: ConversationFeed,
  {
    onMissing,
    onScheduledTasksChanged,
    transport,
    reconnectDelayMs = 1000,
  }: {
    onMissing: (botId: string) => void;
    onScheduledTasksChanged?: (botId: string) => void;
    transport?: ConversationTransport;
    reconnectDelayMs?: number;
  },
) {
  const [connection, setConnection] = useState<ConversationConnection>("connecting");
  const [defaultTransport] = useState(() => transport ?? createDaemonConversationTransport());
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
    let snapshotCursor = 0n;
    let refreshing: ConversationFrame[] | undefined;

    async function refresh() {
      if (refreshing) return;
      const frames: ConversationFrame[] = [];
      refreshing = frames;
      try {
        const result = await activeTransport.conversation(botId, signal);
        if (signal.aborted || refreshing !== frames) return;
        reconcileConversationSnapshot(feed, result, "refresh");
        snapshotCursor = BigInt(result.cursor);
        let refreshAgain = false;
        for (const frame of frames) {
          if (BigInt(frame.id) <= snapshotCursor) continue;
          feed.cursor = frame.id;
          refreshAgain = applyItemFrame(feed, frame).needsRefresh || refreshAgain;
        }
        notify();
        refreshing = undefined;
        if (refreshAgain) void refresh();
      } catch (error) {
        if (!signal.aborted && error instanceof DaemonError && error.status === 404) onMissing(botId);
      } finally {
        if (refreshing === frames) refreshing = undefined;
      }
    }

    async function connect() {
      while (!signal.aborted) {
        try {
          await activeTransport.verifyConnection?.(signal);
          if (signal.aborted) return;
          const result = await activeTransport.conversation(botId, signal);
          if (signal.aborted) return;
          reconcileConversationSnapshot(feed, result);
          snapshotCursor = BigInt(result.cursor);
          feed.delta = "";
          feed.error = "";
          notify();
          await activeTransport.follow(
            botId,
            result.cursor,
            signal,
            () => {
              if (signal.aborted) return;
              setConnection("connected");
              onScheduledTasksChanged?.(botId);
            },
            frame => {
              if (signal.aborted) return;
              if (frame.event === "scheduled_tasks") onScheduledTasksChanged?.(botId);
              if (BigInt(frame.id) <= snapshotCursor) {
                if (applyTransientFrame(feed, frame)) notify();
                return;
              }
              const effect = applyConversationFrame(feed, frame);
              if (effect.changed && frame.event !== "delta" && frame.event !== "error") refreshing?.push(frame);
              if (effect.needsRefresh) void refresh();
              if (effect.changed) notify();
            },
          );
        } catch (error) {
          if (signal.aborted) return;
          if (error instanceof ProtocolMismatch || (error instanceof DaemonError && error.status === 401)) return;
          if (error instanceof DaemonError && error.status === 404) {
            onMissing(botId);
            return;
          }
        }
        if (signal.aborted) return;
        refreshing = undefined;
        setConnection("offline");
        const { promise, resolve } = Promise.withResolvers<void>();
        const timer = setTimeout(resolve, reconnectDelayMs);
        const cancel = () => { clearTimeout(timer); resolve(); };
        signal.addEventListener("abort", cancel, { once: true });
        await promise;
        signal.removeEventListener("abort", cancel);
      }
    }

    void connect();
    return () => {
      controller.abort();
      feed.timelineRequest?.controller.abort();
    };
  }, [activeTransport, botId, feed, notify, onMissing, onScheduledTasksChanged, reconnectDelayMs]);

  const loadEarlier = useCallback(() => {
    if (connection !== "connected") return;
    void loadEarlierTimelinePage(feed, (before, limit, signal) => activeTransport.timelinePage(botId, before, limit, signal));
  }, [activeTransport, botId, connection, feed]);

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
      feed.failure = error instanceof Error ? error.message : "Could not send the message.";
    } finally {
      feed.submitting = false;
      notify();
    }
  }, [activeTransport, botId, connection, feed, notify]);

  const retry = useCallback(async (messageId: number) => {
    feed.failure = "";
    notify();
    try {
      await activeTransport.retry(botId, messageId);
    } catch (error) {
      feed.failure =
        error instanceof DaemonError ? error.message : "Could not confirm retry. Check the work status.";
      notify();
    }
  }, [activeTransport, botId, feed, notify]);

  const retryTool = useCallback(async (tool: ToolProgress) => {
    if (connection !== "connected" || !tool.retry || !activeTransport.retryTool) return;
    feed.failure = "";
    notify();
    try {
      await activeTransport.retryTool(botId, tool.id);
    } catch (error) {
      feed.failure = error instanceof DaemonError ? error.message : "Could not confirm retry. Check Conversation activity.";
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
      feed.failure = error instanceof DaemonError ? error.message : "Could not confirm the decision. Check Conversation activity.";
      notify();
      return false;
    }
  }, [activeTransport, botId, connection, feed, notify]);

  const respondToCard = useCallback(async (input: CardSelection) => {
    const submit = activeTransport.respondToCard;
    if (connection !== "connected" || feed.submitting || !submit) return;
    await submitCardResponse(feed, input, request => submit(botId, request));
  }, [activeTransport, botId, connection, feed]);

  return {
    bot: feed.bot,
    timeline: selectConversationTimeline(feed),
    loadingEarlier: Boolean(feed.timelineRequest),
    loadEarlier,
    work: feed.work,
    delta: feed.delta,
    pending: selectConversationTimeline(feed, "pending"),
    waitingForUser: [...feed.approvals.values()].some(approval => approval.status === "pending") ||
      [...feed.credentialRequests.values()].some(request => request.status === "pending" && feed.placements.has(request.id)),
    connection,
    submitting: feed.submitting,
    cardSubmission: feed.cardSubmission,
    hasHistory: feed.bot !== undefined,
    composerDisabled,
    draft: feed.draft,
    attachments: feed.attachments,
    error: feed.failure || feed.error || feed.timelineError,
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
