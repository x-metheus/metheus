import type { BotApproval, TranscriptionPlan, TransferLocation } from "./generated/daemonApi.ts";
import { translate } from "./i18n/catalogs.ts";
import type { Locale } from "./i18n/locale.ts";

function location(locale: Locale, place: TransferLocation) {
  switch (place.kind) {
    case "computer": return translate(locale, "conversation.approval.computer");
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
  if (target === "bot_computer" && tool.startsWith("bot_computer_")) return translate(locale, "conversation.approval.computer");
  const legacyId = /^Agent Daemon host \(([\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12})\)$/i.exec(target)?.[1];
  return legacyId ? translate(locale, "conversation.approval.daemonHost", { id: legacyId }) : target;
}

function browserOperation(locale: Locale, tool: string, operation: string): string {
  // These two fields are daemon markers in the tagged browser action JSON.
  // Never replace matching strings inside URLs, account names or legacy prose.
  let action: unknown;
  try {
    action = JSON.parse(operation);
  } catch {
    return operation;
  }
  if (!action || typeof action !== "object" || !("op" in action)) return operation;
  if (tool === "bot_computer_browser_read" && action.op === "web_read" &&
      "access" in action && action.access === "anonymous text only") {
    return JSON.stringify({ ...action, access: translate(locale, "conversation.approval.anonymousText") });
  }
  if (tool === "bot_computer_browser_fill" && action.op === "web_fill" &&
      "text" in action && action.text === "[omitted]") {
    return JSON.stringify({ ...action, text: translate(locale, "conversation.approval.omitted") });
  }
  return operation;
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

export function approvalOperation(locale: Locale, { display, operation, target, tool }: BotApproval): string {
  if (display) {
    switch (display.kind) {
      case "host_shell":
        return `${translate(locale, "conversation.approval.hostShellTimeout", { seconds: display.timeoutSecs.toLocaleString(locale) })}\n${operation}`;
      case "attach":
        return translate(locale, "conversation.approval.legacyAttach", { path: JSON.stringify(display.path) });
      case "read": case "edit":
        return translate(locale, `conversation.approval.${display.kind}`, { path: JSON.stringify(display.path) });
      case "write":
        return translate(locale, "conversation.approval.write", { path: JSON.stringify(display.path), bytes: display.bytes.toLocaleString(locale) });
      case "shell": case "install":
        return translate(locale, `conversation.approval.${display.kind}`, { cwd: JSON.stringify(display.cwd), command: JSON.stringify(display.command) });
      case "serve": case "wsgi":
        return translate(locale, `conversation.approval.${display.kind}`, { cwd: JSON.stringify(display.cwd), port: String(display.port), command: display.command });
      case "unserve":
        return translate(locale, "conversation.approval.unserve", { port: String(display.port), command: display.command });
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
  // Screen reads use stable operation IDs. Keep older free-form descriptions
  // and external argument data intact when no structured details are available.
  if (target === "bot_computer" && tool.startsWith("bot_computer_")) {
    if (tool === "bot_computer_browser_read" || tool === "bot_computer_browser_fill") {
      return browserOperation(locale, tool, operation);
    }
    switch (operation) {
      case "list_window_titles": return translate(locale, "conversation.approval.windows");
      case "inspect_controls": return translate(locale, "conversation.approval.controls");
      case "click_button": return translate(locale, "conversation.approval.click");
      case "append_text": return translate(locale, "conversation.approval.append");
      case "capture_screen": return translate(locale, "conversation.approval.capture");
    }
  }
  return operation;
}
