import { useQuery, useQueryClient } from "@tanstack/react-query";
import { createContext, useContext, useId, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Field, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Spinner } from "@/components/ui/spinner";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { agentDaemon, DaemonError } from "../lib/agentDaemon.ts";
import { transcriptionDetails } from "../lib/approvalDisplay.ts";
import { transcriptionSelection } from "../lib/botLibrary.ts";
import { daemonQueries, refreshBotLibraries } from "../lib/daemonQueries.ts";
import type { ConnectionScope } from "../lib/generated/bindings.ts";
import type { LibraryItem, TranscriptionRequest } from "../lib/generated/daemonApi.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { isCurrentConnection } from "../lib/pairing.ts";

// Move the existing Conversation prompt into the modal while it owns focus. The
// session remains the only owner of the decision, connection state and event.
type ApprovalTarget = { element: HTMLDivElement; botId: string; id: string; revision: number; requests: string[] };
export const TranscriptionApproval = createContext<ApprovalTarget | undefined>(undefined);
const RegisterTarget = createContext<((target: ApprovalTarget | undefined) => void) | undefined>(undefined);

export function TranscriptionApprovalProvider({ children }: { children: ReactNode }) {
  const [target, setTarget] = useState<ApprovalTarget>();
  return <RegisterTarget value={setTarget}><TranscriptionApproval value={target}>{children}</TranscriptionApproval></RegisterTarget>;
}

type Notice = "complete" | "interrupted" | "cancelled" | "cancelFailed";

