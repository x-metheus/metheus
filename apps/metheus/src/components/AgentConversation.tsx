import { useEffect, useRef, useState, type ReactNode } from "react";
import { ArrowUpIcon, BotIcon, CheckIcon, CircleAlertIcon, ClockIcon, PaperclipIcon, RefreshCwIcon, WrenchIcon, XIcon } from "@/components/icons";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { AlertDialog, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle, AlertDialogTrigger } from "@/components/ui/alert-dialog";
import { Attachment, AttachmentAction, AttachmentActions, AttachmentContent, AttachmentGroup, AttachmentMedia, AttachmentTitle } from "@/components/ui/attachment";
import { Badge } from "@/components/ui/badge";
import { Bubble, BubbleContent } from "@/components/ui/bubble";
import { Button, buttonVariants } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardFooter, CardHeader, CardTitle } from "@/components/ui/card";
import { Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle } from "@/components/ui/empty";
import { InputGroup, InputGroupAddon, InputGroupButton, InputGroupTextarea } from "@/components/ui/input-group";
import { Item, ItemActions, ItemContent, ItemDescription, ItemTitle } from "@/components/ui/item";
import { Marker, MarkerContent, MarkerIcon } from "@/components/ui/marker";
import { Message, MessageContent } from "@/components/ui/message";
import { MessageScroller, MessageScrollerButton, MessageScrollerContent, MessageScrollerItem, MessageScrollerProvider, MessageScrollerViewport, useMessageScroller } from "@/components/ui/message-scroller";
import { Spinner } from "@/components/ui/spinner";
import { Trace, TraceDescription, TraceIcon, TraceLine, TraceTitle } from "@/components/ui/trace";
import { attachmentAccept } from "../lib/agentAttachments.ts";
import type { AgentBot, AgentMessage, AgentWork, ApprovalDecision, BotApproval, BotQuestion, CardSelection, ToolProgress } from "../lib/agentDaemon.ts";
import { mapToolStatusToTrace, useConversationSession, type ConversationFeed, type ConversationQuestion } from "../lib/conversationSession.ts";
import { getShell } from "../lib/shell.ts";
import type { CachedConversationTimeline } from "../lib/timelineCache.ts";
import { AgentMessageAttachments, type MessageAttachmentContext } from "./AgentMessageAttachments.tsx";
import { AssistantMarkdown } from "./AssistantMarkdown.tsx";
import { BotCard } from "./BotCard.tsx";
import { CredentialRequestCard } from "./CredentialRequestCard.tsx";

const workLabel = {
  queued: "Queued",
  running: "Working",
  waiting: "Waiting for delegated work",
  completed: "Completed",
  failed: "Work failed",
  interrupted: "Work interrupted",
};

const toolLabel = {
  running: "Running",
  completed: "Completed",
  failed: "Failed",
  cancelled: "Cancelled",
  interrupted: "Interrupted",
};

const approvalLabel = { pending: "Approval requested", allowed: "Allowed", denied: "Denied", stale: "Approval expired" };
const earlierScrollThreshold = 96;

