import { expect, test } from "bun:test";
import mcpCatalog from "../../../crates/daemon-core/src/mcp/mcpCatalog.json";
import { catalogs, placeholderPattern, translate } from "../src/lib/i18n/catalogs.ts";
import { languageNames, type Locale } from "../src/lib/i18n/locale.ts";
import { problemCatalogs, problemControls } from "../src/lib/problems.ts";

const identicalToEnglishCap = 0.1;

function placeholders(message: string): string[] {
  return [...new Set(Array.from(message.matchAll(placeholderPattern), match => match[1]!))].sort();
}

function checkTranslations<Key extends string>(
  name: string, translations: Record<Locale, Record<Key, string>>, keptInEnglish: ReadonlySet<Key> = new Set(),
) {
  test(`${name} covers every Display Language`, () => {
    expect(Object.keys(translations).sort()).toEqual(Object.keys(languageNames).sort());
  });
  const english = translations.en;
  const englishKeys = Object.keys(english) as Key[];
  for (const locale of ["zh-Hans", "zh-Hant", "ja"] as const) {
    const catalog = translations[locale];
    test(`${name} in ${locale} has the same keys and placeholders as English`, () => {
      expect(Object.keys(catalog).sort()).toEqual([...englishKeys].sort());
      for (const key of englishKeys) {
        expect(placeholders(catalog[key]), key).toEqual(placeholders(english[key]));
      }
    });

    test(`${name} in ${locale} has its own translations`, () => {
      expect(catalog).not.toBe(english);
      const keysToTranslate = englishKeys.filter(key => !keptInEnglish.has(key));
      const identical = keysToTranslate.filter(key => catalog[key] === english[key]);
      expect(identical.length / keysToTranslate.length, identical.join(", ")).toBeLessThanOrEqual(identicalToEnglishCap);
    });
  }
}

checkTranslations("App text", catalogs, new Set(["native.notification.title", "native.menu.application"]));
checkTranslations("Problem messages", problemCatalogs);
checkTranslations("Problem controls", problemControls);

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