export function TranscriptionDialog({ scope, botId, item, current, close }: {
  scope: ConnectionScope; botId: string; item: LibraryItem; current?: number; close: () => void;
}) {
  const { locale } = useDisplayLanguage();
  const client = useQueryClient();
  const field = useId();
  const { document_id: id, document_revision: revision } = item;
  const [mode, setMode] = useState<"default" | "range" | "whole">("default");
  const [range, setRange] = useState("");
  const [pending, setPending] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [notice, setNotice] = useState<Notice>();
  // Pending approvals and cancellations don't change the Library revision.
  const status = useQuery({ ...daemonQueries.transcriptionStatus(scope, botId, id),
    refetchInterval: query => pending || query.state.data?.active_requests.length ? 1000 : 5000,
  });
  // Publishing a replacement page advances the revision. Cancellation is
  // bound to the document and request, while new plans require the exact revision.
  const coverage = !status.error ? status.data : undefined;
  const stale = coverage && coverage.document_revision !== revision;
  const active = pending || !!coverage?.active_requests.length;
  const register = useContext(RegisterTarget);
  const prompt = useRef<HTMLDivElement>(null);
  const requests = coverage?.active_requests;
  useLayoutEffect(() => {
    if (!register || !prompt.current || !requests?.length) return;
    register({ element: prompt.current, botId, id, revision, requests });
    return () => register(undefined);
  }, [register, botId, id, revision, requests]);
  const selection = coverage && transcriptionSelection(mode, range, coverage.total_pages, current);
  const input: TranscriptionRequest | undefined = !stale && !active && selection
    ? { document_revision: revision, selection, max_tokens: null } : undefined;
  const quote = useQuery(daemonQueries.transcriptionPlan(scope, botId, id, input));
  const plan = !quote.isFetching && !quote.error && quote.data?.bot_id === botId && quote.data.document_id === id &&
    quote.data.document_revision === revision && quote.data.total_pages === coverage?.total_pages ? quote.data : undefined;
  const missing = plan?.send_pages;
  const numbers = new Intl.NumberFormat(locale);

  async function request() {
    if (!plan || !input || !isCurrentConnection(scope)) return;
    setPending(true);
    setNotice(undefined);
    try {
      // Only the Conversation approval authorizes dispatch. Keep its POST alive even if the dialog closes.
      await agentDaemon.requestTranscription(botId, id, { ...input, max_tokens: plan.max_tokens }, scope);
      if (isCurrentConnection(scope)) setNotice("complete");
    } catch {
      if (isCurrentConnection(scope)) setNotice(previous => previous === "cancelled" ? previous : "interrupted");
    } finally {
      await refreshBotLibraries(client, scope, botId);
      setPending(false);
    }
  }

  async function cancel(requestId: string) {
    if (cancelling || !isCurrentConnection(scope)) return;
    setCancelling(true);
    try {
      await agentDaemon.cancelTranscription(botId, id, requestId, scope);
      if (isCurrentConnection(scope)) setNotice("cancelled");
    } catch {
      if (isCurrentConnection(scope)) setNotice("cancelFailed");
    } finally {
      await refreshBotLibraries(client, scope, botId);
      setCancelling(false);
    }
  }

  return <Dialog open onOpenChange={open => { if (!open) close(); }}>
    <DialogContent className="max-h-[90dvh] overflow-y-auto sm:max-w-xl" closeLabel={translate(locale, "conversation.close")}>
      <DialogHeader className="min-w-0 pr-8">
        <DialogTitle className="wrap-anywhere">{translate(locale, "library.transcribeItem", { title: item.title })}</DialogTitle>
        <DialogDescription role="status" className="wrap-anywhere">{coverage ? translate(locale, "library.transcription.coverage", {
          count: numbers.format(coverage.completed_pages.length), total: numbers.format(coverage.total_pages),
          pages: coverage.completed_pages.map(page => numbers.format(page)).join(", ") || "—",
        }) : translate(locale, "library.transcribe")}</DialogDescription>
      </DialogHeader>
      {notice && <p role="status">{translate(locale, `library.transcription.${notice}`)}</p>}
      {(stale && !coverage.active_requests.length) || (status.error instanceof DaemonError && status.error.status === 404)
        ? <Alert><AlertDescription>{translate(locale, "library.unavailable")}</AlertDescription></Alert>
        : status.error ? <Alert><AlertDescription>{translate(locale, "library.transcription.statusError")}
          <Button variant="outline" onClick={() => void status.refetch()}>{translate(locale, "conversation.retry")}</Button>
        </AlertDescription></Alert> : !coverage ? <Spinner /> : active ? <>
          <p role="status" className="flex items-center gap-2"><Spinner />{translate(locale, "library.transcription.active")}</p>
          <div className="flex min-w-0 flex-col gap-2 empty:hidden" ref={prompt} />
          {coverage.active_requests.map(requestId => <Button key={requestId} variant="outline" disabled={cancelling}
            onClick={() => void cancel(requestId)}>{translate(locale, "library.transcription.cancel", { id: requestId.slice(0, 8) })}</Button>)}
        </> : <>
          {coverage.total_pages > 1 && <ToggleGroup aria-label={translate(locale, "library.transcription.selection")}
            className="flex-wrap" value={[mode]} onValueChange={([value]) => {
              if (value === "default" || value === "range" || value === "whole") setMode(value);
            }}>
            <ToggleGroupItem value="default">{current ? translate(locale, "library.page", { number: numbers.format(current) })
              : translate(locale, "library.transcription.first")}</ToggleGroupItem>
            <ToggleGroupItem value="range">{translate(locale, "library.transcription.range")}</ToggleGroupItem>
            <ToggleGroupItem value="whole">{translate(locale, "library.transcription.whole")}</ToggleGroupItem>
          </ToggleGroup>}
          {mode === "range" && <Field data-invalid={!selection}>
            <FieldLabel htmlFor={field}>{translate(locale, "library.transcription.selection")}</FieldLabel>
            <Input id={field} placeholder="4, 6-8" maxLength={256} value={range} aria-invalid={!selection}
              onChange={event => setRange(event.currentTarget.value)} />
          </Field>}
          {!coverage.total_pages ? <Alert><AlertDescription>{translate(locale, "library.transcription.unavailable")}</AlertDescription></Alert>
            : !selection ? <Alert><AlertDescription>{translate(locale, "library.transcription.invalid")}</AlertDescription></Alert>
            : quote.isFetching ? <Spinner /> : !plan ? <Alert><AlertDescription>{translate(locale, "library.transcription.unavailable")}
              <Button variant="outline" onClick={() => void quote.refetch()}>{translate(locale, "conversation.retry")}</Button>
            </AlertDescription></Alert> : <>
              <p className="min-w-0 wrap-anywhere">{transcriptionDetails(locale, plan)}</p>
              {missing && missing.length > 0 && missing.length < plan.selected_pages.length &&
                <Button variant="outline" onClick={() => { setMode("range"); setRange(missing.join(", ")); }}>
                  {translate(locale, "library.transcription.missing")}
                </Button>}
              <Button onClick={() => void request()}>{translate(locale, "library.transcription.request")}</Button>
            </>}
        </>}
    </DialogContent>
  </Dialog>;
}
