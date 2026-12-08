import { cn } from "cn";
import { useInView } from "motion/react";
import { useRef, useState } from "react";
import { FileIcon, FileTextIcon, ImageIcon, PaperclipIcon } from "@/components/icons";
import { Attachment, AttachmentAction, AttachmentActions, AttachmentContent, AttachmentDescription, AttachmentGroup, AttachmentMedia, AttachmentTitle, AttachmentTrigger } from "@/components/ui/attachment";
import { Dialog, DialogTrigger } from "@/components/ui/dialog";
import { isAttachmentImage, type AgentAttachment } from "../lib/agentAttachments.ts";
import type { AgentMessage } from "../lib/agentDaemon.ts";
import type { ConnectionScope } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { AgentAttachmentPreview, useAttachmentPreview, type AttachmentSource, type PreviewSource, type RemoteImage } from "./AgentAttachmentPreview.tsx";
import { RemoteImageElement } from "./RemoteImageElement.tsx";

const imageTileLimit = 3;

export type MessageAttachmentContext = {
  botId: string;
  scope?: ConnectionScope | undefined;
  message: AgentMessage;
  connected: boolean;
  reuseDisabled: boolean;
  onReuse: (attachments: AgentAttachment[]) => void;
};

type AgentMessageAttachmentsProps = { remoteImages?: readonly RemoteImage[] } &
  (MessageAttachmentContext | { message?: undefined });

function sourceId(source: PreviewSource) {
  return "url" in source ? source.url : source.attachment.id;
}

