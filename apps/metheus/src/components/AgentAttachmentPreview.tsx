import { cn } from "cn";
import { useEffect, useState } from "react";
import { CircleAlertIcon, DownloadIcon, FileTextIcon, ImageIcon } from "@/components/icons";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { CodeBlock, CodeBlockContent } from "@/components/ui/code-block";
import { DialogClose, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Spinner } from "@/components/ui/spinner";
import { isAttachmentImage, type AgentAttachment } from "../lib/agentAttachments.ts";
import { agentDaemon, DaemonError } from "../lib/agentDaemon.ts";
import { ProtocolMismatch } from "../lib/daemonProtocol.ts";
import { decodeProblem, problemFromError, shellNotice, type ShellNotice } from "../lib/problems.ts";
import { invalidDaemonResponse } from "../lib/serviceFetch.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { getShell } from "../lib/shell.ts";
import { ProblemDisplay } from "./ProblemDisplay.tsx";
import { RemoteImageElement } from "./RemoteImageElement.tsx";

type Preview = { kind: "text" | "image"; value: string }
  | { kind: "unavailable" }
  | { kind: "error"; problem: DisplayProblem };

export type RemoteImage = { url: string; name: string };
export type AttachmentSource = { botId: string; attachment: AgentAttachment; connected: boolean };
export type PreviewSource = RemoteImage | AttachmentSource;

