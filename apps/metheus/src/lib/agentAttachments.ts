import type { Metadata as AgentAttachment } from "./generated/daemonApi.ts";
import { ProblemError } from "./problems.ts";

// Match the limits and formats of the Agent Daemon's attachment exchange.
export const maxAttachments = 8;
export const maxMessageBytes = 2 * 1024 * 1024;
const maxTextBytes = 64 * 1024;
const maxImageBytes = 1024 * 1024;
const imageTypes = ["image/png", "image/jpeg", "image/gif", "image/webp"];
const textExtensions = [".txt", ".md", ".csv", ".tsv", ".log", ".json", ".yaml", ".yml", ".xml"];
export const attachmentAccept = ["text/*", ...textExtensions, ...imageTypes].join(",");

export type { Metadata as AgentAttachment } from "./generated/daemonApi.ts";

export type DraftAttachment = File | AgentAttachment;
export type AttachmentInput =
  | { type: "inline"; name: string; mediaType: string; content: string }
  | { type: "reference"; id: string };

export function isAttachmentImage(mediaType: string): boolean {
  return imageTypes.includes(mediaType);
}

function imageContent(file: File): Promise<string> {
  const { promise, resolve, reject } = Promise.withResolvers<string>();
  const reader = new FileReader();
  reader.onerror = reader.onabort = () => reject(reader.error);
  reader.onload = () => {
    const url = reader.result as string;
    resolve(url.slice(url.indexOf(",") + 1));
  };
  reader.readAsDataURL(file);
  return promise;
}

export async function prepareAttachment(attachment: DraftAttachment): Promise<AttachmentInput> {
  if (!(attachment instanceof File)) return { type: "reference", id: attachment.id };
  const { name, type, size } = attachment;
  if (!name.trim() || /[\\/\p{Cc}]/u.test(name)) throw new ProblemError({ code: "shell_filename_invalid" });
  if (new TextEncoder().encode(name).length > 255) {
    throw new ProblemError({ code: "desktop_attachment_filename_too_long", params: { name } });
  }
  const isImage = isAttachmentImage(type);
  if (!isImage && !type.startsWith("text/") && !textExtensions.some(extension => name.toLowerCase().endsWith(extension))) {
    throw new ProblemError({ code: "desktop_attachment_format_unsupported", params: { name } });
  }
  if (size === 0) throw new ProblemError({ code: "desktop_attachment_empty", params: { name } });
  const sizeLimit = isImage ? maxImageBytes : maxTextBytes;
  if (size > sizeLimit) {
    throw new ProblemError({ code: "desktop_attachment_too_large", params: { name, max_kib: sizeLimit / 1024 } });
  }
  const inaccessible = (cause: unknown) => {
    throw new ProblemError({ code: "desktop_attachment_unreadable", params: { name } }, undefined, { cause });
  };
  if (isImage) {
    const content = await imageContent(attachment).catch(inaccessible);
    return { type: "inline", name, mediaType: type, content };
  }
  const bytes = await attachment.arrayBuffer().catch(inaccessible);
  let content: string;
  try {
    content = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes);
  } catch (cause) {
    throw new ProblemError({ code: "desktop_attachment_text_invalid", params: { name } }, undefined, { cause });
  }
  if (!content.trim() || content.includes("\0")) throw new ProblemError({ code: "desktop_attachment_text_invalid", params: { name } });
  return { type: "inline", name, mediaType: "text/plain", content };
}
