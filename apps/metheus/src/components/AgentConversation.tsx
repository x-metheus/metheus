import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import { ArrowDownIcon, ArrowUpIcon, BotIcon, CheckIcon, ChevronDownIcon, CircleAlertIcon, ClockIcon, PaperclipIcon, RefreshCwIcon, WrenchIcon, XIcon } from "@/components/icons";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { AlertDialog, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle, AlertDialogTrigger } from "@/components/ui/alert-dialog";
import { Attachment, AttachmentAction, AttachmentActions, AttachmentContent, AttachmentGroup, AttachmentMedia, AttachmentTitle } from "@/components/ui/attachment";
import { Badge } from "@/components/ui/badge";
import { Bubble, BubbleContent } from "@/components/ui/bubble";
import { Button, buttonVariants } from "@/components/ui/button";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import { Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle } from "@/components/ui/empty";
import { InputGroup, InputGroupAddon, InputGroupButton, InputGroupTextarea } from "@/components/ui/input-group";
import { Item, ItemActions, ItemContent, ItemDescription, ItemTitle } from "@/components/ui/item";
import { Marker, MarkerContent, MarkerIcon } from "@/components/ui/marker";
import { Message, MessageContent } from "@/components/ui/message";
import { MessageScroller, MessageScrollerButton, MessageScrollerContent, MessageScrollerItem, MessageScrollerProvider, MessageScrollerViewport, useMessageScroller } from "@/components/ui/message-scroller";
import { Spinner } from "@/components/ui/spinner";
import { Trace, TraceDescription, TraceIcon, TraceLine, TraceTitle } from "@/components/ui/trace";
import { attachmentAccept } from "../lib/agentAttachments.ts";
import { workNeedsProvider, type AgentBot, type AgentMessage, type AgentSettings, type AgentWork, type ApprovalDecision, type BotApproval, type ToolProgress } from "../lib/agentDaemon.ts";
import { mapToolStatusToTrace, useConversationSession, type ConversationFeed } from "../lib/conversationSession.ts";
import type { ConnectionScope } from "../lib/generated/bindings.ts";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { problemField } from "../lib/problems.ts";
import type { CachedConversationTimeline } from "../lib/timelineCache.ts";
import { AgentMessageAttachments, type MessageAttachmentContext } from "./AgentMessageAttachments.tsx";
import { AssistantMarkdown } from "./AssistantMarkdown.tsx";
import { BotCard } from "./BotCard.tsx";
import { BotQuestionCard } from "./BotQuestionCard.tsx";
import { CredentialRequestCard } from "./CredentialRequestCard.tsx";
import { ProblemDisplay } from "./ProblemDisplay.tsx";
import { ProviderSetupAlert } from "./ProviderSetupAction.tsx";

export { BotQuestionCard } from "./BotQuestionCard.tsx";

const workLabel = {
  queued: "conversation.activity.queued",
  running: "conversation.activity.working",
  waiting: "conversation.activity.waiting",
  completed: "conversation.activity.completed",
  failed: "conversation.activity.workFailed",
  interrupted: "conversation.activity.workInterrupted",
} as const;

const toolLabel = {
  running: "conversation.activity.running",
  completed: "conversation.activity.completed",
  failed: "conversation.activity.failed",
  cancelled: "conversation.activity.cancelled",
  interrupted: "conversation.activity.interrupted",
} as const;

const earlierScrollThreshold = 96;

