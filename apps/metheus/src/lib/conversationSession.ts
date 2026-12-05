import { useCallback, useEffect, useState, useSyncExternalStore } from "react";
import {
  AttachmentSelectionError,
  maxAttachments,
  type DraftAttachment,
} from "./agentAttachments.ts";
import {
  agentDaemon,
  DaemonError,
  followConversation,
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
  type ConversationSnapshot,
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

type ConversationTimelinePart =
  | { kind: "message"; message: AgentMessage; questions?: ConversationQuestion[] }
  | { kind: "response-work"; work: AgentWork }
  | { kind: "tools"; tools: ToolProgress[] }
  | { kind: "approval"; approval: BotApproval }
  | { kind: "credential_request"; request: CredentialRequest };

type ItemPlacement = { source: "snapshot" | "live"; position: bigint; outsidePage?: true };

export interface ConversationFeed {
  cursor: string;
  bot?: AgentBot;
  messages: Map<number, AgentMessage>;
  placements: Map<number | string, ItemPlacement>;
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
  return { ...effect, changed: applyTransientFrame(feed, frame) || effect.changed };
}

export function reconcileConversationSnapshot(feed: ConversationFeed, snapshot: ConversationSnapshot): void {
  feed.bot = snapshot.bot;
  feed.cursor = snapshot.cursor;
  feed.messages.clear();
  feed.placements.clear();
  feed.questionOutcomes.clear();
  feed.work.clear();
  feed.tools.clear();
  feed.approvals.clear();
  for (const work of snapshot.work) feed.work.set(work.messageId, work);
  function place(item: ConversationSnapshot["items"][number], placement: ItemPlacement) {
    switch (item.kind) {
      case "message":
        feed.placements.set(item.message.id, placement);
        feed.messages.set(item.message.id, item.message);
        if (item.work) feed.work.set(item.message.id, item.work);
        if (item.questions) feed.questionOutcomes.set(item.message.id, item.questions);
        reconcileCardSubmission(feed, item.message);
        break;
      case "tool":
        feed.placements.set(item.tool.id, placement);
        feed.tools.set(item.tool.id, item.tool);
        break;
      case "approval":
        feed.placements.set(item.approval.id, placement);
        feed.approvals.set(item.approval.id, item.approval);
        break;
      case "credential_request":
        feed.placements.set(item.credentialRequest.id, placement);
        upsertCredentialRequest(feed.credentialRequests, item.credentialRequest);
        break;
    }
  }
  for (const item of snapshot.items) place(item, { source: "snapshot", position: BigInt(item.position) });
  for (const item of snapshot.unsettled) place(item, { source: "snapshot", position: BigInt(item.position), outsidePage: true });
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
  for (const { part } of entries) {
    const previous = parts.at(-1);
    if (part.kind === "tools" && previous?.kind === "tools") previous.tools.push(...part.tools);
    else parts.push(part);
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

    function useSnapshot(result: ConversationSnapshot) {
      reconcileConversationSnapshot(feed, result);
      snapshotCursor = BigInt(result.cursor);
    }

    async function refresh() {
      if (refreshing) return;
      const frames: ConversationFrame[] = [];
      refreshing = frames;
      try {
        const result = await activeTransport.conversation(botId, signal);
        if (signal.aborted || refreshing !== frames) return;
        useSnapshot(result);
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
          useSnapshot(result);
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
    return () => controller.abort();
  }, [activeTransport, botId, feed, notify, onMissing, onScheduledTasksChanged, reconnectDelayMs]);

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
      if (error instanceof DaemonError || error instanceof AttachmentSelectionError) {
        if (!feed.draft) feed.draft = text;
        feed.failure = error.message;
      } else {
        feed.attachments = [];
        feed.failure = "Could not confirm submission. Check the Conversation before sending it again.";
      }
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
    error: feed.failure || feed.error,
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
