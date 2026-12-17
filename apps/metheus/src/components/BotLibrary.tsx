import { useInfiniteQuery, useQueryClient } from "@tanstack/react-query";
import { ScanTextIcon, FileCodeIcon, FileSpreadsheetIcon, FileTypeIcon, GlobeIcon, LibraryIcon, PresentationIcon, UploadIcon } from "lucide-react";
import { useInView } from "motion/react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { FileIcon, FileTextIcon, ImageIcon, SearchIcon, Trash2Icon } from "@/components/icons";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from "@/components/ui/alert-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Empty, EmptyDescription, EmptyHeader, EmptyMedia } from "@/components/ui/empty";
import { InputGroup, InputGroupAddon, InputGroupInput } from "@/components/ui/input-group";
import { Item, ItemActions, ItemContent, ItemGroup, ItemMedia, ItemTitle } from "@/components/ui/item";
import { Spinner } from "@/components/ui/spinner";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { attachmentAccept, validateAttachment } from "../lib/agentAttachments.ts";
import { agentDaemon } from "../lib/agentDaemon.ts";
import { canTranscribe, libraryDay, libraryTimestamp } from "../lib/botLibrary.ts";
import { daemonQueries, refreshBotLibraries } from "../lib/daemonQueries.ts";
import type { ConnectionScope } from "../lib/generated/bindings.ts";
import type { LibraryFilter, LibraryItem, LibraryPage } from "../lib/generated/daemonApi.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { isCurrentConnection } from "../lib/pairing.ts";
import { problemFromError } from "../lib/problems.ts";
import { TranscriptionDialog } from "./TranscriptionDialog.tsx";
import { LibraryPreviews, LibraryPreviewTrigger } from "./LibraryPreview.tsx";
import { ProblemDisplay } from "./ProblemDisplay.tsx";

type LibraryProps = { scope: ConnectionScope; botId: string };
const filters = ["all", "media", "files"] as const;

