import { replaceEqualDeep } from "@tanstack/react-query";
import { useLayoutEffect, useMemo, useRef, useState } from "react";
import { BotIcon, ChevronDownIcon } from "@/components/icons";
import { Button } from "@/components/ui/button";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import { Item, ItemContent, ItemTitle } from "@/components/ui/item";
import { agentDaemon, DaemonError, type AgentBot, type Collaboration, type CollaborationAction } from "../lib/agentDaemon.ts";
import { sourceLocation } from "../lib/botLibrary.ts";
import type { LibraryCitation } from "../lib/generated/daemonApi.ts";
import type { ConnectionScope } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { Locale } from "../lib/i18n/locale.ts";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { isCurrentConnection } from "../lib/pairing.ts";
import { problemFromError } from "../lib/problems.ts";
import { LibraryPreviews, LibraryPreviewTrigger } from "./LibraryPreview.tsx";
import { ProblemDisplay } from "./ProblemDisplay.tsx";

type Props = {
  card: Collaboration;
  scope: ConnectionScope;
  connected: boolean;
  openGroup: boolean;
  isCurrent: (card: Collaboration) => boolean;
};

function statusLabel(locale: Locale, { progress }: Collaboration) {
  if (progress.status === "stopped") return translate(locale, `collaboration.${progress.reason}`);
  if (progress.status !== "completed") return translate(locale, `collaboration.${progress.status}`);
  const { report } = progress;
  const followUp = report.status === "stopped"
    ? translate(locale, "collaboration.followUp.stopped", { reason: translate(locale, `collaboration.${report.reason}`) })
    : translate(locale, `collaboration.followUp.${report.status}`);
  return `${translate(locale, "collaboration.completed")} · ${followUp}`;
}

function Limits({ card }: { card: Collaboration }) {
  const { locale } = useDisplayLanguage();
  const { budget, deadline } = card;
  const minutes = budget.durationMs % 60000 === 0;
  const duration = new Intl.NumberFormat(locale, { style: "unit", unit: minutes ? "minute" : "second" })
    .format(budget.durationMs / (minutes ? 60000 : 1000));
  const limits = <div className="text-xs text-muted-foreground">
    {(["review", "answer", "report"] as const).map(step => <p key={step}>{translate(locale, "collaboration.limit", {
      step: translate(locale, `collaboration.${step}`), calls: budget[step].calls.toLocaleString(locale),
      tokens: budget[step].outputTokens.toLocaleString(locale),
    })}</p>)}
  </div>;
  const label = translate(locale, "collaboration.limits", { duration });
  if (card.progress.status === "awaiting_approval") return <div>{label}{limits}</div>;
  return <details>
    <summary className="cursor-pointer text-muted-foreground">{label}</summary>
    {limits}
    {deadline !== null && <p>{translate(locale, "collaboration.deadline", { time: new Date(deadline).toLocaleString(locale) })}</p>}
  </details>;
}

export function hasActiveCollaborationWork({ progress, referencesUnavailable }: Collaboration) {
  if (referencesUnavailable || progress.status === "stopped") return false;
  return progress.status !== "completed" || progress.report.status === "queued" || progress.report.status === "running";
}