export function AgentConversationView({ bot, feed, cache, onMissing, onScheduledTasksChanged, target }: {
  bot: AgentBot;
  feed: ConversationFeed;
  cache?: CachedConversationTimeline | undefined;
  onMissing: (botId: string) => void;
  onScheduledTasksChanged: (botId: string) => void;
  target: { messageId: string } | undefined;
}) {
  const session = useConversationSession(bot.id, feed, { cache, onMissing, onScheduledTasksChanged });
  const picker = useRef<HTMLInputElement>(null);
  const lastScrollTop = useRef(0);
  const { timeline, provisional, connection, composerDisabled, attachments, loadingEarlier, loadEarlier } = session;
  const working = [...session.work.values()].some(work => work.status === "running");
  const readyForMessage = !composerDisabled && session.draft.trim().length > 0;
  const { name, duties } = session.bot ?? bot;
  const { pending, waitingForUser } = session;
  const toolTarget = target?.messageId.startsWith("tool-")
    ? [...timeline, ...pending].find(part => part.kind === "tools" && part.tools.some(tool => `tool-${tool.id}` === target.messageId))
    : undefined;
  const toolAnchor = toolTarget?.kind === "tools" ? `tools-${toolTarget.tools[0]?.id}` : undefined;

  function renderPart(part: (typeof timeline)[number]) {
    switch (part.kind) {
      case "tools": {
        const id = `tools-${part.tools[0]?.id}`;
        return <MessageScrollerItem key={id} messageId={id}>
          <Trace aria-label="Tool activity">
            {part.tools.map(tool => <ToolActivity key={tool.id} tool={tool}
              disabled={connection !== "connected"} retry={() => session.retryTool(tool)} />)}
          </Trace>
        </MessageScrollerItem>;
      }
      case "approval": {
        const { approval } = part;
        const id = `approval-${approval.id}`;
        return <MessageScrollerItem key={id} messageId={id}>
          {approval.status === "pending"
            ? <ApprovalPrompt approval={approval} disabled={connection !== "connected"} respond={session.respondApproval} />
            : <Trace aria-label="Approval decision">
              <TraceLine>
                <TraceIcon>{approval.status === "allowed" ? <CheckIcon /> : <CircleAlertIcon />}</TraceIcon>
                <TraceTitle>{`${approvalLabel[approval.status]} · ${approval.tool}`}</TraceTitle>
                <TraceDescription>{approval.target}</TraceDescription>
              </TraceLine>
              <p className="wrap-break-word pl-6 text-sm whitespace-pre-wrap text-muted-foreground"><ApprovalDetails approval={approval} /></p>
            </Trace>}
        </MessageScrollerItem>;
      }
      case "credential_request": {
        const { request } = part;
        const id = `credential-request-${request.id}`;
        return <MessageScrollerItem key={id} messageId={id} id={id} tabIndex={-1}>
          <CredentialRequestCard request={request} daemon={getShell().service.baseUrl()} disabled={connection !== "connected"} />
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
            botId: bot.id, connected: connection === "connected", reuseDisabled: composerDisabled, onReuse: session.attach,
          }}>
            {part.questions?.map(question => <BotQuestionCard key={question.card.id} question={question}
              disabled={composerDisabled || Boolean(session.cardSubmission?.submitting)}
              attempt={session.cardSubmission?.request} respond={session.respondToCard} />)}
            {work && work.status !== "running" && work.status !== "completed" &&
              <WorkNotice work={work} retry={() => void session.retry(message.id)} />}
          </ConversationMessage>
        </MessageScrollerItem>;
      }
    }
  }

  return <section aria-label={`Conversation with ${name}`} className="flex h-full min-h-0 flex-col">
    {connection === "offline" && <div className="mx-auto w-full max-w-3xl px-4 pt-3 sm:px-8">
      <Alert role="status"><CircleAlertIcon /><AlertDescription>Connection lost. Reconnecting to the Agent Daemon…</AlertDescription></Alert>
    </div>}
    <MessageScrollerProvider autoScroll defaultScrollPosition="end">
      <MessageScroller className="flex-1">
        <MessageScrollerViewport aria-label="Conversation Timeline" role="region" tabIndex={0} preserveScrollOnPrepend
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
          <MessageScrollerContent role="log" aria-label="Messages" className="mx-auto w-full max-w-3xl min-h-0 flex-[1_0_auto] gap-6 px-4 py-6 sm:px-8">
            {timeline.length === 0 && pending.length === 0 && provisional.size === 0 && <MessageScrollerItem messageId="empty" className="flex flex-1 items-center">
              {session.hasHistory ? <Empty className="border-0">
                <EmptyHeader>
                  <EmptyMedia variant="icon"><BotIcon /></EmptyMedia>
                  <EmptyTitle>Start a Conversation with {name}</EmptyTitle>
                  <EmptyDescription>Send a message to give this Bot a job or ask for help.</EmptyDescription>
                </EmptyHeader>
              </Empty> : <p role="status" className="mx-auto flex items-center gap-2 text-sm text-muted-foreground">
                {connection !== "offline" && <Spinner />} {connection === "offline" ? "Waiting for a connection…" : "Loading Conversation…"}
              </p>}
            </MessageScrollerItem>}
            {timeline.map(renderPart)}
            {(provisional.size > 0 || (working && !waitingForUser)) && <MessageScrollerItem messageId="streaming-reply" className="flex flex-col gap-2">
              {[...provisional].map(([turnId, text]) => text &&
                <ConversationMessage key={turnId} message={{ role: "assistant", text }} />)}
              {working && !waitingForUser && <Marker role="status">
                <MarkerIcon><Spinner /></MarkerIcon>
                <MarkerContent>{workLabel.running}</MarkerContent>
              </Marker>}
            </MessageScrollerItem>}
            {pending.map(renderPart)}
          </MessageScrollerContent>
          {target && (!target.messageId.startsWith("tool-") || toolAnchor) &&
            <ConversationTarget target={target} anchorId={toolAnchor} />}
        </MessageScrollerViewport>
        {loadingEarlier && <p role="status" className="pointer-events-none absolute inset-x-0 top-2 mx-auto flex w-fit items-center gap-2 rounded-full border bg-background px-3 py-1 text-sm text-muted-foreground">
          <Spinner /> Loading older Conversation items…
        </p>}
        <MessageScrollerButton />
      </MessageScroller>
    </MessageScrollerProvider>
    <form aria-label="Message composer" className="mx-auto flex w-full max-w-3xl shrink-0 flex-col gap-2 px-4 pt-2 pb-4 sm:px-8"
      onSubmit={event => { event.preventDefault(); void session.send(); }}
      onDragOver={event => {
        if (!event.dataTransfer.types.includes("Files")) return;
        event.preventDefault();
        event.dataTransfer.dropEffect = composerDisabled ? "none" : "copy";
      }}
      onDrop={event => {
        if (!event.dataTransfer.files.length) return;
        event.preventDefault();
        session.attach(Array.from(event.dataTransfer.files));
      }}>
      <input ref={picker} type="file" accept={attachmentAccept} multiple hidden disabled={composerDisabled} onChange={event => {
        session.attach(Array.from(event.currentTarget.files ?? []));
        event.currentTarget.value = "";
      }} />
      {session.error && <Alert variant="destructive" role="alert"><CircleAlertIcon /><AlertDescription>{session.error}</AlertDescription></Alert>}
      <InputGroup className="overflow-hidden">
        {attachments.length > 0 && <InputGroupAddon align="block-start" className="min-w-0">
          <AttachmentGroup className="w-full" aria-label="Draft attachments">
            {attachments.map((attachment, index) => <Attachment key={index} size="xs">
              <AttachmentMedia variant="icon"><PaperclipIcon /></AttachmentMedia>
              <AttachmentContent className="max-w-44"><AttachmentTitle title={attachment.name}>{attachment.name}</AttachmentTitle></AttachmentContent>
              <AttachmentActions><AttachmentAction aria-label={`Remove ${attachment.name}`} title={`Remove ${attachment.name}`} disabled={composerDisabled}
                onClick={() => session.removeAttachment(index)}><XIcon /></AttachmentAction></AttachmentActions>
            </Attachment>)}
          </AttachmentGroup>
        </InputGroupAddon>}
        <InputGroupTextarea aria-label="Message" placeholder={`Message ${name}…`} className="max-h-40 min-h-14 px-3" rows={2}
          value={session.draft} onChange={event => session.setDraft(event.target.value)} disabled={composerDisabled}
          onKeyDown={event => {
            if (event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing) return;
            event.preventDefault();
            if (!event.repeat && readyForMessage) void session.send();
          }} />
        <InputGroupAddon align="block-end" className="flex-wrap justify-between gap-2">
          <InputGroupButton size="icon-sm" aria-label="Attach files" title="Attach files" disabled={composerDisabled} onClick={() => picker.current?.click()}><PaperclipIcon /></InputGroupButton>
          <InputGroupButton type="submit" variant="default" size="icon-sm" aria-label="Send message" title="Send message" disabled={!readyForMessage}>
            {session.submitting ? <Spinner /> : <ArrowUpIcon />}
          </InputGroupButton>
        </InputGroupAddon>
      </InputGroup>
    </form>
  </section>;
}

