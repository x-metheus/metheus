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
import { getShell } from "../lib/shell.ts";
import { RemoteImageElement } from "./RemoteImageElement.tsx";

type Preview = { kind: "text" | "image" | "unavailable" | "error"; value: string };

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
        if (responseType !== mediaType) throw new Error("Unexpected attachment format");
        if (isText) {
          show({ kind: "text", value: await response.text() });
        } else {
          const blob = await response.blob();
          if (signal.aborted) return;
          url = URL.createObjectURL(blob);
          show({ kind: "image", value: url });
        }
      } catch (error) {
        if (error instanceof DaemonError && (error.status === 404 || error.status === 410)) {
          show({ kind: "unavailable", value: "Submitted content is unavailable." });
        } else {
          show({ kind: "error", value: "Could not load the submitted content. Check the connection and reopen the attachment." });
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
  const remote = "url" in source;
  const name = remote ? source.name : source.attachment.name;
  const Icon = !remote && source.attachment.mediaType === "text/plain" ? FileTextIcon : ImageIcon;
  return <DialogContent className={cn(gallery ? "max-h-[calc(100dvh-2rem)] overflow-y-auto sm:max-w-[min(64rem,calc(100%-2rem))]" : "sm:max-w-xl")}>
    <DialogHeader className="min-w-0 pr-8">
      <DialogTitle className="flex items-center gap-2 wrap-anywhere">
        <Icon className="size-4 shrink-0" aria-hidden="true" />
        {name}
      </DialogTitle>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <DialogDescription aria-live={gallery ? "polite" : undefined}>
          {gallery ? `Image ${gallery.index + 1} of ${gallery.count}` : "Preview of the submitted content."}
        </DialogDescription>
        {gallery && gallery.count > 1 && <div className="flex gap-2">
          <Button variant="outline" size="sm" aria-label="Previous image" onClick={() => gallery.move(-1)}>Previous</Button>
          <Button variant="outline" size="sm" aria-label="Next image" onClick={() => gallery.move(1)}>Next</Button>
        </div>}
      </div>
    </DialogHeader>
    {remote ? <RemoteImagePreview key={source.url} {...source} /> :
      <AttachmentPreviewDetails key={source.attachment.id} {...source} gallery={gallery} />}
  </DialogContent>;
}

function RemoteImagePreview({ url, name }: RemoteImage) {
  const [saveError, setSaveError] = useState("");
  const [saving, setSaving] = useState(false);
  const [saved, setSaved] = useState(false);
  const [load, setLoad] = useState<"loading" | "loaded" | "error">("loading");

  async function save() {
    setSaveError("");
    setSaved(false);
    setSaving(true);
    try {
      await getShell().attachments.saveRemoteImage(url, sanitizeFilename(name));
      setSaved(true);
    } catch (error) {
      setSaveError(typeof error === "string" ? error : `Could not save “${name}”.`);
    }
    finally { setSaving(false); }
  }

  return <>
    <div className={galleryImageFrame}>
      {load === "error" ? <span role="status">Content unavailable</span> :
        <RemoteImageElement src={url} alt={name}
          className={cn("max-h-full max-w-full object-contain", load !== "loaded" && "invisible")}
          onLoad={() => setLoad("loaded")} onError={() => setLoad("error")} />}
    </div>
    {saveError && <Alert variant="destructive" role="alert"><CircleAlertIcon /><AlertDescription>{saveError}</AlertDescription></Alert>}
    <p role="status" className={cn("text-sm text-muted-foreground", !saved && "sr-only")}>{saved ? "Image saved to Downloads." : ""}</p>
    <DialogFooter>
      <Button disabled={saving || load === "error"} onClick={() => void save()}>
        {saving ? <Spinner data-icon="inline-start" /> : <DownloadIcon data-icon="inline-start" />}
        Save image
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
  const [saveError, setSaveError] = useState("");
  const [saving, setSaving] = useState(false);
  const isText = attachment.mediaType === "text/plain";
  const canPreview = attachment.available && (isText || isAttachmentImage(attachment.mediaType));
  const preview = useAttachmentPreview(botId, attachment, canPreview, connected);
  const canSave = preview?.kind === "text" || preview?.kind === "image";

  async function save() {
    setSaveError("");
    setSaving(true);
    const name = sanitizeFilename(attachment.name);
    const extension = isText ? "txt" : attachment.mediaType.slice("image/".length);
    const lower = name.toLowerCase();
    const hasExtension = lower.endsWith(`.${extension}`) || (extension === "jpeg" && lower.endsWith(".jpg"));
    try { await agentDaemon.saveAttachment(botId, attachment.id, hasExtension ? name : `${name}.${extension}`); }
    catch { setSaveError(`Could not save “${attachment.name}”. Check the connection and Downloads permissions.`); }
    finally { setSaving(false); }
  }

  return <>
    <div className={gallery ? galleryImageFrame : undefined}>
      {!canPreview ? <p>Submitted content is unavailable.</p> :
        !preview && !connected ? <p role="status">Connect to the Agent Daemon to preview submitted content.</p> :
        !preview ? <p role="status" className="flex items-center gap-2"><Spinner /> Loading submitted content…</p> :
        preview.kind === "text" ? <CodeBlock><CodeBlockContent wrap className="max-h-[45dvh]">{preview.value}</CodeBlockContent></CodeBlock> :
        preview.kind === "image" ? <img src={preview.value} alt={attachment.name} className={cn("max-w-full object-contain", gallery ? "max-h-full" : "max-h-[45dvh]")} /> :
        <Alert variant={preview.kind === "error" ? "destructive" : "default"}><CircleAlertIcon /><AlertDescription>{preview.value}</AlertDescription></Alert>}
    </div>
    {saveError && <Alert variant="destructive" role="alert"><CircleAlertIcon /><AlertDescription>{saveError}</AlertDescription></Alert>}
    <DialogFooter showCloseButton={!gallery}>
      {gallery?.reuse && attachment.available &&
        <DialogClose disabled={gallery.reuseDisabled} render={<Button variant="outline" />} onClick={gallery.reuse}>
          Reuse in message
        </DialogClose>}
      {(gallery || canSave) &&
        <Button disabled={saving || !canSave} onClick={() => void save()}>
          {saving ? <Spinner data-icon="inline-start" /> : <DownloadIcon data-icon="inline-start" />}
          {gallery ? "Save image" : "Save submitted content"}
        </Button>}
    </DialogFooter>
  </>;
}
