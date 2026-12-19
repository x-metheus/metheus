import { useQuery } from "@tanstack/react-query";
import { createContext, useContext, useEffect, useRef, useState, type ReactNode } from "react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle, DialogTrigger } from "@/components/ui/dialog";
import { Spinner } from "@/components/ui/spinner";
import { agentDaemon, DaemonError } from "../lib/agentDaemon.ts";
import { authorizedSource, canTranscribe, sourceLocation, type LibrarySource } from "../lib/botLibrary.ts";
import { daemonQueries } from "../lib/daemonQueries.ts";
import type { ConnectionScope } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";

import { problemFromError } from "../lib/problems.ts";
import { ProblemDisplay } from "./ProblemDisplay.tsx";
import { TranscriptionDialog } from "./TranscriptionDialog.tsx";

type SourceProps = { scope: ConnectionScope; botId: string; source: LibrarySource };

const OpenPreview = createContext<(source: LibrarySource) => void>(() => {});

// A refetch can drop the triggering row while an approved transcription is running.
export function LibraryPreviews({ scope, botId, children, requested }: Omit<SourceProps, "source"> & {
  children: ReactNode;
  requested?: LibrarySource | undefined;
}) {
  const [opened, setOpened] = useState<LibrarySource>();
  useEffect(() => { if (requested) setOpened(requested); }, [requested]);
  return <Dialog open={!!opened} onOpenChange={open => { if (!open) setOpened(undefined); }}>
    <OpenPreview value={setOpened}>{children}</OpenPreview>
    {opened && <PreviewDialog scope={scope} botId={botId} source={opened} />}
  </Dialog>;
}

export function LibraryPreviewTrigger({ source }: { source: LibrarySource }) {
  const { locale } = useDisplayLanguage();
  const open = useContext(OpenPreview);
  const location = source.locator && sourceLocation(locale, source.locator);
  const label = location ? `${source.title} · ${location}` : source.title;
  return <DialogTrigger onClick={() => open(source)} render={<Button variant={source.locator ? "secondary" : "link"} size="xs"
    className={source.locator ? "mx-1 max-w-full align-baseline" : "h-auto min-w-0 max-w-full p-0 after:absolute after:inset-0"} />} title={label}>
    <span className="truncate" dir="auto">{label}</span>
  </DialogTrigger>;
}

function PreviewDialog({ scope, botId, source }: SourceProps) {
  const { locale } = useDisplayLanguage();
  const preview = useQuery(daemonQueries.libraryPreview(scope, botId, source));
  const transfer = useRef<AbortController | null>(null);
  const [state, setState] = useState<"busy" | "saved">();
  const [failure, setFailure] = useState<Error>();
  const [transcribing, setTranscribing] = useState<{ item: NonNullable<typeof preview.data>["item"]; current: number }>();
  useEffect(() => () => transfer.current?.abort(), []);
  const canOpen = !preview.error && preview.data?.item.available_actions.includes("open");
  useEffect(() => {
    if (!canOpen) {
      transfer.current?.abort();
      setState(undefined);
    }
  }, [canOpen]);
  const error = preview.error ?? failure;
  const authorized = !error ? preview.data : undefined;
  const data = !preview.isFetching ? authorized : undefined;
  // A passage without a physical PDF page is not evidence for page one.
  const current = authorized?.item.media_type === "application/pdf" ? authorized.page : 1;
  const transcription = authorized && current && canTranscribe(authorized.item) ? { item: authorized.item, current } : undefined;
  async function original(action: "open" | "save") {
    if (transfer.current || !data) return;
    const controller = new AbortController();
    transfer.current = controller;
    setState("busy");
    const { signal } = controller;
    try {
      const item = await authorizedSource(scope, botId, source, signal);
      if (!item.available_actions.includes("open") || !item.asset_id || item.asset_id !== data.item.asset_id) {
        throw new DaemonError(404, { code: "library_document_not_found" });
      }
      if (action === "open") await agentDaemon.openAttachment(botId, item.asset_id, signal, scope);
      else await agentDaemon.saveAttachment(botId, item.asset_id, item.filename ?? item.title, signal, scope);
      await authorizedSource(scope, botId, source, signal);
      if (!signal.aborted) setState(action === "save" ? "saved" : undefined);
    } catch (cause) {
      if (!signal.aborted) {
        setState(undefined);
        setFailure(cause instanceof Error ? cause : new Error());
      }
    } finally {
      transfer.current = null;
    }
  }
  return <DialogContent closeLabel={translate(locale, "conversation.close")} className="max-h-[90dvh] overflow-y-auto sm:max-w-2xl">
    <DialogHeader className="min-w-0 pr-8">
      <DialogTitle className="wrap-anywhere">{source.title}</DialogTitle>
      <DialogDescription className="wrap-anywhere">{source.locator ? sourceLocation(locale, source.locator)
        : data?.page ? translate(locale, "library.page", { number: data.page.toLocaleString(locale) })
        : translate(locale, "conversation.attachment.preview")}</DialogDescription>
    </DialogHeader>
    {error ? error instanceof DaemonError && (error.status === 404 || error.status === 410)
      ? <Alert><AlertDescription>{translate(locale, "library.unavailable")}</AlertDescription></Alert>
      : <ProblemDisplay problem={problemFromError(error)} />
      : !data ? <Spinner /> : data.image ? <PreviewImage image={data.image} title={source.title} />
      : data.text !== undefined ? <pre className="max-h-[60dvh] overflow-y-auto whitespace-pre-wrap wrap-anywhere text-sm">{data.text}</pre>
      : <p role="status">{translate(locale, "conversation.contentUnavailable")}</p>}
    {state === "saved" && data && <p role="status">{translate(locale, "library.saved")}</p>}
    {transcribing &&
      <TranscriptionDialog scope={scope} botId={botId} {...transcribing} close={() => setTranscribing(undefined)} />}
    <DialogFooter>
      {data && transcription && <Button variant="outline" disabled={state === "busy"} onClick={() => setTranscribing(transcription)}>
        {translate(locale, "library.transcribe")}
      </Button>}
      {error ? <Button variant="outline" onClick={() => { setFailure(undefined); void preview.refetch(); }}>{translate(locale, "conversation.retry")}</Button>
        : data?.item.asset_id && data.item.available_actions.includes("open") && <>
          <Button variant="outline" disabled={state === "busy"} onClick={() => void original("save")}>{translate(locale, "library.save")}</Button>
          <Button disabled={state === "busy"} onClick={() => void original("open")}>{translate(locale, "library.open")}</Button>
        </>}
    </DialogFooter>
  </DialogContent>;
}

function PreviewImage({ image, title }: { image: Blob; title: string }) {
  const [url, setUrl] = useState<string>();
  useEffect(() => {
    const src = URL.createObjectURL(image);
    setUrl(src);
    return () => URL.revokeObjectURL(src);
  }, [image]);
  return url && <img className="max-h-[65dvh] w-full object-contain" src={url} alt={title} />;
}
