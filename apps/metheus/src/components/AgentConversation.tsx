import type { AvatarFrame } from "@metheus/avatar";
import { createPortal } from "react-dom";
import { Fragment, useCallback, useContext, useEffect, useId, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { ArrowDownIcon, ArrowUpIcon, BotIcon, ChevronDownIcon, CircleAlertIcon, PaperclipIcon, XIcon } from "@/components/icons";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Attachment, AttachmentAction, AttachmentActions, AttachmentContent, AttachmentGroup, AttachmentMedia, AttachmentTitle } from "@/components/ui/attachment";
import { Badge } from "@/components/ui/badge";
import { Bubble, BubbleContent } from "@/components/ui/bubble";
import { Button } from "@/components/ui/button";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import { Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle } from "@/components/ui/empty";
import { InputGroupButton } from "@/components/ui/input-group";
import { Item, ItemActions, ItemContent, ItemDescription, ItemTitle } from "@/components/ui/item";
import { Marker, MarkerContent, MarkerIcon } from "@/components/ui/marker";
import { Message, MessageContent, MessageFooter } from "@/components/ui/message";
import { MessageScroller, MessageScrollerButton, MessageScrollerContent, MessageScrollerItem, MessageScrollerProvider, MessageScrollerViewport, useMessageScroller, useMessageScrollerScrollable } from "@/components/ui/message-scroller";
import { Spinner } from "@/components/ui/spinner";
import { attachmentAccept } from "../lib/agentAttachments.ts";
import { agentDaemon, workNeedsProvider, type AgentBot, type AgentMessage, type AgentSettings, type AgentWork, type ApprovalDecision, type BotApproval, type ChatWait } from "../lib/agentDaemon.ts";
import { getWorkNoticeProblem, useConversationSession, type ConversationFeed } from "../lib/conversationSession.ts";
import type { LibraryCitation } from "../lib/generated/daemonApi.ts";
import type { ConnectionScope } from "../lib/generated/bindings.ts";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import type { Locale } from "../lib/i18n/locale.ts";
import { approvalOperation, approvalTargetLabel } from "../lib/approvalDisplay.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { isRetryableInfrastructure, problemField } from "../lib/problems.ts";
import type { CachedConversationTimeline } from "../lib/timelineCache.ts";
import { AgentMessageAttachments, type MessageAttachmentContext } from "./AgentMessageAttachments.tsx";
import { AssistantMarkdown } from "./AssistantMarkdown.tsx";
import { BotAvatar } from "./BotAvatar.tsx";
import { ActionAnswer, BotCard } from "./BotCard.tsx";
import { BotQuestionCard } from "./BotQuestionCard.tsx";
import { CollaborationCard, type OpenCollaboration } from "./CollaborationCard.tsx";
import { ComputerHelpPrompt } from "./ComputerHelpPrompt.tsx";
import { TranscriptionApproval } from "./TranscriptionDialog.tsx";
import { ConversationInput } from "./ConversationInput.tsx";
import { CredentialRequestCard } from "./CredentialRequestCard.tsx";
import { ProblemDisplay } from "./ProblemDisplay.tsx";
import { useMotionLevel } from "../lib/MotionProvider.tsx";
import { ActivityFade, TimelineItem } from "./TimelineItem.tsx";
import { ProviderSetupAlert } from "./ProviderSetupAction.tsx";

export { BotQuestionCard } from "./BotQuestionCard.tsx";

function activityLabel(locale: Locale, status: ConversationFeed["activityStatus"]) {
  if (status?.text) return status.text;
  switch (status?.kind) {
    case "using_app": return status.app
      ? translate(locale, "conversation.activityStatus.usingApp", { app: status.app })
      : translate(locale, "conversation.activityStatus.unnamedApp");
    case "thinking": case "searching": case "reading": case "writing": case "delegating":
    case "running_command": case "using_computer": case "contacting_service":
      return translate(locale, `conversation.activityStatus.${status.kind}`);
    default: return translate(locale, "conversation.activityStatus.working");
  }
}

const earlierScrollThreshold = 96;

type OpenSource = (controller: AbortController, message: number, link: NonNullable<AgentMessage["sourceLinks"]>[number]) => Promise<boolean>;

