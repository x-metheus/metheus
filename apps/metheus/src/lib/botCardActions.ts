import type { CardResponseInput } from "./agentDaemon.ts";

export function actionMetadata(event: NonNullable<CardResponseInput["action"]>["action"] | undefined) {
  return event?.metadata.extensions.metheus;
}

export function record(value: unknown): Record<string, unknown> | undefined {
  return value && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : undefined;
}

function responseEvent(component: Record<string, unknown> | undefined) {
  return component?.component === "Button" ? record(record(component.action)?.event) : undefined;
}

export function isResponseButton(component: Record<string, unknown> | undefined): boolean {
  return responseEvent(component) !== undefined;
}

export function resolvePointer(path: string, data: unknown): unknown {
  if (path === "") return data;
  return path.slice(1).split("/").reduce<unknown>((parent, token) => {
    const key = token.replaceAll("~1", "/").replaceAll("~0", "~");
    if (Array.isArray(parent) && !/^(0|[1-9]\d*)$/.test(key)) return undefined;
    return parent && typeof parent === "object" && Object.hasOwn(parent, key)
      ? (parent as Record<string, unknown>)[key] : undefined;
  }, data);
}

export function resolveA2uiPointer(path: string, data: unknown): unknown {
  const segments = path.split("/").filter(Boolean);
  return resolvePointer(segments.length ? `/${segments.join("/")}` : "", data);
}

export type ResolveBinding = (path: string) => unknown;

export function bindingResolver(data: Record<string, unknown>, item?: unknown): ResolveBinding {
  return path => {
    if (item === undefined) return resolvePointer(path, data);
    if (path === "" || path === ".") return item;
    return resolveA2uiPointer(path, path.startsWith("/") ? data : item);
  };
}

const formFields = ["TextField", "CheckBox", "ChoicePicker", "Slider", "DateTimeInput"] as const;
export type BotCardFieldKind = typeof formFields[number];

export function isFormField(component: string): component is BotCardFieldKind {
  return formFields.some(name => name === component);
}

export function initialFieldValue(properties: Record<string, unknown>, data: Record<string, unknown>) {
  const path = record(properties.value)?.["@path"];
  return typeof path === "string" ? resolvePointer(path, data) : properties.value;
}

export function datetimeType(properties: Record<string, unknown>) {
  return properties.enableTime ? (properties.enableDate ? "datetime-local" : "time") : "date";
}

export function displayedDate(value: string, type: ReturnType<typeof datetimeType>) {
  // Native inputs edit wall-clock values. Keep any original offset on untouched defaults.
  return type === "datetime-local" ? value.replace(/(?:Z|[+-]\d\d:\d\d)$/i, "") : value;
}

export function wallClockTimestamp(value: string, type: ReturnType<typeof datetimeType>): number {
  const local = displayedDate(value, type);
  // Anchor wall-clock values to UTC so ordering and formatting preserve their written time.
  if (type === "time") return Date.parse(`2000-01-01T${local}Z`);
  if (type === "date") return Date.parse(`${local}T00:00:00Z`);
  return Date.parse(`${local}Z`);
}

function validDate(value: unknown, type: ReturnType<typeof datetimeType>) {
  if (typeof value !== "string") return false;
  const local = displayedDate(value, type);
  const date = "(\\d{4}-\\d{2}-\\d{2})";
  const time = "(?:[01]\\d|2[0-3]):[0-5]\\d(?::[0-5]\\d(?:\\.\\d{1,9})?)?";
  const shape = new RegExp(`^(?:${type === "time" ? time : type === "date" ? date : `${date}T${time}`})$`);
  const match = shape.exec(local);
  if (!match || (local !== value && !Number.isFinite(Date.parse(value)))) return false;
  const day = match[1];
  const parsed = day && Date.parse(`${day}T00:00:00Z`);
  return !day || (typeof parsed === "number" && Number.isFinite(parsed) && new Date(parsed).toISOString().slice(0, 10) === day);
}

const predicates = new Set(["required", "regex", "length", "numeric", "email", "and", "or", "not"]);

