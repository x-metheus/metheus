import type { BotApproval, TranscriptionPlan, TransferLocation } from "./generated/daemonApi.ts";
import { translate } from "./i18n/catalogs.ts";
import type { Locale } from "./i18n/locale.ts";

function location(locale: Locale, place: TransferLocation): string {
  switch (place.kind) {
    case "workspace": return translate(locale, "conversation.approval.workspace");
    case "device": return translate(locale, "conversation.approval.device", { name: JSON.stringify(place.name) });
  }
}

export function approvalTargetLabel(locale: Locale, { target, display, tool }: BotApproval) {
  if (display?.kind === "web_snapshot" || (tool === "web_fetch" && target === "public_web")) {
    return translate(locale, "conversation.approval.publicWeb");
  }
  if (display?.kind === "transfer") {
    const sources = display.sources.map(source => location(locale, source));
    return `${new Intl.ListFormat(locale).format(sources)} → ${location(locale, display.destination)}`;
  }
  if (typeof target !== "string") {
    if (target.kind === "device") return location(locale, target);
    return translate(locale, "conversation.approval.daemonHost", { id: target.id });
  }
  const legacyId = /^Agent Daemon host \(([\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12})\)$/i.exec(target)?.[1];
  return legacyId ? translate(locale, "conversation.approval.daemonHost", { id: legacyId }) : target;
}

export function transcriptionDetails(locale: Locale, plan: TranscriptionPlan) {
  const numbers = new Intl.NumberFormat(locale);
  const pages = (values: number[]) => values.map(n => numbers.format(n)).join(", ") || "—";
  return translate(locale, "conversation.approval.transcribe", {
    provider: plan.provider, model: plan.model, filename: JSON.stringify(plan.filename),
    bot: plan.bot_id, document: plan.document_id, revision: numbers.format(plan.document_revision),
    selected: pages(plan.selected_pages), total: numbers.format(plan.total_pages),
    send: pages(plan.send_pages), count: numbers.format(plan.send_pages.length),
    retry: pages(plan.retry_pages), tokens: numbers.format(plan.max_tokens),
  }) + " " + translate(locale, "library.transcription.limits", {
    cached: pages(plan.selected_pages.filter(page => plan.cached_pages.includes(page))),
    limit: numbers.format(plan.document_page_limit), remaining: numbers.format(plan.remaining_tokens),
  });
}

export function approvalOperation(locale: Locale, { display, operation }: BotApproval): string {
  if (display) {
    switch (display.kind) {
      case "host_shell":
        return `${translate(locale, "conversation.approval.hostShellTimeout", { seconds: display.timeoutSecs.toLocaleString(locale) })}\n${operation}`;
      case "library_transcription": return transcriptionDetails(locale, display.plan);
      case "workspace_snapshot": case "workspace_link":
        return translate(locale, `conversation.approval.${display.kind}`, { path: JSON.stringify(display.path) });
      case "web_snapshot":
        return translate(locale, "conversation.approval.web_snapshot", { url: display.url });
      case "workspace_attach":
        return translate(locale, "conversation.approval.attach", { paths: JSON.stringify(display.paths) });
      case "transfer": return operation;
    }
  }
  return operation;
}