export function AgentConversationView({ bot, bots, scope, feed, cache, unconfiguredSettings, onMissing, onScheduledTasksChanged, onBotChanged, onAvatar, target, onTargetReached, onSource, onCollaboration }: {
  onCollaboration?: OpenCollaboration;
  onSource?: OpenSource;
  bot: AgentBot;
  bots?: AgentBot[] | undefined;
  scope: ConnectionScope;
  feed: ConversationFeed;
  cache?: CachedConversationTimeline | undefined;
  unconfiguredSettings?: AgentSettings | undefined;
  onMissing: (botId: string, problem?: DisplayProblem) => void;
  onScheduledTasksChanged: (botId: string) => void;
  onBotChanged?: (bot: AgentBot, source: "snapshot" | "event") => void;
  onAvatar?: (frame: AvatarFrame) => void;
  target: { messageId: string; citation?: LibraryCitation } | undefined;
  onTargetReached?: (target: { messageId: string }) => void;
}) {
  const { locale } = useDisplayLanguage();
  const session = useConversationSession(bot.id, feed, {
    cache, scope, onMissing, onScheduledTasksChanged, onBotChanged, target, providerMissing: unconfiguredSettings !== undefined,
  });
  useLayoutEffect(() => onAvatar?.(session.avatar), [onAvatar, session.avatar]);
  const picker = useRef<HTMLInputElement>(null);
  const messageInput = useRef<HTMLTextAreaElement>(null);
  const composerId = useId();
  const composerProblem = typeof session.error === "object" ? session.error : undefined;
  const messageProblem = problemField(composerProblem, "text", composerId);
  const attachmentProblem = problemField(composerProblem, "attachments", composerId);
  const lastScrollTop = useRef(0);
  const { timeline, connection, attachments, loadingEarlier, loadEarlier } = session;
  const composerDisabled = session.composerDisabled || unconfiguredSettings !== undefined;
  const readyForMessage = !composerDisabled && session.draft.trim().length > 0;
  const { name, duties } = onBotChanged ? bot : session.bot ?? bot;
  const { pending, targetAnchor, turnError } = session;
  const [missingTarget, setMissingTarget] = useState(false);
  useEffect(() => {
    if (!target) return;
    const missing = target.messageId.startsWith("collaboration-") && connection === "connected" && !targetAnchor &&
      feed.before === undefined && !loadingEarlier;
    setMissingTarget(missing);
    if (missing) onTargetReached?.(target);
  }, [target, targetAnchor, connection, feed.before, loadingEarlier, onTargetReached]);
  const retryMessage = turnError?.messageId;
  const visibleWorkNotice = retryMessage !== undefined && [...timeline, ...pending].some(part => {
    if (part.kind !== "message" || (part.message.id !== retryMessage &&
      !part.cards?.some(card => card.work?.messageId === retryMessage))) return false;
    const work = session.work.get(retryMessage);
    return work !== undefined && getWorkNoticeProblem(work) !== undefined;
  });

  const topInset = connection === "offline";
  return <section aria-label={translate(locale, "conversation.withBot", { name })} className="flex h-full min-h-0 flex-col">
    {topInset && <div className="mx-auto w-full max-w-3xl px-4 pt-14 sm:px-8">
      <div className="flex flex-col gap-2">
        {session.connectionProblem && <ProblemDisplay problem={session.connectionProblem} actions={{ reload: session.reloadConversation }} />}
        <Alert role="status"><CircleAlertIcon /><AlertDescription>{translate(locale, "conversation.reconnecting")}</AlertDescription></Alert>
      </div>
    </div>}
    <MessageScrollerProvider autoScroll defaultScrollPosition="end">
      <MessageScroller className="flex-1">
        <MessageScrollerViewport aria-label={translate(locale, "conversation.timeline")} role="region" tabIndex={0} preserveScrollOnPrepend
          className="flex scroll-pt-14 flex-col"
          onScroll={event => {
            const top = event.currentTarget.scrollTop;
            if (top < lastScrollTop.current && top <= earlierScrollThreshold) loadEarlier();
            lastScrollTop.current = top;
          }}
          onWheel={event => {
            if (event.deltaY < 0 && event.currentTarget.scrollTop <= 0) loadEarlier();
          }}
          onKeyDown={event => {
            if (event.target === event.currentTarget && event.currentTarget.scrollTop <= 0 &&
              (event.key === "ArrowUp" || event.key === "PageUp" || event.key === "Home")) loadEarlier();
          }}>
          {/* Keep the duties header outside the rows so the scroller can detect prepends. */}
          {duties && <div className={`mx-auto w-full max-w-3xl shrink-0 px-4 sm:px-8 ${topInset ? "pt-4" : "pt-14"}`}>
            <Marker><MarkerIcon><BotIcon /></MarkerIcon><MarkerContent className="wrap-break-word">{duties}</MarkerContent></Marker>
          </div>}
          <MessageScrollerContent role="log" aria-label={translate(locale, "conversation.messages")}
            className={`mx-auto w-full max-w-3xl min-h-0 flex-[1_0_auto] gap-6 px-4 pb-6 sm:px-8 ${duties || topInset ? "pt-6" : "pt-14"}`}>
            {timeline.length === 0 && pending.length === 0 && <MessageScrollerItem messageId="empty" className="flex flex-1 items-center">
              {session.hasHistory ? <Empty className="border-0">
                <EmptyHeader>
                  <EmptyMedia variant="icon"><BotIcon /></EmptyMedia>
                  <EmptyTitle>{translate(locale, "conversation.start", { name })}</EmptyTitle>
                  <EmptyDescription>{translate(locale, "conversation.startHint")}</EmptyDescription>
                </EmptyHeader>
              </Empty> : <p role="status" className="mx-auto flex items-center gap-2 text-sm text-muted-foreground">
                {connection !== "offline" && <Spinner />} {translate(locale, connection === "offline" ? "conversation.waitingForConnection" : "conversation.loading")}
              </p>}
            </MessageScrollerItem>}
            <ConversationRows session={session} bot={bot} bots={bots} scope={scope} onSource={onSource}
              onCollaboration={onCollaboration} citation={targetAnchor ? target?.citation : undefined} providerMissing={unconfiguredSettings !== undefined} />
          </MessageScrollerContent>
          {target && targetAnchor && <ConversationTarget target={target} anchorId={targetAnchor} onReached={onTargetReached} />}
        </MessageScrollerViewport>
        {loadingEarlier && <p role="status" className="pointer-events-none absolute inset-x-0 top-2 mx-auto flex w-fit items-center gap-2 rounded-full border bg-background px-3 py-1 text-sm text-muted-foreground">
          <Spinner /> {translate(locale, "conversation.loadingEarlier")}
        </p>}
        <MessageScrollerButton aria-label={translate(locale, "conversation.scrollToEnd")}><ArrowDownIcon /></MessageScrollerButton>
      </MessageScroller>
    </MessageScrollerProvider>
    {unconfiguredSettings && <ProviderSetupAlert className="mx-auto w-[calc(100%-2rem)] max-w-[44rem] shrink-0 sm:w-[calc(100%-4rem)]"
      message={translate(locale, "providerGuard.sendMessage")} writable={unconfiguredSettings.writable} returnFocus={() => messageInput.current} />}
    <form aria-label={translate(locale, "conversation.composer")} className="mx-auto flex w-full max-w-3xl shrink-0 flex-col gap-2 px-4 pt-2 pb-4 sm:px-8"
      onSubmit={event => {
        event.preventDefault();
        if (readyForMessage) void session.send();
      }}
      onDragOver={event => {
        if (!event.dataTransfer.types.includes("Files")) return;
        event.preventDefault();
        event.dataTransfer.dropEffect = composerDisabled ? "none" : "copy";
      }}
      onDrop={event => {
        if (!event.dataTransfer.files.length) return;
        event.preventDefault();
        if (!composerDisabled) session.attach(Array.from(event.dataTransfer.files));
      }}>
      <input ref={picker} type="file" accept={attachmentAccept} multiple hidden disabled={composerDisabled} onChange={event => {
        if (!composerDisabled) session.attach(Array.from(event.currentTarget.files ?? []));
        event.currentTarget.value = "";
      }} />
      {missingTarget && <Alert role="status"><AlertDescription>{translate(locale, "library.unavailable")}</AlertDescription>
        <Button variant="ghost" size="icon-sm" aria-label={translate(locale, "conversation.close")} onClick={() => setMissingTarget(false)}><XIcon /></Button>
      </Alert>}
      {session.error && <ProblemDisplay problem={session.error} id={messageProblem.id} />}
      {turnError && !visibleWorkNotice && <ProblemDisplay problem={turnError.problem} busy={connection !== "connected"}
        {...(retryMessage !== undefined && isRetryableInfrastructure(turnError.problem) && { retry: () => void session.retry(retryMessage) })} />}
      <ConversationInput ref={messageInput} aria-label={translate(locale, "conversation.message")} placeholder={translate(locale, "conversation.messageBot", { name })}
        value={session.draft} onChange={event => session.setDraft(event.target.value)} disabled={composerDisabled}
        {...messageProblem.control}
        onKeyDown={event => {
          if (event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing) return;
          event.preventDefault();
          if (!event.repeat && readyForMessage) void session.send();
        }}
        attachments={attachments.length > 0 &&
          <AttachmentGroup role="group" className="w-full" aria-label={translate(locale, "conversation.draftAttachments")}>
            {attachments.map((attachment, index) => {
              const remove = translate(locale, "conversation.removeAttachment", { name: attachment.name });
              return <Attachment key={index} size="xs">
                <AttachmentMedia variant="icon"><PaperclipIcon /></AttachmentMedia>
                <AttachmentContent className="max-w-44"><AttachmentTitle title={attachment.name}>{attachment.name}</AttachmentTitle></AttachmentContent>
                <AttachmentActions><AttachmentAction aria-label={remove} title={remove} disabled={composerDisabled}
                  onClick={() => session.removeAttachment(index)}><XIcon /></AttachmentAction></AttachmentActions>
              </Attachment>;
            })}
          </AttachmentGroup>}>
        {session.submitting && attachments.length > 0
          ? <InputGroupButton type="button" size="icon-sm" aria-label={translate(locale, "conversation.cancel")} title={translate(locale, "conversation.cancel")}
              onClick={session.cancelSend}><XIcon /></InputGroupButton>
          : <InputGroupButton size="icon-sm" aria-label={translate(locale, "conversation.attachFiles")} title={translate(locale, "conversation.attachFiles")}
              aria-describedby={attachmentProblem.control["aria-describedby"]}
              disabled={composerDisabled} onClick={() => picker.current?.click()}><PaperclipIcon /></InputGroupButton>}
        <InputGroupButton type="submit" variant="default" size="icon-sm" aria-label={translate(locale, "conversation.sendMessage")} title={translate(locale, "conversation.sendMessage")} disabled={!readyForMessage}>
          {session.submitting ? <Spinner /> : <ArrowUpIcon />}
        </InputGroupButton>
      </ConversationInput>
    </form>
  </section>;
}

