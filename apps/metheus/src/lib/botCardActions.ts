import type { ReplyCard } from "./agentDaemon.ts";

export function record(value: unknown): Record<string, unknown> | undefined {
  return value && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : undefined;
}

function responseEvent(component: Record<string, unknown> | undefined) {
  return component?.component === "Button" ? record(record(component.action)?.event) : undefined;
}

export function isInteractiveCard(card: ReplyCard): boolean {
  if (card.kind === "question") return true;
  const components = record(record(card.messages[1])?.updateComponents)?.components;
  return Array.isArray(components) && components.some(component => responseEvent(record(component)) !== undefined);
}

export function resolvePointer(path: string, data: Record<string, unknown>): unknown {
  if (path === "") return data;
  return path.slice(1).split("/").reduce<unknown>((parent, token) => {
    const key = token.replaceAll("~1", "/").replaceAll("~0", "~");
    if (Array.isArray(parent) && !/^(0|[1-9]\d*)$/.test(key)) return undefined;
    return parent && typeof parent === "object" && Object.hasOwn(parent, key)
      ? (parent as Record<string, unknown>)[key] : undefined;
  }, data);
}

function fixedText(value: unknown, data: Record<string, unknown>) {
  const path = record(value)?.["@path"];
  const resolved = typeof path === "string" ? resolvePointer(path, data) : value;
  return typeof resolved === "string" ? resolved : undefined;
}

function validContext(value: unknown, data: Record<string, unknown>): boolean {
  if (Array.isArray(value)) return value.every(child => validContext(child, data));
  const fields = record(value);
  if (!fields) return true;
  if (typeof fields["@path"] === "string") return resolvePointer(fields["@path"], data) !== undefined;
  return !("@call" in fields) && Object.values(fields).every(child => validContext(child, data));
}

export type BotCardButton = { label: string } & ({ kind: "response" } | { kind: "link"; url: string });

// The catalog schema and pointer syntax are checked before resolving button properties.
export function resolveButton(
  component: Record<string, unknown>, child: Record<string, unknown> | undefined, data: Record<string, unknown>,
): BotCardButton | undefined {
  const label = child?.component === "Text" ? fixedText(child.text, data) : undefined;
  if (!label || !label.replace(/\p{White_Space}/gu, "")) return;
  const event = responseEvent(component);
  if (event) {
    if (typeof event.name !== "string" || !event.name.replace(/\p{White_Space}/gu, "") || !validContext(event.context, data)
      || (event.userMessage !== undefined && fixedText(event.userMessage, data) === undefined)) return;
    return { kind: "response", label };
  }
  const args = record(record(record(component.action)?.functionCall)?.args);
  const url = fixedText(args?.url, data);
  if (!url || !/^https?:\/\//i.test(url)) return;
  const parsed = URL.parse(url);
  if (parsed && (parsed.protocol === "http:" || parsed.protocol === "https:")) return { kind: "link", label, url: parsed.href };
}