function ConversationTarget({ target, anchorId }: { target: { messageId: string }; anchorId: string | undefined }) {
  const { scrollToMessage } = useMessageScroller();
  useEffect(() => {
    const item = document.getElementById(target.messageId);
    if (!item) return;
    scrollToMessage(anchorId ?? target.messageId);
    item.focus({ preventScroll: !anchorId });
  }, [target, anchorId, scrollToMessage]);
  return null;
}

export function ConversationMessage({ message, children, attachmentContext }: {
  message: AgentMessage | { role: "assistant"; text: string };
  children?: ReactNode;
  attachmentContext?: Omit<MessageAttachmentContext, "message">;
}) {
  const { role, text } = message;
  const fromUser = role === "user";
  const align = fromUser ? "end" : "start";
  const attachments = attachmentContext && "id" in message && message.attachments?.length
    ? { ...attachmentContext, message } : undefined;

  return <Message align={align} role="group" aria-label={fromUser ? "User message" : "Bot message"}>
    <MessageContent>
      {!fromUser && "id" in message ? <AssistantMarkdown text={text} reply attachments={attachments} /> : <Bubble align={align} variant={fromUser ? "secondary" : "outline"}>
        <BubbleContent>{fromUser ? <p className="whitespace-pre-wrap">{text}</p> : <AssistantMarkdown text={text} />}</BubbleContent>
      </Bubble>}
      {fromUser && attachments && <AgentMessageAttachments {...attachments} />}
      {!fromUser && "id" in message && message.cards?.map(card => card.kind === "bot_card" && <BotCard key={card.id} card={card} />)}
      {children}
    </MessageContent>
  </Message>;
}