export function ConversationRows({ session, bot, bots, scope, onSource, onCollaboration, citation, providerMissing = false }: {
  onCollaboration?: OpenCollaboration | undefined;
  citation?: LibraryCitation | undefined;
  bots?: AgentBot[] | undefined;
  onSource?: OpenSource | undefined;
  session: ReturnType<typeof useConversationSession>;
  bot: AgentBot;
  scope: ConnectionScope;
  providerMissing?: boolean;
}) {
  const { locale } = useDisplayLanguage();
  const { timeline, pending, connection, waitingForUser, chatWait } = session;
  const target = useContext(TranscriptionApproval);
  const { end: scrolledAway } = useMessageScrollerScrollable();
  const working = [...session.work.values()].some(work => work.status === "running" || work.status === "waiting" ||
    (work.status === "queued" && !providerMissing && !workNeedsProvider(work)));
  const label = working && !waitingForUser ? activityLabel(locale, session.activityStatus) : null;
  const kind = label ? session.activityStatus?.kind : undefined;
  const canFade = useMotionLevel() !== "off" && !scrolledAway && connection === "connected";
  const [activity, setActivity] = useState<{
    label: string | null; kind: typeof kind; previous?: string; replyId?: number;
  }>({ label, kind });
  const finishFade = useCallback(() => setActivity(({ label, kind }) => ({ label, kind })), []);
  if (activity.label !== label || activity.kind !== kind || (activity.previous && !canFade)) {
    // Only an item in this render can take over the last visible indicator. Keep
    // the exit inside that reply so the scroller never registers an extra row.
    const reply = canFade && !working && activity.label
      ? timeline.find(part => part.liveArrival && part.kind === "message" && part.message.role === "assistant") : undefined;
    setActivity({ label, kind,
      ...(canFade && activity.label && (label || reply) && { previous: activity.label }),
      ...(reply?.kind === "message" && { replyId: reply.message.id }),
    });
  }

  const openGroups = new Set<number>();
  for (const row of [...timeline, ...pending]) {
    if (row.kind !== "collaboration" || row.collaboration.direction !== "outgoing" || row.collaboration.referencesUnavailable ||
      !bots?.some(bot => bot.id === row.collaboration.recipient)) continue;
    const { progress, originatingMessage } = row.collaboration;
    if (progress.status !== "completed" && progress.status !== "stopped") openGroups.add(originatingMessage);
  }

  function renderPart(part: (typeof timeline)[number]) {
    const live = Boolean(part.liveArrival && !scrolledAway);
    switch (part.kind) {
      case "collaboration": {
        const card = part.collaboration;
        const id = `collaboration-${card.id}`;
        return <TimelineItem key={id} messageId={id} live={live} id={id} tabIndex={-1}
          className="min-w-0 rounded-xl focus-visible:ring-2 focus-visible:ring-ring">
          <CollaborationCard card={card} bots={bots} scope={scope} connected={connection === "connected"}
            onOpen={onCollaboration} requested={session.targetAnchor === id ? citation : undefined}
            openGroup={card.direction === "outgoing" && openGroups.has(card.originatingMessage)} isCurrent={session.isCurrentCollaboration} />
        </TimelineItem>;
      }
      case "approval": {
        const { approval } = part;
        const id = `approval-${approval.id}`;
        const prompt = <ConversationApproval approval={approval} disabled={connection !== "connected"} respond={session.respondApproval} />;
        if (target && approval.status === "pending" && approval.display?.kind === "library_transcription") {
          const { plan } = approval.display;
          if (bot.id === target.botId && plan.bot_id === bot.id && plan.document_id === target.id &&
            plan.document_revision === target.revision && target.requests.includes(approval.id)) {
            return createPortal(prompt, target.element, id);
          }
        }
        return <TimelineItem key={id} messageId={id} live={live}>{prompt}</TimelineItem>;
      }
      case "computer_help": {
        const id = `computer-help-${part.help.id}`;
        return <TimelineItem key={id} messageId={id} live={live}>
          <ComputerHelpPrompt key={`${bot.id}:${scope.expectedOrigin}:${scope.connectionGeneration}`} botId={bot.id}
            scope={scope} help={part.help} disabled={connection !== "connected"} />
        </TimelineItem>;
      }
      case "credential_request": {
        const { request } = part;
        const id = `credential-request-${request.id}`;
        return <TimelineItem key={id} messageId={id} live={live} id={id} tabIndex={-1}>
          <CredentialRequestCard request={request} scope={scope} disabled={connection !== "connected"} />
        </TimelineItem>;
      }
      case "message": {
        const { message } = part;
        const work = session.work.get(message.id);
        return <TimelineItem key={message.id} messageId={String(message.id)} live={live} id={String(message.id)} tabIndex={-1}
          className="relative rounded-xl focus-visible:ring-2 focus-visible:ring-ring">
          <ConversationMessage message={message} bots={bots} onSource={onSource} attachmentContext={{
            botId: bot.id, scope, connected: connection === "connected", reuseDisabled: session.composerDisabled || providerMissing, onReuse: session.attach,
          }}>
            {part.cards?.map(({ card, messageId, outcome, decisions, work: questionWork }) => {
              const controls = { reload: session.reloadConversation, respond: session.respondToCard };
              if (card.kind !== "question") return <BotCard key={card.id} card={card} messageId={messageId} outcome={outcome} scope={scope} botId={bot.id}
                decisions={decisions} disabled={session.composerDisabled}
                reportError={id => agentDaemon.reportCardError(bot.id, id, scope)} {...controls} />;
              const submission = session.cardSubmissions.get(card.id);
              if (outcome !== undefined) return <Fragment key={card.id}>
                <BotQuestionCard question={{ card, messageId, outcome }}
                  disabled={session.composerDisabled || Boolean(submission?.submitting)} attempt={submission?.request}
                  feedback={session.cardResponseFeedback.get(card.id)} {...controls} />
                {questionWork && <WorkNotice work={questionWork} disabled={connection !== "connected"}
                  retry={() => void session.retry(questionWork.messageId)} />}
              </Fragment>;
            })}
            {work && <WorkNotice work={work} disabled={connection !== "connected"} retry={() => void session.retry(message.id)} />}
            {message.role === "user" && chatWait?.latestMessageId === message.id &&
              <ConversationChatWait wait={chatWait} bot={bot} timeline={timeline} pending={pending} />}
          </ConversationMessage>
          {activity.replyId === message.id && <ActivityFade onFinish={finishFade} previous={<Marker render={<span />}>
            <MarkerIcon><BotAvatar botId={bot.id} avatar={bot.avatar} size={16} /></MarkerIcon>
            <MarkerContent>{activity.previous}</MarkerContent>
          </Marker>} />}
        </TimelineItem>;
      }
    }
  }

  return <>
    {timeline.map(renderPart)}
    {label && <MessageScrollerItem messageId="activity-status">
      <Marker role="status">
        <MarkerIcon><BotAvatar botId={bot.id} avatar={bot.avatar} size={16} /></MarkerIcon>
        <MarkerContent className="relative">
          <ActivityFade key={JSON.stringify([kind, label])} previous={activity.previous} onFinish={finishFade}>
            {label}
          </ActivityFade>
        </MarkerContent>
      </Marker>
    </MessageScrollerItem>}
    {pending.map(renderPart)}
  </>;
}