export function AgentMessageAttachments(props: AgentMessageAttachmentsProps) {
  const { locale } = useDisplayLanguage();
  const [open, setOpen] = useState(false);
  const [selection, setSelection] = useState<{ kind: "image" | "file"; id: string; index: number }>();
  const [imageLoads, setImageLoads] = useState<Partial<Record<string, "loaded" | "error">>>({});
  const images: PreviewSource[] = [...(props.remoteImages ?? [])];
  const files: AttachmentSource[] = [];
  if (props.message) {
    for (const attachment of props.message.attachments ?? []) {
      const group = isAttachmentImage(attachment.mediaType) ? images : files;
      group.push({ botId: props.botId, scope: props.scope, attachment, connected: props.connected });
    }
  }
  const group = selection?.kind === "image" ? images : files;
  let selectedIndex = selection?.index ?? -1;
  // A message can reference the same attachment more than once.
  const current = group[selectedIndex];
  if (selection && (!current || sourceId(current) !== selection.id)) {
    selectedIndex = group.findIndex(source => sourceId(source) === selection.id);
  }
  const selected = group[selectedIndex];
  if (open && !selected) setOpen(false);
  const hiddenCount = images.length - imageTileLimit;

  return <Dialog open={open} onOpenChange={setOpen}>
    {images.length > 0 && <AttachmentGroup className="w-fit max-w-full gap-2 *:data-[slot=attachment]:flex-auto" role="group"
      aria-label={translate(locale, props.message?.role === "user" ? "conversation.attachment.images" : "conversation.attachment.replyImages")}>
      {images.slice(0, imageTileLimit).map((image, index) => {
        const remote = "url" in image;
        const id = sourceId(image);
        const name = remote ? image.name || translate(locale, "conversation.attachment.image") : image.attachment.name;
        const available = remote ? imageLoads[image.url] !== "error" : image.attachment.available;
        const overflow = index === imageTileLimit - 1 && hiddenCount > 0;
        const viewLabel = overflow ? translate(locale,
          new Intl.PluralRules(locale).select(hiddenCount) === "one" ? "conversation.attachment.viewMoreOne" : "conversation.attachment.viewMoreOther",
          { name, count: new Intl.NumberFormat(locale).format(hiddenCount) }) : translate(locale, "conversation.attachment.view", { name });
        const label = available ? viewLabel : translate(locale, "conversation.attachment.viewUnavailable", { view: viewLabel });
        return <Attachment key={`${id}:${index}`} orientation="vertical" className="h-28 w-36 overflow-hidden">
          {remote ? <AttachmentMedia variant="image" className="absolute inset-0 size-full rounded-none">
            {available && <RemoteImageElement src={image.url} alt="" loading="lazy"
              className={cn("absolute inset-0 size-full object-cover", imageLoads[image.url] !== "loaded" && "invisible")}
              onLoad={() => setImageLoads(loads => ({ ...loads, [image.url]: "loaded" }))}
              onError={() => setImageLoads(loads => ({ ...loads, [image.url]: "error" }))} />}
          </AttachmentMedia> : <ImageThumbnail {...image} />}
          {(overflow || !available) && <span aria-hidden="true" className={cn(
            "absolute text-center",
            overflow ? "inset-0 flex flex-col items-center justify-center gap-1 bg-background/75 text-foreground" : "inset-x-0 bottom-1 px-1",
          )}>
            {overflow && <span className="text-lg">{new Intl.NumberFormat(locale, { signDisplay: "always" }).format(hiddenCount + 1)}</span>}
            {!available && <span className="text-xs">{translate(locale, "conversation.contentUnavailable")}</span>}
          </span>}
          <DialogTrigger render={<AttachmentTrigger className="rounded-[inherit] focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring" />}
            aria-label={label} title={label} onClick={() => setSelection({ kind: "image", id, index })} />
        </Attachment>;
      })}
    </AttachmentGroup>}
    {props.message && files.length > 0 && <AttachmentGroup className="max-w-full">
      {files.map(({ attachment }, index) => {
        const view = translate(locale, "conversation.attachment.view", { name: attachment.name });
        const reuse = translate(locale, "conversation.attachment.reuse", { name: attachment.name });
        return <Attachment key={`${attachment.id}:${index}`} size="sm">
          <AttachmentMedia variant="icon">{isAttachmentImage(attachment.mediaType) ? <ImageIcon /> : <FileTextIcon />}</AttachmentMedia>
          <AttachmentContent className="max-w-48">
            <AttachmentTitle title={attachment.name}>{attachment.name}</AttachmentTitle>
            {!attachment.available && <AttachmentDescription>{translate(locale, "conversation.contentUnavailable")}</AttachmentDescription>}
          </AttachmentContent>
          <AttachmentActions>
            <DialogTrigger render={<AttachmentAction />} aria-label={view} title={view}
              onClick={() => setSelection({ kind: "file", id: attachment.id, index })}><FileIcon /></DialogTrigger>
            {attachment.available && <AttachmentAction aria-label={reuse} title={reuse}
              disabled={props.reuseDisabled} onClick={() => props.onReuse([attachment])}><PaperclipIcon /></AttachmentAction>}
          </AttachmentActions>
        </Attachment>;
      })}
    </AttachmentGroup>}
    {selected && <AgentAttachmentPreview source={selected} gallery={selection?.kind === "image" ? {
      index: selectedIndex,
      count: images.length,
      move: offset => {
        const index = (selectedIndex + offset + images.length) % images.length;
        setSelection({ kind: "image", id: sourceId(images[index]!), index });
      },
      ...(props.message && props.message.role === "user" && !("url" in selected) ? {
        reuse: () => props.onReuse([selected.attachment]),
        reuseDisabled: props.reuseDisabled,
      } : {}),
    } : undefined} />}
  </Dialog>;
}

function ImageThumbnail({ botId, scope, attachment, connected }: AttachmentSource) {
  const container = useRef<HTMLDivElement>(null);
  const visible = useInView(container, { once: true });
  const preview = useAttachmentPreview(botId, attachment, visible && attachment.available, connected, scope);
  return <AttachmentMedia ref={container} variant="image" className="absolute inset-0 size-full rounded-none">
    {preview?.kind === "image" ? <img src={preview.value} alt="" className="absolute inset-0 size-full object-cover" /> : <ImageIcon aria-hidden="true" />}
  </AttachmentMedia>;
}