export function BotLibrary({ scope, botId }: LibraryProps) {
  const { locale } = useDisplayLanguage();
  const client = useQueryClient();
  const picker = useRef<HTMLInputElement>(null);
  const transfer = useRef<AbortController | null>(null);
  const [value, setValue] = useState("");
  const [filter, setFilter] = useState<LibraryFilter>("all");
  const [confirm, setConfirm] = useState<LibraryItem>();
  const [transcription, setTranscription] = useState<LibraryItem>();
  const [pending, setPending] = useState<{ upload: File } | { remove: string } | { disconnect: string }>();
  const uploading = !!pending && "upload" in pending;
  const removing = pending && "remove" in pending ? pending.remove : undefined;
  const [notice, setNotice] = useState<"removed" | "removeFailed">();
  const [problem, setProblem] = useState<ReturnType<typeof problemFromError>>();
  useEffect(() => () => transfer.current?.abort(), []);

  async function change(action: NonNullable<typeof pending>) {
    if (transfer.current || !isCurrentConnection(scope)) return;
    transfer.current = new AbortController();
    const { signal } = transfer.current;
    const active = () => !signal.aborted && isCurrentConnection(scope);
    setConfirm(undefined);
    setPending(action);
    setProblem(undefined);
    setNotice(undefined);
    try {
      if ("upload" in action) {
        validateAttachment(action.upload);
        // Reveal the upload without overriding choices made during transfer.
        setValue("");
        setFilter("all");
        await agentDaemon.uploadAttachment(botId, action.upload, "library", crypto.randomUUID(), signal, scope);
        if (!active()) return;
      } else if ("disconnect" in action) {
        await agentDaemon.disconnectWorkspaceLink(botId, action.disconnect, signal, scope);
        if (!active()) return;
      } else {
        await agentDaemon.removeLibraryItem(botId, action.remove, signal, scope);
        if (!active()) return;
      }
      await refreshBotLibraries(client, scope, botId);
      if (active() && "remove" in action) setNotice("removed");
    } catch (error) {
      if (!active()) return;
      if ("remove" in action) setNotice("removeFailed");
      else setProblem(problemFromError(error));
    } finally {
      transfer.current = null;
      setPending(undefined);
    }
  }
  const query = value.trim();
  const library = useInfiniteQuery({ ...daemonQueries.library(scope, botId, { filter, query }), gcTime: 0 });
  const search = translate(locale, "library.search");
  const groups = library.data && !library.isRefetchError ? groupItems(library.data.pages, !!query, removing) : [];
  return <div className="flex min-w-0 flex-col gap-4">
    <div className="flex flex-col gap-2">
      <InputGroup>
        <InputGroupInput type="search" aria-label={search} placeholder={search} maxLength={128}
          value={value} onChange={event => setValue(event.currentTarget.value)} />
        <InputGroupAddon><SearchIcon aria-hidden="true" /></InputGroupAddon>
      </InputGroup>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <ToggleGroup aria-label={translate(locale, "library.filter")} size="sm" value={[filter]}
          onValueChange={([next]) => { if (next === "all" || next === "media" || next === "files") setFilter(next); }}>
          {filters.map(type => <ToggleGroupItem key={type} value={type}>{translate(locale, `library.${type}`)}</ToggleGroupItem>)}
        </ToggleGroup>
        <input hidden type="file" ref={picker} accept={attachmentAccept} onChange={event => {
          const file = event.currentTarget.files?.[0];
          event.currentTarget.value = "";
          if (file) void change({ upload: file });
        }} />
        <Button size="sm" variant="outline" disabled={!!pending && !uploading} onClick={() => uploading ? transfer.current?.abort() : picker.current?.click()}>
          {uploading ? <Spinner /> : <UploadIcon data-icon="inline-start" />}
          {translate(locale, uploading ? "conversation.cancel" : "library.upload")}
        </Button>
      </div>
      {problem && <ProblemDisplay problem={problem} />}
      {notice === "removeFailed" ? <Alert variant="destructive"><AlertDescription>{translate(locale, "library.removeFailed")}</AlertDescription></Alert>
        : notice && <p role="status" className="text-sm text-muted-foreground">{translate(locale, "library.removed")}</p>}
      {transcription && <TranscriptionDialog scope={scope} botId={botId} item={transcription} close={() => setTranscription(undefined)} />}
      {confirm && <AlertDialog open onOpenChange={open => { if (!open) setConfirm(undefined); }}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{translate(locale, "library.confirm")}</AlertDialogTitle>
            <AlertDialogDescription className="wrap-anywhere">{translate(locale, "library.confirmDetail", { title: confirm.title })}</AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>{translate(locale, "conversation.cancel")}</AlertDialogCancel>
            <AlertDialogAction variant="destructive" onClick={() => void change({ remove: confirm.document_id })}>{translate(locale, "library.remove")}</AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>}
    </div>
    <LibraryPreviews scope={scope} botId={botId}>
      {groups.map(([day, items]) => <section key={day} className="flex min-w-0 flex-col gap-1">
        {day !== "results" && <h2 className="text-xs font-medium text-muted-foreground">{translate(locale, `library.${day}`)}</h2>}
        <ItemGroup>
          {items.map(item => <LibraryRow key={item.document_id} item={item} scope={scope} botId={botId}
            busy={!!pending} onTranscribe={() => setTranscription(item)} onRemove={() => setConfirm(item)} onDisconnect={() => void change({ disconnect: item.document_id })} />)}
        </ItemGroup>
      </section>)}
    </LibraryPreviews>
    {library.isPending || library.isFetchingNextPage ? <p role="status" className="flex items-center justify-center gap-2 text-sm text-muted-foreground">
      <Spinner />{translate(locale, "library.loading")}
    </p> : library.isError ? <Alert>
      <AlertDescription>
        {translate(locale, "library.error")}
        <Button variant="outline" size="sm" disabled={library.isFetching} onClick={() => void library.refetch()}>
          {translate(locale, "conversation.retry")}
        </Button>
      </AlertDescription>
    </Alert> : library.hasNextPage ? <Button variant="outline" size="sm" disabled={library.isFetching}
      onClick={() => void library.fetchNextPage()}>{translate(locale, "library.more")}</Button>
      : groups.length === 0 && <Empty role="status" className="p-4">
        <EmptyHeader>
          <EmptyMedia variant="icon"><LibraryIcon /></EmptyMedia>
          <EmptyDescription>{translate(locale, query || filter !== "all" ? "library.noResults" : "library.empty")}</EmptyDescription>
        </EmptyHeader>
      </Empty>}
  </div>;
}

function groupItems(pages: LibraryPage[], ranked: boolean, removing?: string) {
  const groups = new Map<ReturnType<typeof libraryDay> | "results", LibraryItem[]>();
  const seen = new Set<string>();
  const items = pages.flatMap(page => page.items);
  if (!ranked) items.sort((a, b) => b.created_at - a.created_at);
  for (const item of items) {
    if (item.document_id === removing || seen.has(item.document_id)) continue;
    seen.add(item.document_id);
    const group = ranked ? "results" : libraryDay(pages[0]!.local_now, item.created_local);
    const current = groups.get(group);
    if (current) current.push(item);
    else groups.set(group, [item]);
  }
  return [...groups];
}