function chatWaitLabel(wait: ChatWait, bot: AgentBot, rows: ReturnType<typeof useConversationSession>["timeline"]) {
  const isBlocker = (kind: ChatWait["rootBlockers"][number]["kind"], id: string) =>
    wait.rootBlockers.some(blocker => blocker.kind === kind && blocker.requestId === id);
  // Older unsettled requests appear after the page, even when they predate the message.
  let below = false;
  for (const row of rows) {
    if (row.kind === "message") {
      if (row.message.id === wait.latestMessageId) below = true;
      continue;
    }
    if (row.kind === "computer_help") {
      if (!isBlocker(row.kind, row.help.id)) continue;
      if (row.help.status === "waiting_for_handback") return "conversation.chatWait.handback";
      if (row.help.status === "pending") return below ? "conversation.chatWait.requestBelow" : "conversation.chatWait.requestAbove";
      continue;
    }
    if (row.kind === "collaboration") continue;
    const request = row.kind === "approval" ? row.approval : row.request;
    if (request.bot === bot.id && request.status === "pending" && isBlocker(row.kind, request.id)) {
      return below ? "conversation.chatWait.requestBelow" : "conversation.chatWait.requestAbove";
    }
  }
  return wait.messageCount > 1 ? "conversation.chatWait.many" : "conversation.chatWait.one";
}

