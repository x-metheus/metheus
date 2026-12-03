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
  type AgentConversation,
  type AgentMessage,
  type AgentWork,
  type ApprovalDecision,
  type BotApproval,
  type BotQuestion,
  type CardResponse,
  type CardResponseRequest,
  type CardSelection,
  type ConversationFrame,
  type SharedMessage,
  type ToolProgress,
} from "./agentDaemon.ts";
import { upsertCredentialRequest, type CredentialRequest } from "./credentialRequests.ts";
import { ProtocolMismatch } from "./daemonProtocol.ts";

export type ConversationConnection = "connecting" | "connected" | "offline";
export type TraceStatus = "running" | "error" | "pending" | undefined;

export interface ConversationQuestion {
  card: BotQuestion;
  messageId: number;
  outcome: "pending" | "skipped" | CardResponse;
}

const uncertainCardResponse = "Could not confirm the answer. Retry the same choice or check the Conversation.";

type ConversationTimelinePart =
  | { kind: "message"; message: AgentMessage; questions?: ConversationQuestion[] }
  | { kind: "response-work"; work: AgentWork }
  | { kind: "tools"; tools: ToolProgress[] };

export interface ConversationFeed {
  cursor: string;
  bot?: AgentBot;
  messages: Map<number, AgentMessage>;
  messagePositions: Map<number, bigint>;
  work: Map<number, AgentWork>;
  tools: Map<string, { position: bigint; tool: ToolProgress }>;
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
  conversation: (botId: string, signal?: AbortSignal) => Promise<AgentConversation>;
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
    messagePositions: new Map(),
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
  feed.messages.set(message.id, message);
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

export function applyConversationFrame(feed: ConversationFeed, frame: ConversationFrame): FrameEffect {
  feed.cursor = frame.id;
  switch (frame.event) {
    case "work": {
      const work = frame.data as AgentWork;
      if (!feed.messagePositions.has(work.messageId)) {
        feed.messagePositions.set(work.messageId, BigInt(frame.id));
      }
      feed.work.set(work.messageId, work);
      if (work.status === "interrupted") feed.delta = "";
      return { needsRefresh: work.status === "queued", changed: true };
    }
    case "delta":
      if (typeof frame.data === "string") feed.delta += frame.data;
      feed.error = "";
      return { needsRefresh: false, changed: true };
    case "message": {
      const message = frame.data as AgentMessage;
      if (!feed.messagePositions.has(message.id)) feed.messagePositions.set(message.id, BigInt(frame.id));
      if (!feed.messages.has(message.id)) feed.messages.set(message.id, message);
      reconcileCardSubmission(feed, message);
      return { needsRefresh: false, changed: true };
    }
    case "committed": {
      const reply = frame.data as AgentMessage;
      feed.messagePositions.set(reply.id, BigInt(frame.id));
      if (!feed.messages.has(reply.id)) feed.messages.set(reply.id, reply);
      if (!reply.background) {
        feed.delta = "";
        feed.error = "";
      }
      return { needsRefresh: true, changed: true };
    }
    case "error":
      feed.delta = "";
      feed.error =
        frame.data &&
        typeof frame.data === "object" &&
        "message" in frame.data &&
        typeof frame.data.message === "string"
          ? frame.data.message
          : "The Agent could not complete the reply.";
      return { needsRefresh: false, changed: true };
    case "tool": {
      const tool = frame.data as ToolProgress;
      const position = feed.tools.get(tool.id)?.position ?? BigInt(frame.id);
      feed.tools.set(tool.id, { position, tool });
      return { needsRefresh: false, changed: true };
    }
    case "approval": {
      const approval = frame.data as BotApproval;
      feed.approvals.set(approval.id, approval);
      return { needsRefresh: false, changed: true };
    }
    case "credential_request":
      return { needsRefresh: false, changed: upsertCredentialRequest(feed.credentialRequests, frame.data as CredentialRequest) };
    default:
      return { needsRefresh: false, changed: false };
  }
}

export function reconcileConversationSnapshot(feed: ConversationFeed, snapshot: AgentConversation): void {
  feed.bot = snapshot.bot;
  for (const message of snapshot.messages) {
    feed.messages.set(message.id, message);
    reconcileCardSubmission(feed, message);
  }
}

export function selectOrderedMessages(feed: ConversationFeed): AgentMessage[] {
  return [...feed.messages.values()].sort((a, b) => a.id - b.id);
}

export function selectConversationTimeline(feed: ConversationFeed): ConversationTimelinePart[] {
  const records = [...feed.tools.values()];
  const tools = records.filter(({ tool }, index) => tool.retry || tool.status === "running" || index >= records.length - 5);
  const timeline: ConversationTimelinePart[] = [];
  const pendingQuestions: ConversationQuestion[] = [];
  let toolIndex = 0;

  // Message IDs and Conversation event IDs are separate sequences. Snapshots can
  // supply messages before replay supplies their corresponding event positions.
  for (const message of selectOrderedMessages(feed)) {
    const position = feed.messagePositions.get(message.id);
    const precedingTools: ToolProgress[] = [];
    let nextTool = tools[toolIndex];
    while (position !== undefined && nextTool && nextTool.position < position) {
      precedingTools.push(nextTool.tool);
      nextTool = tools[++toolIndex];
    }
    if (precedingTools.length) timeline.push({ kind: "tools", tools: precedingTools });
    if (message.role === "user") {
      const response = message.cardResponse;
      for (const question of pendingQuestions) {
        question.outcome = response?.card.messageId === question.messageId && response.card.cardId === question.card.id
          ? response : "skipped";
      }
      pendingQuestions.length = 0;
      if (response) {
        const work = feed.work.get(message.id);
        if (work && work.status !== "running" && work.status !== "completed") timeline.push({ kind: "response-work", work });
        continue;
      }
    }
    const questions = message.cards?.filter(card => card.kind === "question")
      .map((card): ConversationQuestion => ({ card, messageId: message.id, outcome: "pending" }));
    if (questions?.length) {
      pendingQuestions.push(...questions);
      timeline.push({ kind: "message", message, questions });
    } else {
      timeline.push({ kind: "message", message });
    }
  }
  if (toolIndex < tools.length) {
    timeline.push({ kind: "tools", tools: tools.slice(toolIndex).map(({ tool }) => tool) });
  }
  return timeline;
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
    let refreshing = false;
    let refreshAgain = false;

    async function refresh() {
      refreshAgain = true;
      if (refreshing) return;
      refreshing = true;
      try {
        while (refreshAgain && !signal.aborted) {
          refreshAgain = false;
          const result = await activeTransport.conversation(botId, signal);
          if (signal.aborted) break;
          reconcileConversationSnapshot(feed, result);
          notify();
        }
      } catch (error) {
        if (!signal.aborted && error instanceof DaemonError && error.status === 404) {
          onMissing(botId);
        }
      } finally {
        refreshing = false;
      }
    }

    async function connect() {
      while (!signal.aborted) {
        try {
          await activeTransport.follow(
            botId,
            feed.cursor,
            signal,
            () => {
              if (signal.aborted) return;
              setConnection("connected");
              onScheduledTasksChanged?.(botId);
              void refresh();
            },
            frame => {
              if (signal.aborted) return;
              if (frame.event === "scheduled_tasks") onScheduledTasksChanged?.(botId);
              const effect = applyConversationFrame(feed, frame);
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
        setConnection("offline");
        const { promise, resolve } = Promise.withResolvers<void>();
        const timer = setTimeout(resolve, reconnectDelayMs);
        const cancel = () => { clearTimeout(timer); resolve(); };
        signal.addEventListener("abort", cancel, { once: true });
        await promise;
        signal.removeEventListener("abort", cancel);
      }
    }

    void refresh();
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
    approvals: [...feed.approvals.values()],
    credentialRequests: [...feed.credentialRequests.values()],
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