function Decisions({ card, connected, scope, isCurrent, openGroup }: Props) {
  const { locale } = useDisplayLanguage();
  const [error, setError] = useState<DisplayProblem>();
  const [busy, setBusy] = useState(false);
  const active = useRef(false);
  useLayoutEffect(() => () => { active.current = false; }, []);
  const outgoing = card.direction === "outgoing";
  const proposal = outgoing && card.progress.status === "awaiting_approval";
  const disabled = busy || !connected || !isCurrentConnection(scope);
  async function decide(action: CollaborationAction) {
    if (active.current || disabled || !isCurrentConnection(scope) || !isCurrent(card)) return;
    if (card.referencesUnavailable && action !== "cancel_group") return;
    active.current = true;
    setBusy(true);
    setError(undefined);
    try {
      await agentDaemon.collaborationAction(outgoing ? card.sender : card.recipient, card.id, card.version, action, scope);
      // Only a new native projection can confirm the decision and unlock another action.
    } catch (cause) {
      if (!active.current || !isCurrentConnection(scope) || !isCurrent(card)) return;
      if (!(cause instanceof DaemonError && cause.code === "collaboration_stale")) {
        active.current = false;
        setBusy(false);
      }
      setError(problemFromError(cause));
    }
  }
  const finished = !hasActiveCollaborationWork(card);
  if (finished && !openGroup) return null;
  return <>
    <div className="flex flex-wrap gap-2">
      {proposal && !finished && <>
        <Button size="sm" disabled={disabled} onClick={() => void decide("approve")}>{translate(locale, "collaboration.approve")}</Button>
        <Button size="sm" variant="outline" disabled={disabled} onClick={() => void decide("decline")}>{translate(locale, "collaboration.decline")}</Button>
      </>}
      {!finished && <Button size="sm" variant="outline" disabled={disabled} onClick={() => void decide("cancel")}>
        {translate(locale, proposal ? "collaboration.withdraw" : card.progress.status === "completed" ? "collaboration.cancelReport" : "collaboration.cancel")}
      </Button>}
      {openGroup && <Button size="sm" variant="ghost" disabled={disabled} className="h-auto max-w-full whitespace-normal"
        onClick={() => void decide("cancel_group")}>{translate(locale, "collaboration.cancel_group")}</Button>}
    </div>
    {error && <ProblemDisplay problem={error} variant="inline" />}
  </>;
}

export type NavigationResult = "opened" | "unavailable" | { retryable: DisplayProblem };
export type OpenCollaboration = (controller: AbortController, card: Collaboration, citation?: LibraryCitation) => Promise<NavigationResult>;