export function ConversationChatWait({ wait, bot, timeline, pending }: {
  wait: ChatWait;
  bot: AgentBot;
} & Pick<ReturnType<typeof useConversationSession>, "timeline" | "pending">) {
  const { locale } = useDisplayLanguage();
  const key = chatWaitLabel(wait, bot, [...timeline, ...pending]);
  return <MessageFooter aria-live="off">{translate(locale, key, { bot: bot.name })}</MessageFooter>;
}

function ConversationTarget({ target, anchorId, onReached }: {
  target: { messageId: string };
  anchorId: string;
  onReached: ((target: { messageId: string }) => void) | undefined;
}) {
  const { scrollToMessage } = useMessageScroller();
  useEffect(() => {
    const item = document.getElementById(target.messageId);
    if (!item || !scrollToMessage(anchorId)) return;
    item.focus({ preventScroll: anchorId === target.messageId });
    onReached?.(target);
  }, [target, anchorId, onReached, scrollToMessage]);
  return null;
}

function SourceButton({ context, message, link, onSource }: {
  context: Omit<MessageAttachmentContext, "message">;
  message: number;
  link: NonNullable<AgentMessage["sourceLinks"]>[number];
  onSource: OpenSource;
}) {
  const { locale } = useDisplayLanguage();
  const [state, setState] = useState<"busy" | "unavailable">();
  const active = useRef<AbortController | null>(null);
  useLayoutEffect(() => () => active.current?.abort(), [context.botId, context.connected, context.scope.expectedOrigin,
    context.scope.connectionGeneration, message, link.id, link.botId, link.messageId]);
  async function open() {
    if (active.current || !context.connected) return;
    const controller = new AbortController();
    active.current = controller;
    controller.signal.addEventListener("abort", () => {
      active.current = null;
      setState(undefined);
    }, { once: true });
    setState("busy");
    const opened = await onSource(controller, message, link);
    if (controller.signal.aborted) return;
    active.current = null;
    setState(opened ? undefined : "unavailable");
  }
  return <>
    <Button variant="secondary" size="sm" disabled={!context.connected || state === "busy"} onClick={() => void open()}>
      <BotIcon />{translate(locale, "library.openConversation", { bot: link.botName })}
    </Button>
    {state === "unavailable" && <p role="status">{translate(locale, "library.unavailable")}</p>}
  </>;
}