export function BotQuestionCard({ question: { card, messageId, outcome }, disabled, attempt, respond }: {
  question: ConversationQuestion;
  disabled: boolean;
  attempt: CardSelection | undefined;
  respond: (input: CardSelection) => Promise<void>;
}) {
  const { question } = card;
  const promptId = `question-${card.id}`;
  const noticeId = `${promptId}-notice`;
  const skipped = outcome === "skipped";
  const pending = outcome === "pending";
  function renderOption(option: BotQuestion["question"]["options"][number]) {
    const retry = attempt?.card.cardId === card.id && attempt.selection.optionId === option.id;
    return <Button key={option.id} type="button" variant="outline" size="sm"
      className="h-auto min-h-7 justify-start whitespace-normal wrap-anywhere text-left"
      disabled={disabled || skipped || (Boolean(attempt) && !retry)}
      onClick={() => respond({ card: { messageId, cardId: card.id }, selection: { questionId: question.id, optionId: option.id } })}>
      {retry ? `Retry ${option.label}` : option.label}
    </Button>;
  }

  return <Card size="sm" role="group" aria-labelledby={promptId} aria-describedby={pending ? noticeId : undefined}
    data-skipped={skipped ? "" : undefined} className="w-fit max-w-full data-[skipped]:opacity-60">
    <CardHeader>
      <CardTitle id={promptId} className="wrap-anywhere">{question.prompt}</CardTitle>
      {skipped && <Badge variant="secondary">Skipped</Badge>}
    </CardHeader>
    <CardContent className="flex min-w-0 flex-col gap-2">
      {typeof outcome !== "string"
        ? <Badge className="h-auto max-w-full whitespace-normal wrap-anywhere">{outcome.botAuthored.optionLabel}</Badge>
        : <div className="flex flex-wrap gap-2">{question.options.map(renderOption)}</div>}
    </CardContent>
    {pending && <CardFooter>
      <CardDescription id={noticeId}>Answers are sent to the Bot and kept in the Conversation. Do not share passwords or one-time codes.</CardDescription>
    </CardFooter>}
  </Card>;
}

function WorkNotice({ work, retry }: { work: AgentWork; retry: () => void }) {
  return <Marker>
    <MarkerIcon>{work.status === "failed" || work.status === "interrupted" ? <CircleAlertIcon /> : <ClockIcon />}</MarkerIcon>
    <MarkerContent>{work.reason === "provider_unconfigured" ? "Queued until a model is configured" : workLabel[work.status]}</MarkerContent>
    {work.status === "interrupted" && <Button size="xs" variant="outline" onClick={retry}>
      <RefreshCwIcon data-icon="inline-start" /> Retry interrupted work
    </Button>}
  </Marker>;
}

function ApprovalDetails({ approval }: { approval: BotApproval }) {
  const detail = approval.credentialDetail;
  return <>
    {detail?.method && detail.targetHost ? `${detail.method} ${detail.targetHost}` : approval.operation}
    {detail && <>
      {detail.plaintextCommandAccess && detail.credentialLabels.length === detail.fieldNames.length
        ? detail.fieldNames.map((field, index) => `\nMETHEUS_CREDENTIAL_FILE_${index + 1}: ${JSON.stringify(detail.credentialLabels[index])} / ${JSON.stringify(field)}`).join("")
        : `\nCredentials: ${detail.credentialLabels.join(", ")}\nFields: ${detail.fieldNames.join(", ")}`}
      {detail.plaintextCommandAccess && "\nThe command process will read plaintext credentials and may copy or return them to the Bot."}
    </>}
    {"\n"}{approval.reason}
  </>;
}

