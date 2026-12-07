import { expect, test } from "bun:test";
import mcpCatalog from "../../agent-daemon/src/mcp/mcpCatalog.json";
import { catalogs, placeholderPattern, translate } from "../src/lib/i18n/catalogs.ts";
import { languageNames } from "../src/lib/i18n/locale.ts";

test("there is a catalog for every Display Language", () => {
  expect(Object.keys(catalogs).sort()).toEqual(Object.keys(languageNames).sort());
});

const { en: english, ...translations } = catalogs;
const englishKeys = Object.keys(english) as (keyof typeof english)[];
const keptInEnglish = new Set<keyof typeof english>(["native.notification.title", "native.menu.application"]);
const identicalToEnglishCap = 0.1;

function placeholders(message: string): string[] {
  return [...new Set(Array.from(message.matchAll(placeholderPattern), match => match[1]!))].sort();
}

for (const [locale, catalog] of Object.entries(translations)) {
  test(`${locale} has the same message keys and placeholders as English`, () => {
    expect(Object.keys(catalog).sort()).toEqual([...englishKeys].sort());
    for (const key of englishKeys) {
      expect(placeholders(catalog[key]), key).toEqual(placeholders(english[key]));
    }
  });

  test(`${locale} has its own translations`, () => {
    expect(catalog).not.toBe(english);
    const keysToTranslate = englishKeys.filter(key => !keptInEnglish.has(key));
    const identical = keysToTranslate.filter(key => catalog[key] === english[key]);
    expect(identical.length / keysToTranslate.length, identical.join(", ")).toBeLessThanOrEqual(identicalToEnglishCap);
  });
}

test("every official MCP entry and category has text in every Display Language", () => {
  const services = Object.values(mcpCatalog).flatMap(provider => Object.values(provider.services));
  const keys = new Set(services.flatMap(({ id, category }) => [
    `mcpStore.description.${id}`,
    `mcpStore.category.${category}`,
  ]));

  for (const [locale, catalog] of Object.entries(catalogs)) {
    const messages = new Map<string, string>(Object.entries(catalog));
    for (const key of keys) {
      expect(messages.get(key)?.trim(), `${locale}: ${key}`).toBeTruthy();
    }
  }
});

test("lookup fills placeholders in the selected language", () => {
  expect(translate("ja", "general.systemFallback", { language: "English" })).toBe("システム (English)");
});