export function ConversationMessage({ message, children, attachmentContext, bots, onSource }: {
  bots?: AgentBot[] | undefined;
  onSource?: OpenSource | undefined;
  message: AgentMessage | { role: "assistant"; text: string };
  children?: ReactNode;
  attachmentContext?: Omit<MessageAttachmentContext, "message">;
}) {
  const { locale } = useDisplayLanguage();
  const { role, text } = message;
  const fromUser = role === "user";
  const response = "cardResponse" in message ? message.cardResponse : undefined;
  const align = fromUser ? "end" : "start";
  const attachments = attachmentContext && "id" in message && (message.attachments?.length || (!fromUser && message.citations?.length))
    ? { ...attachmentContext, message } : undefined;

  return <Message align={align} role="group" aria-label={translate(locale, fromUser ? "conversation.userMessage" : "conversation.botMessage")}>
    <MessageContent>
      {response ? <ActionAnswer answer={response} />
        : !fromUser && "id" in message ? <AssistantMarkdown text={text} reply attachments={attachments} /> : <Bubble align={align} variant={fromUser ? "secondary" : "muted"}>
        <BubbleContent>{fromUser ? <p className="whitespace-pre-wrap">{text}</p> : <AssistantMarkdown text={text} />}</BubbleContent>
      </Bubble>}
      {fromUser && attachments && <AgentMessageAttachments {...attachments} />}
      {!fromUser && onSource && attachmentContext?.connected && "id" in message && message.sourceLinks?.map(link =>
        (!bots || bots.some(bot => bot.id === link.botId)) &&
        <SourceButton key={link.id} context={attachmentContext} message={message.id} link={link} onSource={onSource} />)}
      {children}
    </MessageContent>
  </Message>;
}