// Keep in sync with PORTABLE_REGEX_TOKENS and portable_pattern in checks.rs.
const portableRegexTokens = /^(?:\\(?:[dDwWsSbBfnrtv^$\\.*+?()[\]{}|/\-]|x[0-9A-Fa-f]{2}|u(?:[0-9A-Ca-cE-Fe-f][0-9A-Fa-f]|[Dd][0-7])[0-9A-Fa-f]{2})|\(\?:|[^\\])/u;
const regexRepeat = /^\{([0-9]+)(?:,([0-9]*))?\}/;
const maxRegexSize = 256;

function portableRegex(pattern: string): boolean {
  if (Array.from(pattern).length > maxRegexSize) return false;
  try { new RegExp(pattern, "u"); } catch { return false; }
  const groups = [0];
  let classSize = 0;
  let atomSize = 0;
  for (let rest = pattern; rest;) {
    let token = portableRegexTokens.exec(rest)?.[0];
    if (!token) return false;
    let size = 0;
    let repeatable = false;
    if (classSize) {
      if (token === "]") {
        size = classSize;
        classSize = 0;
        repeatable = true;
      } else {
        if (["[", "(?:", "\\b", "\\B"].includes(token) || /^(?:&&|--|~~)/.test(rest)) return false;
        classSize++;
      }
    } else if (token === "[") {
      if (rest.startsWith("[]") || rest.startsWith("[^]")) return false;
      classSize = 1;
    } else if (token === "(" || token === "(?:") {
      if (token === "(" && rest.startsWith("(?")) return false;
      groups.push(1);
    } else if (token === ")") {
      size = groups.pop()!;
      repeatable = true;
    } else if (token === "{") {
      const repeat = regexRepeat.exec(rest)!;
      token = repeat[0];
      size = atomSize * Math.max(0, Number(repeat[2] || repeat[1]) - 1);
    } else if (!["*", "+", "?"].includes(token)) {
      size = 1;
      repeatable = !["^", "$", "|", "\\b", "\\B"].includes(token);
    }
    // Match the daemon's size bound after expanding counted repetitions.
    const group = groups.length - 1;
    groups[group] = groups[group]! + size;
    if (groups[group]! > maxRegexSize) return false;
    atomSize = repeatable ? size : 0;
    rest = rest.slice(token.length);
  }
  return true;
}

function validCheck(value: unknown): boolean {
  if (Array.isArray(value)) return value.every(validCheck);
  const fields = record(value);
  if (!fields) return true;
  if (typeof fields["@call"] === "string" && !predicates.has(fields["@call"])) return false;
  if (fields["@call"] === "regex") {
    const pattern = record(fields.args)?.pattern;
    if (typeof pattern !== "string" || !portableRegex(pattern)) return false;
  }
  return Object.values(fields).every(validCheck);
}

// Additional constraints for writable bindings and known default values.
export function validFormComponent(component: string, props: Record<string, unknown>, data: Record<string, unknown>,
  paths: Set<string>, scopes: ResolveBinding[]) {
  const checks = props["@checks"];
  if (!validCheck(checks) || (checks !== undefined && component === "Button" && !responseEvent({ ...props, component }))) return false;
  if (!isFormField(component)) return true;
  const path = record(props.value)?.["@path"];
  if (typeof path === "string") {
    const parent = path.slice(0, path.lastIndexOf("/"));
    if (!path || (!record(resolvePointer(parent, data)) && resolvePointer(path, data) === undefined)) return false;
    for (const other of paths) {
      if (other === path || other.startsWith(`${path}/`) || path.startsWith(`${other}/`)) return false;
    }
    paths.add(path);
  }
  return scopes.every(resolve => validFieldValue(component, props, initialFieldValue(props, data), resolve));
}

function validFieldValue(component: BotCardFieldKind, props: Record<string, unknown>, value: unknown, resolve: ResolveBinding) {
  switch (component) {
    case "TextField":
      return value === undefined || (typeof value === "string"
        && (props.variant !== "number" || value === "" || (/^[+-]?(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?$/i.test(value.trim()) && Number.isFinite(Number(value)))));
    case "CheckBox":
      return value === undefined || typeof value === "boolean";
    case "ChoicePicker": {
      const options = (props.options as { value: string }[]).map(option => option.value);
      return new Set(options).size === options.length && (value === undefined || (Array.isArray(value)
        && new Set(value).size === value.length && value.every(option => options.includes(option))
        && (props.variant === "multipleSelection" || value.length <= 1)));
    }
    case "Slider": {
      const min = typeof props.min === "number" ? props.min : 0;
      const max = props.max as number;
      if (!(max > min) || !Number.isFinite(max - min)) return false;
      if (value === undefined) return true;
      if (typeof value !== "number" || value < min || value > max) return false;
      const position = (value - min) / (max - min) * (props.steps as number);
      return props.steps === undefined || Math.abs(position - Math.round(position)) <= 1e-9;
    }
    case "DateTimeInput": {
      const type = datetimeType(props);
      const low = fixedText(props.min, resolve);
      const high = fixedText(props.max, resolve);
      if ((props.min !== undefined && !validDate(low, type)) || (props.max !== undefined && !validDate(high, type))) return false;
      if (value !== undefined && value !== "" && !validDate(value, type)) return false;
      const min = low === undefined ? -Infinity : wallClockTimestamp(low, type);
      const max = high === undefined ? Infinity : wallClockTimestamp(high, type);
      if (!(min <= max)) return false;
      if (typeof value !== "string" || value === "") return true;
      const timestamp = wallClockTimestamp(value, type);
      return timestamp >= min && timestamp <= max;
    }
  }
}

function fixedText(value: unknown, resolve: ResolveBinding) {
  const path = record(value)?.["@path"];
  const resolved = typeof path === "string" ? resolve(path) : value;
  return typeof resolved === "string" ? resolved : undefined;
}

// Snapshot fixed context before drafts are applied to the renderer's data model.
function resolveContext(value: unknown, resolve: ResolveBinding): unknown {
  if (Array.isArray(value)) {
    const items = value.map(child => resolveContext(child, resolve));
    return items.includes(undefined) ? undefined : items;
  }
  const fields = record(value);
  if (!fields) return value;
  if (typeof fields["@path"] === "string") return resolve(fields["@path"]);
  if ("@call" in fields) return;
  const entries = Object.entries(fields).map(([key, child]) => [key, resolveContext(child, resolve)] as const);
  return entries.some(([, child]) => child === undefined) ? undefined : Object.fromEntries(entries);
}

export type BotCardButton = { label: string } & (
  | { kind: "response"; event: { name: string; context: Record<string, unknown>; userMessage?: string } }
  | { kind: "link"; url: string }
);

// The catalog schema and pointer syntax are checked before resolving button properties.
export function resolveButton(
  component: Record<string, unknown>, child: Record<string, unknown> | undefined, resolve: ResolveBinding,
): BotCardButton | undefined {
  const label = child?.component === "Text" ? fixedText(child.text, resolve) : undefined;
  if (!label || !label.replace(/\p{White_Space}/gu, "")) return;
  const event = responseEvent(component);
  if (event) {
    const context = record(resolveContext(event.context ?? {}, resolve));
    const userMessage = fixedText(event.userMessage, resolve);
    if (typeof event.name !== "string" || !event.name.replace(/\p{White_Space}/gu, "") || !context
      || (event.userMessage !== undefined && userMessage === undefined)) return;
    return { kind: "response", label, event: { name: event.name, context, ...(userMessage !== undefined && { userMessage }) } };
  }
  const args = record(record(record(component.action)?.functionCall)?.args);
  const url = fixedText(args?.url, resolve);
  if (!url || !/^https?:\/\//i.test(url)) return;
  const parsed = URL.parse(url);
  if (parsed && (parsed.protocol === "http:" || parsed.protocol === "https:")) return { kind: "link", label, url: parsed.href };
}