export function AgentConversationView({ bot, baseUrl, scope, feed, cache, unconfiguredSettings, onMissing, onScheduledTasksChanged, onBotChanged, target, onTargetReached }: {
  bot: AgentBot;
  baseUrl: string;
  scope?: ConnectionScope;
  feed: ConversationFeed;
  cache?: CachedConversationTimeline | undefined;
  unconfiguredSettings?: AgentSettings | undefined;
  onMissing: (botId: string, problem?: DisplayProblem) => void;
  onScheduledTasksChanged: (botId: string) => void;
  onBotChanged?: (bot: AgentBot) => void;
  target: { messageId: string } | undefined;
  onTargetReached?: (target: { messageId: string }) => void;
}) {
  const { locale } = useDisplayLanguage();
  const session = useConversationSession(bot.id, feed, { cache, scope, onMissing, onScheduledTasksChanged, onBotChanged, target });
  const picker = useRef<HTMLInputElement>(null);
  const messageInput = useRef<HTMLTextAreaElement>(null);
  const composerId = useId();
  const composerProblem = typeof session.error === "object" ? session.error : undefined;
  const messageProblem = problemField(composerProblem, "text", composerId);
  const attachmentProblem = problemField(composerProblem, "attachments", composerId);
  const lastScrollTop = useRef(0);
  const { timeline, provisional, connection, attachments, loadingEarlier, loadEarlier } = session;
  const composerDisabled = session.composerDisabled || unconfiguredSettings !== undefined;
  const working = [...session.work.values()].some(work => work.status === "running" || work.status === "waiting" ||
    (work.status === "queued" && unconfiguredSettings === undefined && !workNeedsProvider(work)));
  const readyForMessage = !composerDisabled && session.draft.trim().length > 0;
  const { name, duties } = session.bot ?? bot;
  const { pending, waitingForUser, targetAnchor } = session;
  const showActivity = working && !waitingForUser;

  function renderPart(part: (typeof timeline)[number]) {
    switch (part.kind) {
      case "tools": {
        const id = `tools-${part.tools[0]?.id}`;
        return <MessageScrollerItem key={id} messageId={id}>
          <Trace aria-label={translate(locale, "conversation.activity.tools")}>
            {part.tools.map(tool => <ToolActivity key={tool.id} tool={tool}
              disabled={connection !== "connected"} retry={() => session.retryTool(tool)} />)}
          </Trace>
        </MessageScrollerItem>;
      }
      case "approval": {
        const { approval } = part;
        const id = `approval-${approval.id}`;
        return <MessageScrollerItem key={id} messageId={id}>
          <ConversationApproval approval={approval} disabled={connection !== "connected"} respond={session.respondApproval} />
        </MessageScrollerItem>;
      }
      case "credential_request": {
        const { request } = part;
        const id = `credential-request-${request.id}`;
        return <MessageScrollerItem key={id} messageId={id} id={id} tabIndex={-1}>
          <CredentialRequestCard request={request} scope={scope ?? { expectedOrigin: baseUrl, connectionGeneration: "0" }} disabled={connection !== "connected"} />
        </MessageScrollerItem>;
      }
      case "response-work": {
        const { work } = part;
        return <MessageScrollerItem key={work.messageId} messageId={String(work.messageId)}>
          <WorkNotice work={work} retry={() => void session.retry(work.messageId)} />
        </MessageScrollerItem>;
      }
      case "message": {
        const { message } = part;
        const work = session.work.get(message.id);
        return <MessageScrollerItem key={message.id} messageId={String(message.id)}>
          <ConversationMessage message={message} attachmentContext={{
            botId: bot.id, scope, connected: connection === "connected", reuseDisabled: composerDisabled, onReuse: session.attach,
          }}>
            {part.cards?.map(({ card, messageId, outcome }) => {
              const feedback = session.cardResponseFeedback;
              const target = feedback?.input.card;
              const controls = {
                disabled: session.composerDisabled || Boolean(session.cardSubmission?.submitting),
                attempt: session.cardSubmission?.request,
                feedback: target?.messageId === messageId && target.cardId === card.id ? feedback : undefined,
                reload: session.reloadConversation,
                respond: session.respondToCard,
              };
              if (card.kind === "bot_card") return <BotCard key={card.id} card={card} messageId={messageId} outcome={outcome} {...controls} />;
              if (outcome !== undefined) return <BotQuestionCard key={card.id} question={{ card, messageId, outcome }} {...controls} />;
            })}
            {work && work.status !== "running" && work.status !== "completed" &&
              <WorkNotice work={work} retry={() => void session.retry(message.id)} />}
          </ConversationMessage>
        </MessageScrollerItem>;
      }
    }
  }

  return <section aria-label={translate(locale, "conversation.withBot", { name })} className="flex h-full min-h-0 flex-col">
    {connection === "offline" && <div className="mx-auto w-full max-w-3xl px-4 pt-3 sm:px-8">
      <div className="flex flex-col gap-2">
        {session.connectionProblem && <ProblemDisplay problem={session.connectionProblem} actions={{ reload: session.reloadConversation }} />}
        <Alert role="status"><CircleAlertIcon /><AlertDescription>{translate(locale, "conversation.reconnecting")}</AlertDescription></Alert>
      </div>
    </div>}
    <MessageScrollerProvider autoScroll defaultScrollPosition="end">
      <MessageScroller className="flex-1">
        <MessageScrollerViewport aria-label={translate(locale, "conversation.timeline")} role="region" tabIndex={0} preserveScrollOnPrepend
          className="flex flex-col"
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
          {duties && <div className="mx-auto w-full max-w-3xl shrink-0 px-4 pt-6 sm:px-8">
            <Marker><MarkerIcon><BotIcon /></MarkerIcon><MarkerContent className="wrap-break-word">{duties}</MarkerContent></Marker>
          </div>}
          <MessageScrollerContent role="log" aria-label={translate(locale, "conversation.messages")} className="mx-auto w-full max-w-3xl min-h-0 flex-[1_0_auto] gap-6 px-4 py-6 sm:px-8">
            {timeline.length === 0 && pending.length === 0 && provisional.size === 0 && <MessageScrollerItem messageId="empty" className="flex flex-1 items-center">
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
            {timeline.map(renderPart)}
            {(provisional.size > 0 || showActivity) && <MessageScrollerItem messageId="streaming-reply" className="flex flex-col gap-2">
              {[...provisional].map(([turnId, text]) => text &&
                <ConversationMessage key={turnId} message={{ role: "assistant", text }} />)}
              {showActivity && <Marker role="status">
                <MarkerIcon><BotIcon /></MarkerIcon>
                <MarkerContent className="shimmer motion-reduce:shimmer-none">
                  {session.activityStatus?.text ?? translate(locale, "conversation.activityStatus.working")}
                </MarkerContent>
              </Marker>}
            </MessageScrollerItem>}
            {pending.map(renderPart)}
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
      {session.error && <ProblemDisplay problem={session.error} id={messageProblem.id} />}
      <InputGroup className="overflow-hidden">
        {attachments.length > 0 && <InputGroupAddon align="block-start" className="min-w-0">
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
          </AttachmentGroup>
        </InputGroupAddon>}
        <InputGroupTextarea ref={messageInput} aria-label={translate(locale, "conversation.message")} placeholder={translate(locale, "conversation.messageBot", { name })} className="max-h-40 min-h-14 px-3" rows={2}
          value={session.draft} onChange={event => session.setDraft(event.target.value)} disabled={composerDisabled}
          {...messageProblem.control}
          onKeyDown={event => {
            if (event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing) return;
            event.preventDefault();
            if (!event.repeat && readyForMessage) void session.send();
          }} />
        <InputGroupAddon align="block-end" className="flex-wrap justify-between gap-2">
          <InputGroupButton size="icon-sm" aria-label={translate(locale, "conversation.attachFiles")} title={translate(locale, "conversation.attachFiles")}
            aria-describedby={attachmentProblem.control["aria-describedby"]}
            disabled={composerDisabled} onClick={() => picker.current?.click()}><PaperclipIcon /></InputGroupButton>
          <InputGroupButton type="submit" variant="default" size="icon-sm" aria-label={translate(locale, "conversation.sendMessage")} title={translate(locale, "conversation.sendMessage")} disabled={!readyForMessage}>
            {session.submitting ? <Spinner /> : <ArrowUpIcon />}
          </InputGroupButton>
        </InputGroupAddon>
      </InputGroup>
    </form>
  </section>;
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

export function ConversationMessage({ message, children, attachmentContext }: {
  message: AgentMessage | { role: "assistant"; text: string };
  children?: ReactNode;
  attachmentContext?: Omit<MessageAttachmentContext, "message">;
}) {
  const { locale } = useDisplayLanguage();
  const { role, text } = message;
  const fromUser = role === "user";
  const align = fromUser ? "end" : "start";
  const attachments = attachmentContext && "id" in message && message.attachments?.length
    ? { ...attachmentContext, message } : undefined;

  return <Message align={align} role="group" aria-label={translate(locale, fromUser ? "conversation.userMessage" : "conversation.botMessage")}>
    <MessageContent>
      {!fromUser && "id" in message ? <AssistantMarkdown text={text} reply attachments={attachments} /> : <Bubble align={align} variant={fromUser ? "secondary" : "outline"}>
        <BubbleContent>{fromUser ? <p className="whitespace-pre-wrap">{text}</p> : <AssistantMarkdown text={text} />}</BubbleContent>
      </Bubble>}
      {fromUser && attachments && <AgentMessageAttachments {...attachments} />}
      {children}
    </MessageContent>
  </Message>;
}

function WorkNotice({ work, retry }: { work: AgentWork; retry: () => void }) {
  const { locale } = useDisplayLanguage();
  if (work.problem) {
    return <ProblemDisplay problem={work.problem} actions={work.status === "interrupted" ? { retry } : {}} />;
  }
  const label = work.reason === "provider_unconfigured" ? "conversation.activity.modelUnconfigured"
    : Object.hasOwn(workLabel, work.status) ? workLabel[work.status as keyof typeof workLabel] : undefined;
  return <Marker>
    <MarkerIcon>{work.status === "failed" || work.status === "interrupted" ? <CircleAlertIcon /> : <ClockIcon />}</MarkerIcon>
    <MarkerContent>{label ? translate(locale, label) : work.status}</MarkerContent>
    {work.status === "interrupted" && <Button size="xs" variant="outline" onClick={retry}>
      <RefreshCwIcon data-icon="inline-start" /> {translate(locale, "conversation.activity.retryWork")}
    </Button>}
  </Marker>;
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

  const summary = translate(locale, "conversation.approval.summary", {
    tool: approval.tool,
    target: approval.target,
    operation: approval.credentialDetail?.method ?? approval.operation,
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
        {translate(locale, "conversation.approval.target", { target: approval.target })}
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
      {detail?.method && detail.targetHost ? `${detail.method} ${detail.targetHost}` : approval.operation}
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
        <ItemDescription className="line-clamp-none wrap-break-word">{approval.target}</ItemDescription>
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

export function ToolActivity({ tool, disabled, retry }: {
  tool: ToolProgress;
  disabled: boolean;
  retry: () => Promise<void>;
}) {
  const { locale } = useDisplayLanguage();
  const [open, setOpen] = useState(false);
  const [sending, setSending] = useState(false);
  const cancel = useRef<HTMLButtonElement>(null);
  const status = mapToolStatusToTrace(tool.status);
  const kind = tool.kind === "precheck" || tool.kind === "scheduled_task" ? tool.kind
    : tool.subagent ? "subagent" : "tool";
  const activityIcon = kind === "subagent" || kind === "scheduled_task" ? BotIcon : WrenchIcon;
  const Icon = tool.status === "completed" ? CheckIcon : status === "error" ? CircleAlertIcon : activityIcon;
  const name = kind === "precheck" ? translate(locale, "conversation.activity.precheck", { name: tool.name })
    : kind === "scheduled_task" ? translate(locale, "conversation.activity.scheduledTask", { name: tool.name })
    : kind === "subagent" ? translate(locale, "conversation.activity.subagent", { name: tool.name }) : tool.name.replace(/^desktop_/, "");
  const label = `${name} (${tool.id.slice(0, 8)})`;
  const retryUsesVault = tool.credentialRecovery && (!tool.problem || tool.problem.code === "tool_vault_credential_missing"
    || tool.problem.code === "tool_vault_approval_required");
  return <div id={`tool-${tool.id}`} tabIndex={-1} className="flex max-w-full flex-col gap-1">
    <div className="flex flex-wrap items-center gap-2">
      <TraceLine {...(status ? { status } : {})}>
        <TraceIcon>{status === "running" ? <Spinner /> : <Icon />}</TraceIcon>
        <TraceTitle title={name}>{tool.retryOf ? translate(locale, "conversation.activity.retryOf", { name }) : name}</TraceTitle>
        <TraceDescription>{translate(locale, toolLabel[tool.status])}{tool.device ? ` · ${tool.device}` : ""}{tool.retry ? ` · ${tool.id.slice(0, 8)}` : ""}</TraceDescription>
      </TraceLine>
      {!tool.problem && tool.credentialRecovery && tool.retry && <a href="#/settings/credential-vault"
        className={buttonVariants({ variant: "outline", size: "xs" })}>{translate(locale, "conversation.activity.openCredentialVault")}</a>}
      {tool.retry && <AlertDialog open={open} onOpenChange={setOpen}>
        <AlertDialogTrigger render={<Button size="xs" variant="outline" disabled={disabled || sending} />}
          aria-label={translate(locale, "conversation.retryAction", { label })}>{translate(locale, "conversation.retry")}</AlertDialogTrigger>
        <AlertDialogContent initialFocus={cancel}>
          <AlertDialogHeader>
            <AlertDialogTitle>{translate(locale, "conversation.activity.retryPrompt", { label })}</AlertDialogTitle>
            <AlertDialogDescription>
              {translate(locale, retryUsesVault ? "conversation.activity.retryCredentialHint"
                : kind === "scheduled_task" ? "conversation.activity.retryScheduledActionHint"
                : kind === "subagent" ? "conversation.activity.retrySubagentHint" : "conversation.activity.retryToolHint")}
              {tool.retry.outcomeUnknown && <> {translate(locale, "conversation.activity.retryUnknownOutcome")}</>}
              {tool.retry.desktop && <> {translate(locale, "conversation.activity.retryDesktopHint", {
                device: tool.device ?? translate(locale, "conversation.activity.originalDesktop"),
              })}</>}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <Button ref={cancel} variant="outline" onClick={() => setOpen(false)}>{translate(locale, "conversation.cancel")}</Button>
            <Button disabled={disabled || sending} onClick={async () => {
              setOpen(false);
              setSending(true);
              try { await retry(); } finally { setSending(false); }
            }}>{translate(locale, "conversation.activity.confirmRetry")}</Button>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>}
    </div>
    {tool.problem ? <div className="wrap-break-word pl-6 text-sm text-muted-foreground">
      <ProblemDisplay problem={tool.problem} variant="inline" />
    </div> : tool.reason && <p className="wrap-break-word pl-6 text-sm text-muted-foreground">{tool.reason}</p>}
  </div>;
}