function statusOf(item: LibraryItem) {
  if (item.source_status === "disconnected") return "disconnected";
  // Successful visual transcription publishes ready text without rewriting local OCR history.
  if (item.parse_status === "failed" || item.embed_status === "failed" ||
    (item.ocr_status === "failed" && item.parse_status !== "ready")) return "failed";
  if (item.ocr_status === "running" || item.embed_status === "running") return "indexing";
  switch (item.parse_status) {
    case "ready": case "needs_ocr": case "unsupported_pending": return item.parse_status;
    default: return "indexing";
  }
}

function fileIcon(item: LibraryItem) {
  if (item.origin === "web_snapshot") return GlobeIcon;
  const extension = (item.filename ?? item.title).split(".").pop()?.toLowerCase();
  switch (extension) {
    case "xlsx": case "xls": case "ods": case "csv": return FileSpreadsheetIcon;
    case "pptx": return PresentationIcon;
    case "docx": return FileTypeIcon;
    case "pdf": case "txt": return FileTextIcon;
    case "html": case "htm": return GlobeIcon;
    case "md": case "markdown": case "json": case "xml": return FileCodeIcon;
    default: return FileIcon;
  }
}

function LibraryRow({ item, scope, botId, busy, onTranscribe, onRemove, onDisconnect }: LibraryProps & {
  item: LibraryItem; busy: boolean; onTranscribe: () => void; onRemove: () => void; onDisconnect: () => void;
}) {
  const { locale } = useDisplayLanguage();
  const status = statusOf(item);
  const image = item.kind === "image" || item.media_type?.startsWith("image/");
  const Icon = image ? ImageIcon : fileIcon(item);
  const icon = <Icon aria-hidden="true" />;
  return <Item role="listitem" size="xs" className="relative flex-nowrap px-0">
    <ItemMedia className="size-10 shrink-0 overflow-hidden rounded-lg bg-muted">
      {(image || item.media_type === "application/pdf") && item.asset_id && item.source_status === "available"
        ? <Thumbnail key={`${item.asset_id}:${item.document_revision}`} scope={scope} botId={botId} assetId={item.asset_id}>
            {icon}
          </Thumbnail>
        : icon}
    </ItemMedia>
    <ItemContent className="min-w-0">
      <ItemTitle className="max-w-full">
        {item.source_status === "available" && item.available_actions?.includes("preview")
          ? <LibraryPreviewTrigger source={{ botId, documentId: item.document_id,
              documentRevision: item.document_revision, title: item.title }} />
          : <span className="truncate" title={item.title} dir="auto">{item.title}</span>}
      </ItemTitle>
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
        <time dateTime={item.created_local} className="text-xs text-muted-foreground">{libraryTimestamp(locale, item.created_local)}</time>
        <Badge variant={status === "failed" || status === "disconnected" ? "destructive" : status === "ready" ? "outline" : "secondary"}>
          {translate(locale, `library.${status}`)}
        </Badge>
      </div>
    </ItemContent>
    <ItemActions className="relative">
      {canTranscribe(item) && <Button size="icon-sm" variant="ghost" disabled={busy} title={translate(locale, "library.transcribe")}
        aria-label={translate(locale, "library.transcribeItem", { title: item.title })} onClick={onTranscribe}><ScanTextIcon /></Button>}
      {item.available_actions?.includes("disconnect") && <Button size="sm" variant="outline" disabled={busy}
        aria-label={translate(locale, "library.disconnectItem", { title: item.title })} onClick={onDisconnect}>
        {translate(locale, "library.disconnect")}
      </Button>}
      {item.available_actions?.includes("remove") && <Button size="icon-sm" variant="ghost" disabled={busy}
        aria-label={translate(locale, "library.removeItem", { title: item.title })} onClick={onRemove}><Trash2Icon /></Button>}
    </ItemActions>
  </Item>;
}

function Thumbnail({ scope, botId, assetId, children }: LibraryProps & { assetId: string; children: ReactNode }) {
  const container = useRef<HTMLSpanElement>(null);
  const visible = useInView(container, { margin: "100px" });
  const [url, setUrl] = useState<string>();
  useEffect(() => {
    if (!visible) return;
    const controller = new AbortController();
    let src: string | undefined;
    void agentDaemon.thumbnail(botId, assetId, controller.signal, scope).then(({ contentType, bytes }) => {
      if (controller.signal.aborted || contentType !== "image/png") return;
      src = URL.createObjectURL(new Blob([new Uint8Array(bytes)], { type: contentType }));
      setUrl(src);
    }).catch(() => { /* Keep the file icon when a thumbnail is unavailable. */ });
    return () => {
      controller.abort();
      if (src) URL.revokeObjectURL(src);
      setUrl(undefined);
    };
  }, [assetId, botId, scope, visible]);
  return <span ref={container} className="flex size-full items-center justify-center">
    {url ? <img src={url} alt="" className="size-full object-cover" onError={() => setUrl(undefined)} /> : children}
  </span>;
}
