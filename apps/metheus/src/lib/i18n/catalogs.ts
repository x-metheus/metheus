import { en, type Catalog } from "./en.ts";
import { ja } from "./ja.ts";
import type { Locale } from "./locale.ts";
import { zhHans } from "./zh-Hans.ts";
import { zhHant } from "./zh-Hant.ts";

export const catalogs = { en, "zh-Hans": zhHans, "zh-Hant": zhHant, ja } satisfies Record<Locale, Catalog>;

export const placeholderPattern = /\{([^{}]+)\}/g;

type MessageKey = keyof Catalog;
export type PlaceholderNames<Message> = Message extends `${string}{${infer Name}}${infer Rest}`
  ? Name | PlaceholderNames<Rest>
  : never;
type MessageArgs<Key extends MessageKey> = [PlaceholderNames<typeof en[Key]>] extends [never]
  ? []
  : [values: Record<PlaceholderNames<typeof en[Key]>, string>];

export type PlainMessageKey = { [Key in MessageKey]: MessageArgs<Key> extends [] ? Key : never }[MessageKey];

export function translate<Key extends MessageKey>(locale: Locale, key: Key, ...args: MessageArgs<Key>): string {
  const message = catalogs[locale][key];
  const values: Readonly<Record<string, string>> | undefined = args[0];
  return values ? fillPlaceholders(message, values) : message;
}

export function fillPlaceholders(message: string, values: Readonly<Record<string, string | number>>): string {
  return message.replace(placeholderPattern, (placeholder, name: string) =>
    Object.hasOwn(values, name) ? String(values[name]) : placeholder);
}