function WorkNotice({ work, retry, disabled }: { work: AgentWork; retry: () => void; disabled: boolean }) {
  const problem = getWorkNoticeProblem(work);
  if (!problem) return null;
  return <ProblemDisplay problem={problem} busy={disabled} {...(isRetryableInfrastructure(problem) && { retry })} />;
}

const approvalLabel = {
  allowed: "conversation.approval.allowed",
  denied: "conversation.approval.denied",
  stale: "conversation.approval.expired",
} as const;

export function ConversationApproval({ approval, disabled, respond }: {
  approval: BotApproval;
  disabled: boolean;
  respond: (id: string, decision: ApprovalDecision) => Promise<boolean>;
}) {
  const { locale } = useDisplayLanguage();
  if (approval.status === "pending") return <ApprovalPrompt approval={approval} disabled={disabled} respond={respond} />;

  const target = approvalTargetLabel(locale, approval);
  const summary = translate(locale, "conversation.approval.summary", {
    tool: approval.tool,
    target,
    operation: approval.credentialDetail?.method ?? approvalOperation(locale, approval),
  });
  return <Collapsible className="min-w-0">
    <CollapsibleTrigger render={<Button variant="ghost" className="h-auto w-full min-w-0 justify-start py-1 text-start" />}>
      <span className="flex min-w-0 flex-1 flex-wrap items-center gap-x-2 gap-y-1">
        <Badge variant="outline">{translate(locale, approvalLabel[approval.status])}</Badge>
        <span className="min-w-32 flex-1 truncate text-muted-foreground">{summary}</span>
        {approval.credentialDetail?.plaintextCommandAccess && <Badge variant="secondary">
          {translate(locale, "conversation.approval.plaintextAccess")}
        </Badge>}
      </span>
      <span className="sr-only">{translate(locale, "conversation.approval.details")}</span>
      <ChevronDownIcon data-icon="inline-end" className="group-aria-expanded/button:rotate-180" />
    </CollapsibleTrigger>
    <CollapsibleContent className="flex flex-col gap-1 px-3 pt-1 text-sm text-muted-foreground">
      <ItemDescription className="line-clamp-none wrap-break-word">
        {translate(locale, "conversation.approval.target", { target })}
      </ItemDescription>
      <ApprovalDetails approval={approval} />
    </CollapsibleContent>
  </Collapsible>;
}

