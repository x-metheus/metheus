import { decodeAttachmentText, isAttachmentImage } from "./agentAttachments.ts";
import { agentDaemon, DaemonError } from "./agentDaemon.ts";
import type { ConnectionScope } from "./generated/bindings.ts";
import type { LibraryCitation, LibraryItem, LibraryLocator, TranscriptionSelection } from "./generated/daemonApi.ts";
import { translate } from "./i18n/catalogs.ts";
import type { Locale } from "./i18n/locale.ts";

export type LibrarySource = Pick<LibraryCitation, "botId" | "documentId" | "documentRevision" | "title"> & { locator?: LibraryLocator };

export function sourceLocation(locale: Locale, at: LibraryLocator) {
  const format = new Intl.NumberFormat(locale);
  const labels = [];
  if (at.pageNumber) labels.push(translate(locale, "library.page", { number: format.format(at.pageNumber) }));
  if (at.slideNumber) labels.push(translate(locale, "library.slide", { number: format.format(at.slideNumber) }));
  // Keep the exact parser locator for preview, but render synthetic sections only once.
  const slideSection = at.slideNumber && at.sectionPath === `Slide ${at.slideNumber}`;
  if (at.sectionPath && !slideSection && at.sectionPath !== at.sheet && !labels.includes(at.sectionPath)) labels.push(at.sectionPath);
  if (at.sheet) labels.push(at.sheet);
  if (at.cellRange) labels.push(at.cellRange);
  else if (at.rowStart) labels.push(translate(locale, "library.rows", { range: format.formatRange(at.rowStart, at.rowEnd ?? at.rowStart) }));
  if (!labels.length && at.chunkIndex != null) labels.push(translate(locale, "library.passage", { number: format.format(at.chunkIndex + 1) }));
  return labels.join(" · ");
}

export function canTranscribe(item: LibraryItem) {
  return item.storage_mode === "private_asset" && !!item.asset_id && item.source_status === "available" &&
    item.available_actions?.includes("transcribe") && !!item.media_type &&
    (item.media_type === "application/pdf" || isAttachmentImage(item.media_type));
}

export function transcriptionSelection(mode: "default" | "range" | "whole", range: string, total: number,
  current?: number): TranscriptionSelection | undefined {
  if (total < 1) return;
  if (mode === "whole") return total <= 20 ? { kind: "whole" } : undefined;
  if (mode === "default") {
    if (current === undefined) return { kind: "first" };
    if (Number.isSafeInteger(current) && current >= 1 && current <= total) return { kind: "current", value: current };
    return;
  }
  const pages = new Set<number>();
  for (const part of range.split(",")) {
    const match = /^(\d+)(?:\s*-\s*(\d+))?$/.exec(part.trim());
    if (!match) return;
    const start = Number(match[1]);
    const end = Number(match[2] ?? match[1]);
    if (start < 1 || end < start || end > total || pages.size + (end - start + 1) > 20) return;
    for (let page = start; page <= end; page++) {
      if (pages.has(page)) return;
      pages.add(page);
    }
  }
  return { kind: "pages", value: [...pages].sort((a, b) => a - b) };
}

function unavailable() {
  return new DaemonError(404, { code: "library_document_not_found" });
}

export async function authorizedSource(scope: ConnectionScope, botId: string, source: LibrarySource, signal: AbortSignal) {
  if (source.botId !== botId || !Number.isSafeInteger(source.documentRevision) || source.documentRevision < 1) throw unavailable();
  const metadata = await agentDaemon.libraryMetadata(botId, source.documentId, signal, scope);
  const { item } = metadata;
  if (metadata.bot_id !== botId || item.document_id !== source.documentId || item.document_revision !== source.documentRevision
    || item.source_status !== "available" || !item.available_actions.includes("preview")) throw unavailable();
  return item;
}

export async function loadLibraryPreview(scope: ConnectionScope, botId: string, source: LibrarySource, signal: AbortSignal) {
  const item = await authorizedSource(scope, botId, source, signal);
  const { documentId, documentRevision, locator } = source;
  const pdf = item.media_type === "application/pdf";
  const page = pdf ? (locator ? locator.pageNumber : 1) : undefined;
  let image: Blob | undefined;
  let text: string | undefined;
  try {
    if (page) {
      const { bytes, contentType } = await agentDaemon.libraryPdfPage(botId, documentId, documentRevision, page, signal, scope);
      if (contentType !== "image/png") throw unavailable();
      image = new Blob([new Uint8Array(bytes)], { type: contentType });
    } else if (!locator && item.media_type && (isAttachmentImage(item.media_type) || (item.asset_id && item.media_type.startsWith("text/")))) {
      const { bytes, contentType } = item.asset_id
        ? await agentDaemon.attachment(botId, item.asset_id, signal, scope)
        : await agentDaemon.libraryLinkedImage(botId, documentId, documentRevision, signal, scope);
      if (contentType.split(";", 1)[0] !== item.media_type) throw unavailable();
      if (isAttachmentImage(item.media_type)) image = new Blob([new Uint8Array(bytes)], { type: item.media_type });
      else text = decodeAttachmentText(new Uint8Array(bytes));
    } else {
      text = await agentDaemon.libraryPassage(botId, documentId, documentRevision, locator, signal, scope);
      if (typeof text !== "string") throw unavailable();
    }
  } catch (error) {
    // Unindexed and unsupported drawer files can still offer the original.
    if (locator || !item.asset_id || signal.aborted || !(error instanceof DaemonError)
      || !(error.status === 404 || (pdf && error.status === 500))) throw error;
  }
  const current = await authorizedSource(scope, botId, source, signal);
  if (current.asset_id !== item.asset_id || current.media_type !== item.media_type) throw unavailable();
  return { item: current, text, image, page };
}

// Compare calendar dates, not elapsed hours. The Daemon has already applied
// the saved or host offset at each instant, which can differ within a week.
export function libraryDay(now: string, created: string) {
  const days = (Date.parse(now.slice(0, 10)) - Date.parse(created.slice(0, 10))) / 86_400_000;
  return days <= 0 ? "today" : days <= 7 ? "week" : "older";
}

export function libraryTimestamp(locale: Locale, created: string) {
  // Format the supplied wall clock without converting to the desktop's zone.
  const wallClock = new Date(`${created.slice(0, 16)}Z`);
  return wallClock.toLocaleString(locale, { timeZone: "UTC", month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
}
