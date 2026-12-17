import type { Metadata as AgentAttachment } from "./generated/daemonApi.ts";
import { ProblemError } from "./problems.ts";

export const maxAttachments = 8;
const maxDocumentBytes = 25 * 1024 * 1024;
const maxImageBytes = 10 * 1024 * 1024;
const imageTypes = ["image/png", "image/jpeg", "image/gif", "image/webp"];
// Match the daemon's Format::for_file and the native proxy's extension-based caps.
const imageExtensions = ["png", "jpg", "jpeg", "gif", "webp"];
const documentExtensions = [
  "txt", "text", "log", "rs", "c", "cpp", "h", "hpp", "cs", "swift", "go", "java", "kt", "rb", "py", "php",
  "js", "jsx", "ts", "tsx", "css", "sql", "sh", "toml", "ini", "md", "markdown", "mdown", "csv", "yaml", "yml",
  "json", "docx", "pptx", "xlsx", "xls", "ods", "pdf",
];
export const attachmentAccept = [...documentExtensions, ...imageExtensions].map(extension => `.${extension}`).join(",");

export type { Metadata as AgentAttachment } from "./generated/daemonApi.ts";
export type DraftAttachment = File | AgentAttachment;

export interface ChatUpload {
  key: string;
  assetId?: string;
  mayBeCommitted?: true;
}

export interface MessageSubmission {
  requestId: string;
  uploads: Map<File, ChatUpload>;
  controller: AbortController;
  posting?: true;
}

export function isAttachmentImage(mediaType: string): boolean {
  return imageTypes.includes(mediaType);
}

export function decodeAttachmentText(bytes: Uint8Array): string | undefined {
  // Match the daemon's markdown::decode_text. A BOM commits the file to UTF-8.
  const utf8Bom = bytes[0] === 0xef && bytes[1] === 0xbb && bytes[2] === 0xbf;
  for (const encoding of utf8Bom ? ["utf-8"] : ["utf-8", "gb18030"]) {
    try {
      const text = new TextDecoder(encoding, { fatal: true }).decode(bytes);
      if (text.includes("\0") || /^\p{White_Space}*(?:$|%PDF-)/u.test(text)) return undefined;
      return text;
    } catch {
      // Try the next permitted encoding without replacing invalid bytes.
    }
  }
  return undefined;
}

export function validateAttachment({ name, size }: File): void {
  const dot = name.lastIndexOf(".");
  if (name.trim() !== name || /[\\/:\p{Cc}]/u.test(name) || dot < 1 || !/[^. ]/.test(name.slice(0, dot))) {
    throw new ProblemError({ code: "shell_filename_invalid" });
  }
  if (new TextEncoder().encode(name).length > 255) {
    throw new ProblemError({ code: "desktop_attachment_filename_too_long", params: { name } });
  }
  const extension = name.slice(dot + 1).toLowerCase();
  const isImage = imageExtensions.includes(extension);
  if (!isImage && !documentExtensions.includes(extension)) {
    throw new ProblemError({ code: "desktop_attachment_format_unsupported", params: { name } });
  }
  if (size === 0) throw new ProblemError({ code: "desktop_attachment_empty", params: { name } });
  const sizeLimit = isImage ? maxImageBytes : maxDocumentBytes;
  if (size > sizeLimit) {
    throw new ProblemError({ code: "desktop_attachment_too_large", params: { name, max_kib: sizeLimit / 1024 } });
  }
}