const galleryImageFrame = "flex h-[65dvh] min-w-0 items-center justify-center rounded-lg bg-muted p-2";
const sanitizeFilename = (name: string) => name.replace(/[<>:"/\\|?*\p{Cc}]/gu, "_");

export function useAttachmentPreview(botId: string, { id, mediaType }: AgentAttachment, enabled: boolean, connected: boolean) {
  const [result, setResult] = useState<{ key: string; preview: Preview }>();
  const key = `${botId}:${id}:${mediaType}`;
  const isText = mediaType === "text/plain";
  const preview = enabled && result?.key === key ? result.preview : undefined;
  // Keep the effect that owns a loaded image's URL alive across disconnects.
  const active = enabled && (connected || (preview !== undefined && preview.kind !== "error"));
  useEffect(() => {
    setResult(undefined);
    if (!active) return;
    const controller = new AbortController();
    const { signal } = controller;
    let url: string | undefined;
    const show = (preview: Preview) => {
      if (!signal.aborted) setResult({ key, preview });
    };
    async function load() {
      try {
        const response = await agentDaemon.attachment(botId, id, signal);
        const responseType = response.headers.get("content-type")?.split(";", 1)[0];
        if (responseType !== mediaType) throw invalidDaemonResponse(response);
        if (isText) {
          show({ kind: "text", value: await response.text().catch((cause: unknown) => { throw invalidDaemonResponse(response, cause); }) });
        } else {
          const blob = await response.blob().catch((cause: unknown) => { throw invalidDaemonResponse(response, cause); });
          if (signal.aborted) return;
          url = URL.createObjectURL(blob);
          show({ kind: "image", value: url });
        }
      } catch (error) {
        if (error instanceof DaemonError && error.code === "shell_daemon_response_invalid" && (error.status === 404 || error.status === 410)) {
          show({ kind: "unavailable" });
        } else if (!(error instanceof ProtocolMismatch)) {
          show({ kind: "error", problem: problemFromError(error) });
        }
      }
    }
    void load();
    return () => {
      controller.abort();
      if (url) URL.revokeObjectURL(url);
    };
  }, [active, botId, id, isText, key, mediaType]);
  return preview;
}

type ImageGallery = {
  index: number;
  count: number;
  move: (offset: number) => void;
  reuse?: () => void;
  reuseDisabled?: boolean;
};

export function AgentAttachmentPreview({ source, gallery }: { source: PreviewSource; gallery?: ImageGallery | undefined }) {
  const { locale } = useDisplayLanguage();
  const remote = "url" in source;
  const name = remote ? source.name || translate(locale, "conversation.attachment.image") : source.attachment.name;
  const numbers = new Intl.NumberFormat(locale);
  const Icon = !remote && source.attachment.mediaType === "text/plain" ? FileTextIcon : ImageIcon;
  return <DialogContent closeLabel={translate(locale, "conversation.close")} className={cn(gallery ? "max-h-[calc(100dvh-2rem)] overflow-y-auto sm:max-w-[min(64rem,calc(100%-2rem))]" : "sm:max-w-xl")}>
    <DialogHeader className="min-w-0 pr-8">
      <DialogTitle className="flex items-center gap-2 wrap-anywhere">
        <Icon className="size-4 shrink-0" aria-hidden="true" />
        {name}
      </DialogTitle>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <DialogDescription aria-live={gallery ? "polite" : undefined}>
          {gallery ? translate(locale, "conversation.attachment.galleryPosition", {
            index: numbers.format(gallery.index + 1), count: numbers.format(gallery.count),
          }) : translate(locale, "conversation.attachment.preview")}
        </DialogDescription>
        {gallery && gallery.count > 1 && <div className="flex gap-2">
          <Button variant="outline" size="sm" aria-label={translate(locale, "conversation.attachment.previousImage")}
            onClick={() => gallery.move(-1)}>{translate(locale, "conversation.attachment.previous")}</Button>
          <Button variant="outline" size="sm" aria-label={translate(locale, "conversation.attachment.nextImage")}
            onClick={() => gallery.move(1)}>{translate(locale, "conversation.attachment.next")}</Button>
        </div>}
      </div>
    </DialogHeader>
    {remote ? <RemoteImagePreview key={source.url} {...source} /> :
      <AttachmentPreviewDetails key={source.attachment.id} {...source} gallery={gallery} />}
  </DialogContent>;
}

function RemoteImagePreview({ url, name }: RemoteImage) {
  const { locale } = useDisplayLanguage();
  const [saveError, setSaveError] = useState<ShellNotice>();
  const [saving, setSaving] = useState(false);
  const [saved, setSaved] = useState(false);
  const [load, setLoad] = useState<"loading" | "loaded" | "error">("loading");

  async function save() {
    setSaveError(undefined);
    setSaved(false);
    setSaving(true);
    try {
      await getShell().attachments.saveRemoteImage(url, sanitizeFilename(name || "Image"));
      setSaved(true);
    } catch (error) {
      setSaveError(shellNotice(error, { code: "shell_download_save_failed" }));
    }
    finally { setSaving(false); }
  }

  return <>
    <div className={galleryImageFrame}>
      {load === "error" ? <span role="status">{translate(locale, "conversation.contentUnavailable")}</span> :
        <RemoteImageElement src={url} alt={name || translate(locale, "conversation.attachment.image")}
          className={cn("max-h-full max-w-full object-contain", load !== "loaded" && "invisible")}
          onLoad={() => setLoad("loaded")} onError={() => setLoad("error")} />}
    </div>
    {saveError && <ProblemDisplay problem={saveError} actions={{ retry: () => void save() }} busy={saving || load === "error"} />}
    <p role="status" className={cn("text-sm text-muted-foreground", !saved && "sr-only")}>{saved ? translate(locale, "conversation.attachment.imageSaved") : ""}</p>
    <DialogFooter>
      <Button disabled={saving || load === "error"} onClick={() => void save()}>
        {saving ? <Spinner data-icon="inline-start" /> : <DownloadIcon data-icon="inline-start" />}
        {translate(locale, "conversation.attachment.saveImage")}
      </Button>
    </DialogFooter>
  </>;
}

function AttachmentPreviewDetails({ botId, attachment, connected, gallery }: {
  botId: string;
  attachment: AgentAttachment;
  connected: boolean;
  gallery: ImageGallery | undefined;
}) {
  const { locale } = useDisplayLanguage();
  const [saveError, setSaveError] = useState<DisplayProblem>();
  const [saving, setSaving] = useState(false);
  const isText = attachment.mediaType === "text/plain";
  const canPreview = attachment.available && (isText || isAttachmentImage(attachment.mediaType));
  const preview = useAttachmentPreview(botId, attachment, canPreview, connected);
  const canSave = preview?.kind === "text" || preview?.kind === "image";

  async function save() {
    setSaveError(undefined);
    setSaving(true);
    const name = sanitizeFilename(attachment.name);
    const extension = isText ? "txt" : attachment.mediaType.slice("image/".length);
    const lower = name.toLowerCase();
    const hasExtension = lower.endsWith(`.${extension}`) || (extension === "jpeg" && lower.endsWith(".jpg"));
    try { await agentDaemon.saveAttachment(botId, attachment.id, hasExtension ? name : `${name}.${extension}`); }
    catch (error) {
      if (!(error instanceof ProtocolMismatch)) {
        setSaveError(decodeProblem(error) ?? shellNotice(error, { code: "shell_download_save_failed" }));
      }
    }
    finally { setSaving(false); }
  }

  return <>
    <div className={gallery ? galleryImageFrame : undefined}>
      {!canPreview ? <p>{translate(locale, "conversation.contentUnavailable")}</p> :
        !preview && !connected ? <p role="status">{translate(locale, "conversation.attachment.connectToPreview")}</p> :
        !preview ? <p role="status" className="flex items-center gap-2"><Spinner /> {translate(locale, "conversation.attachment.loadingPreview")}</p> :
        preview.kind === "text" ? <CodeBlock><CodeBlockContent wrap className="max-h-[45dvh]">{preview.value}</CodeBlockContent></CodeBlock> :
        preview.kind === "image" ? <img src={preview.value} alt={attachment.name} className={cn("max-w-full object-contain", gallery ? "max-h-full" : "max-h-[45dvh]")} /> :
        preview.kind === "error" ? <ProblemDisplay problem={preview.problem} /> :
        <Alert><CircleAlertIcon /><AlertDescription>{translate(locale, "conversation.contentUnavailable")}</AlertDescription></Alert>}
    </div>
    {saveError && <ProblemDisplay problem={saveError} actions={{ retry: () => void save() }} busy={saving || !canSave} />}
    <DialogFooter showCloseButton={!gallery} closeLabel={translate(locale, "conversation.close")}>
      {gallery?.reuse && attachment.available &&
        <DialogClose disabled={gallery.reuseDisabled} render={<Button variant="outline" />} onClick={gallery.reuse}>
          {translate(locale, "conversation.attachment.reuseInMessage")}
        </DialogClose>}
      {(gallery || canSave) &&
        <Button disabled={saving || !canSave} onClick={() => void save()}>
          {saving ? <Spinner data-icon="inline-start" /> : <DownloadIcon data-icon="inline-start" />}
          {translate(locale, gallery ? "conversation.attachment.saveImage" : "conversation.attachment.saveSubmittedContent")}
        </Button>}
    </DialogFooter>
  </>;
}