export function CollaborationCard({ bots, onOpen, requested, ...props }: Props & {
  bots: AgentBot[] | undefined;
  onOpen: OpenCollaboration | undefined;
  requested: LibraryCitation | undefined;
}) {
  const { locale } = useDisplayLanguage();
  const { card, scope, connected } = props;
  const { progress } = card;
  const sender = bots?.find(bot => bot.id === card.sender);
  const recipient = bots?.find(bot => bot.id === card.recipient);
  const outgoing = card.direction === "outgoing";
  const peer = outgoing ? recipient : sender;
  const unknown = translate(locale, "collaboration.unavailable");
  const direction = translate(locale, `collaboration.${card.direction}`, { bot: peer?.name ?? unknown });
  const peerId = outgoing ? card.recipient : card.sender;
  const [navigation, setNavigation] = useState<"busy" | NavigationResult>();
  const [missingCitation, setMissingCitation] = useState(false);
  const active = useRef<AbortController | null>(null);
  const unavailable = card.referencesUnavailable || (bots !== undefined && !peer);
  const available = connected && !unavailable && !!peer && isCurrentConnection(scope);
  useLayoutEffect(() => {
    setNavigation(undefined);
    return () => active.current?.abort();
  }, [available, card, scope]);
  async function open(citation?: LibraryCitation) {
    if (!available || !onOpen || active.current || !props.isCurrent(card)) return;
    const controller = new AbortController();
    active.current = controller;
    controller.signal.addEventListener("abort", () => {
      active.current = null;
      setNavigation(undefined);
    }, { once: true });
    setNavigation("busy");
    const result = await onOpen(controller, card, citation);
    if (controller.signal.aborted) return;
    active.current = null;
    if (props.isCurrent(card) && isCurrentConnection(scope)) setNavigation(result);
  }
  const canNavigate = available && !!onOpen && navigation !== "busy" && navigation !== "unavailable" && card.deadline !== null;
  function authorizedReference(citation: LibraryCitation) {
    return citation.botId === card.recipient && citation.documentId === card.source?.documentId &&
      citation.documentRevision === card.source.documentRevision && citation.documentRevision > 0;
  }
  // Keep the original citation for navigation and a stable display source for the preview dialog.
  const references = useMemo(() => available && progress.status === "completed" ? progress.citations.map((citation, index) => ({
    citation,
    source: citation.title ? citation : { ...citation, title: citation.documentId },
    method: progress.extraction_methods[index]!,
  })) : [], [available, progress]);
  // Revocation removes citations, but the extraction history still describes the answer.
  const uncertain = progress.status === "completed" && progress.extraction_methods.some(method => method !== "parser");
  const selected = requested && !outgoing && available
    ? references.findIndex(({ citation }) => authorizedReference(citation) && replaceEqualDeep(citation, requested) === citation) : -1;
  useLayoutEffect(() => {
    if (requested) setMissingCitation(selected < 0);
  }, [requested, selected]);
  function reference({ citation, source, method }: (typeof references)[number], index: number) {
    const matches = authorizedReference(citation);
    return <li key={index} className="flex min-w-0 flex-wrap items-center gap-1 [&>button]:mx-0">
      {matches && !outgoing && available
        ? <LibraryPreviews key={JSON.stringify([scope, index, citation])} scope={scope} botId={card.recipient}
            requested={selected === index ? source : undefined}><LibraryPreviewTrigger source={source} /></LibraryPreviews>
        : <Button size="xs" variant="secondary" disabled={!matches || !canNavigate || !outgoing}
            className="h-auto max-w-full whitespace-normal" onClick={() => void open(citation)}>
            <bdi className="min-w-0 wrap-anywhere">{matches
              ? [source.title, sourceLocation(locale, citation.locator)].filter(Boolean).join(" · ")
              : translate(locale, "library.unavailable")}</bdi>
          </Button>}
      {matches && <span className="text-xs text-muted-foreground">{translate(locale, `collaboration.extraction.${method}`)}</span>}
    </li>;
  }
  return <Item role="group" variant="outline" size="sm" aria-label={`${direction} · ${peerId}`}>
    <ItemContent className="min-w-0 gap-2 wrap-anywhere">
      <ItemTitle className="line-clamp-none max-w-full"><BotIcon /><bdi>{direction}</bdi></ItemTitle>
      <div className="text-xs text-muted-foreground"><bdi>{peerId}</bdi></div>
      <p role="status" className="font-medium">{statusLabel(locale, card)}</p>
      {!outgoing && <p>{translate(locale, "collaboration.outgoing", { bot: recipient?.name ?? unknown })} · <bdi>{card.recipient}</bdi></p>}
      <p>{translate(locale, `collaboration.${card.output}`)} · <bdi className="whitespace-pre-wrap">{card.task}</bdi></p>
      {available && card.source && <p>
        {card.source.title && <><bdi>{card.source.title}</bdi> · </>}
        <bdi>{card.source.documentId}</bdi> · {translate(locale, "collaboration.revision", {
          revision: card.source.documentRevision.toLocaleString(locale),
        })}
      </p>}
      <p>{translate(locale, "collaboration.destination", { bot: sender?.name ?? unknown })} · <bdi>{card.sender}</bdi></p>
      <Limits card={card} />
      {progress.status === "completed" && <Collapsible defaultOpen={!outgoing}>
        {uncertain && <p className="mb-2">{translate(locale, "collaboration.checkFigures")}</p>}
        <CollapsibleTrigger render={<Button variant="secondary" size="sm" />}>
          {translate(locale, "collaboration.view")}<ChevronDownIcon data-icon="inline-end" />
        </CollapsibleTrigger>
        <CollapsibleContent className="flex min-w-0 flex-col gap-2 pt-2">
          <p className="font-medium">{translate(locale, "collaboration.response", { bot: recipient?.name ?? unknown })} · <bdi>{card.recipient}</bdi></p>
          <blockquote dir="auto" className="border-s-2 ps-3 whitespace-pre-wrap">{progress.text}</blockquote>
          {references.length > 0 && <ul className="flex min-w-0 flex-col gap-2">{references.map(reference)}</ul>}
        </CollapsibleContent>
      </Collapsible>}
      {card.deadline !== null && <Button size="sm" variant="outline" className="h-auto max-w-full self-start whitespace-normal"
        disabled={!canNavigate} onClick={() => void open()}>
        <bdi className="min-w-0 wrap-anywhere">{peer ? translate(locale, "collaboration.go", { bot: peer.name }) : unknown}</bdi>
      </Button>}
      {unavailable ? <p role="status">{translate(locale, "collaboration.referencesUnavailable")}</p>
        : (navigation === "unavailable" || missingCitation) && <p role="status">{translate(locale, "library.unavailable")}</p>}
      {typeof navigation === "object" && <ProblemDisplay problem={navigation.retryable} variant="inline" />}
      {peer && <Decisions key={JSON.stringify([scope, connected, card.version])} {...props} />}
    </ItemContent>
  </Item>;
}