export function ApprovalPrompt({ approval, disabled, respond }: {
  approval: BotApproval;
  disabled: boolean;
  respond: (id: string, decision: ApprovalDecision) => Promise<boolean>;
}) {
  const [sending, setSending] = useState(false);

  async function decide(decision: ApprovalDecision) {
    setSending(true);
    if (!await respond(approval.id, decision)) setSending(false);
  }

  return <Item variant="outline" size="sm" aria-label={`Approval requested for ${approval.tool}`}>
    <ItemContent className="min-w-0 basis-52">
      <ItemTitle>{approval.botName} requests {approval.tool}</ItemTitle>
      <ItemDescription className="line-clamp-none wrap-break-word whitespace-pre-wrap">
        {approval.target}{"\n"}<ApprovalDetails approval={approval} />
      </ItemDescription>
    </ItemContent>
    <ItemActions>
      <Button size="sm" variant="outline" disabled={disabled || sending} onClick={() => void decide("deny")}>Deny</Button>
      <Button size="sm" disabled={disabled || sending} onClick={() => void decide("approve")}>Approve once</Button>
    </ItemActions>
  </Item>;
}

function ToolActivity({ tool, disabled, retry }: {
  tool: ToolProgress;
  disabled: boolean;
  retry: () => Promise<void>;
}) {
  const [open, setOpen] = useState(false);
  const [sending, setSending] = useState(false);
  const cancel = useRef<HTMLButtonElement>(null);
  const status = mapToolStatusToTrace(tool.status);
  const activityIcon = tool.subagent ? BotIcon : WrenchIcon;
  const Icon = tool.status === "completed" ? CheckIcon : status === "error" ? CircleAlertIcon : activityIcon;
  const name = tool.subagent ? `Subagent “${tool.name}”` : tool.name.replace(/^desktop_/, "");
  const label = `${name} (${tool.id.slice(0, 8)})`;
  return <div id={`tool-${tool.id}`} tabIndex={-1} className="flex max-w-full flex-col gap-1">
    <div className="flex flex-wrap items-center gap-2">
      <TraceLine {...(status ? { status } : {})}>
        <TraceIcon>{status === "running" ? <Spinner /> : <Icon />}</TraceIcon>
        <TraceTitle title={name}>{tool.retryOf ? `Retry of ${name}` : name}</TraceTitle>
        <TraceDescription>{toolLabel[tool.status]}{tool.device ? ` · ${tool.device}` : ""}{tool.retry ? ` · ${tool.id.slice(0, 8)}` : ""}</TraceDescription>
      </TraceLine>
      {tool.credentialRecovery && tool.retry && <a href="#/settings/credential-vault"
        className={buttonVariants({ variant: "outline", size: "xs" })}>Open Credential Vault Settings</a>}
      {tool.retry && <AlertDialog open={open} onOpenChange={setOpen}>
        <AlertDialogTrigger render={<Button size="xs" variant="outline" disabled={disabled || sending} />}
          aria-label={`Retry ${label}`}>Retry</AlertDialogTrigger>
        <AlertDialogContent initialFocus={cancel}>
          <AlertDialogHeader>
            <AlertDialogTitle>Retry {label}?</AlertDialogTitle>
            <AlertDialogDescription>
              {tool.credentialRecovery
                ? "This starts a fresh attempt with the original Run permissions and looks up the current Vault Credential."
                : tool.subagent
                  ? "This starts a fresh Subagent using the instructions in effect when the previous attempt failed."
                  : "This requests another attempt with the original inputs."}
              {tool.retry.outcomeUnknown && " The previous attempt may have already changed something outside the Conversation. Retrying may repeat those changes."}
              {tool.retry.desktop && ` You can confirm here. ${tool.device ?? "The original paired desktop"} must be connected and will ask for approval before running the call.`}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <Button ref={cancel} variant="outline" onClick={() => setOpen(false)}>Cancel</Button>
            <Button disabled={disabled || sending} onClick={async () => {
              setOpen(false);
              setSending(true);
              try { await retry(); } finally { setSending(false); }
            }}>Confirm retry</Button>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>}
    </div>
    {tool.reason && <p className="wrap-break-word pl-6 text-sm text-muted-foreground">{tool.reason}</p>}
  </div>;
}