function ApprovalDetails({ approval }: { approval: BotApproval }) {
  const { locale } = useDisplayLanguage();
  const detail = approval.credentialDetail;
  return <>
    <ItemDescription className="line-clamp-none wrap-break-word whitespace-pre-wrap">
      {detail?.method && detail.targetHost ? `${detail.method} ${detail.targetHost}` : approvalOperation(locale, approval)}
      {detail && <>
        {"\n"}{detail.plaintextCommandAccess && detail.credentialLabels.length === detail.fieldNames.length
          ? detail.fieldNames.map((field, index) => `METHEUS_CREDENTIAL_FILE_${index + 1}: ${JSON.stringify(detail.credentialLabels[index])} / ${JSON.stringify(field)}`).join("\n")
          : <>{translate(locale, "conversation.activity.credentials", { labels: detail.credentialLabels.join(", ") })}{"\n"}
            {translate(locale, "conversation.activity.fields", { fields: detail.fieldNames.join(", ") })}</>}
        {detail.plaintextCommandAccess && <>{"\n"}{translate(locale, "conversation.activity.plaintextWarning")}</>}
      </>}
    </ItemDescription>
    {approval.resolution && <ProblemDisplay problem={approval.resolution} variant="inline" />}
    {typeof approval.reason === "string"
      ? <p className="wrap-break-word whitespace-pre-wrap">{approval.reason}</p>
      : <ProblemDisplay problem={approval.reason} variant="inline" />}
  </>;
}

export function ApprovalPrompt({ approval, disabled, respond }: {
  approval: BotApproval;
  disabled: boolean;
  respond: (id: string, decision: ApprovalDecision) => Promise<boolean>;
}) {
  const { locale } = useDisplayLanguage();
  const [sending, setSending] = useState(false);

  async function decide(decision: ApprovalDecision) {
    setSending(true);
    if (!await respond(approval.id, decision)) setSending(false);
  }

  return <Item variant="outline" size="sm" aria-label={translate(locale, "conversation.activity.approvalRequestedFor", { tool: approval.tool })}>
    <ItemContent className="min-w-0 basis-52">
      <ItemTitle>{translate(locale, "conversation.activity.botRequestsTool", { bot: approval.botName, tool: approval.tool })}</ItemTitle>
      <div className="text-muted-foreground">
        <ItemDescription className="line-clamp-none wrap-break-word">{approvalTargetLabel(locale, approval)}</ItemDescription>
        <ApprovalDetails approval={approval} />
      </div>
      {"outcomeUnknown" in approval && approval.outcomeUnknown === true && <Alert variant="destructive">
        <CircleAlertIcon />
        <AlertDescription>{translate(locale, "conversation.approval.outcomeUnknown")}</AlertDescription>
      </Alert>}
    </ItemContent>
    <ItemActions>
      <Button size="sm" variant="outline" disabled={disabled || sending} onClick={() => void decide("deny")}>{translate(locale, "conversation.activity.deny")}</Button>
      <Button size="sm" disabled={disabled || sending} onClick={() => void decide("approve")}>{translate(locale, "conversation.activity.approveOnce")}</Button>
    </ItemActions>
  </Item>;
}
