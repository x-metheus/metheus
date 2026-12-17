import { expect, test } from "bun:test";
import { catalog as avatarStyles } from "@metheus/brand-avatars/catalog";
import mcpCatalog from "../../../crates/daemon-core/src/mcp/mcpCatalog.json";
import { catalogs, placeholderPattern, translate } from "../src/lib/i18n/catalogs.ts";
import { languageNames, type Locale } from "../src/lib/i18n/locale.ts";
import { problemCatalogs, problemControls } from "../src/lib/problems.ts";

const identicalToEnglishCap = 0.1;

// Terms explicitly marked "Avoid" in the Metheus product glossary.
const forbiddenEnglishTerms = [
  /\bservice host\b/i,
  /\bdaemon instance root\b/i,
  /\binstance root\b/i,
  /\bdesktop daemon\b/i,
  /\bbundled daemon\b/i,
  /\bowned daemon\b/i,
  /\btool trace\b/i,
  /\btool status\b/i,
  /\bquestion card\b/i,
  /\bprogress bubble\b/i,
  /\bui language\b/i,
  /\bapp language\b/i,
  /\bdebug info\b/i,
  /\bsystem info\b/i,
  /\bcrash report\b/i,
];

// Terms kept in English ("Bot", "Agent Daemon") rather than translated in CJK catalogs.
const forbiddenCjkSubstitutes = [
  "代理守护进程",
  "代理守護進程",
  "守护进程",
  "守護進程",
  "机器人",
  "機器人",
  "デーモン",
  "ボット",
];

const missingCjkLatinSpace = /[\u4e00-\u9fff\u3040-\u309f\u30a0-\u30ff][A-Za-z0-9]|[A-Za-z0-9][\u4e00-\u9fff\u3040-\u309f\u30a0-\u30ff]/;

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

  test(`${name} in en avoids deprecated glossary terminology`, () => {
    const violations: string[] = [];
    for (const key of englishKeys) {
      const value = english[key];
      for (const pattern of forbiddenEnglishTerms) {
        if (pattern.test(value)) violations.push(`${key}: matched ${pattern} in ${JSON.stringify(value)}`);
      }
    }
    expect(violations).toEqual([]);
  });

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

    test(`${name} in ${locale} follows CJK style and terminology rules`, () => {
      const violations: string[] = [];
      for (const key of englishKeys) {
        const value = catalog[key];
        const withoutPlaceholders = value.replace(placeholderPattern, "");
        if (missingCjkLatinSpace.test(withoutPlaceholders)) {
          violations.push(`${key}: missing space between CJK and Latin/digits in ${JSON.stringify(value)}`);
        }
        if ((locale === "zh-Hans" || locale === "zh-Hant") && value.includes("您")) {
          violations.push(`${key}: address the user as 你 rather than 您 in ${JSON.stringify(value)}`);
        }
        if ((locale === "zh-Hant" || locale === "ja") && /[“”]/.test(value)) {
          violations.push(`${key}: use 「」 quotes instead of “” in ${JSON.stringify(value)}`);
        }
        for (const forbidden of forbiddenCjkSubstitutes) {
          if (value.includes(forbidden)) {
            violations.push(`${key}: keep Bot / Agent Daemon in English instead of ${forbidden}`);
          }
        }
      }
      expect(violations).toEqual([]);
    });
  }
}

checkTranslations("App text", catalogs, new Set(["native.notification.title", "native.menu.application"]));
checkTranslations("Problem messages", problemCatalogs);
checkTranslations("Problem controls", problemControls);

test("every Display Language distinguishes Library filters, time groups and processing states", () => {
  for (const catalog of Object.values(catalogs)) {
    const labels = ["all", "media", "files", "today", "week", "older", "indexing", "ready", "needs_ocr",
      "unsupported_pending", "disconnected", "failed", "loading", "error", "empty", "noResults", "upload", "remove", "removeItem",
      "confirm", "confirmDetail", "removed", "removeFailed", "open", "save", "saved", "unavailable", "page", "slide", "rows", "passage",
      "transcribe", "transcribeItem", "transcription.limits", "transcription.coverage", "transcription.first", "transcription.range",
      "transcription.whole", "transcription.selection", "transcription.invalid", "transcription.request", "transcription.missing",
      "transcription.active", "transcription.cancel", "transcription.cancelFailed", "transcription.cancelled", "transcription.interrupted",
      "transcription.unavailable", "transcription.statusError", "transcription.complete"] as const;
    const messages = labels.map(name => catalog[`library.${name}`]);
    expect(messages.every(message => message?.trim())).toBe(true);
    expect(new Set(messages).size).toBe(labels.length);
  }
});

test("each language distinguishes deletion failure, cleanup, completion and both retry actions", () => {
  for (const [locale, catalog] of Object.entries(catalogs)) {
    const labels = [catalog["conversation.nav.deleteFailed"], catalog["conversation.nav.cleaning"],
      catalog["conversation.nav.cleanupFailed"], catalog["conversation.nav.cleanupComplete"],
      catalog["conversation.nav.cleanupUnknown"], catalog["conversation.nav.checkCleanup"], catalog["conversation.nav.retryCleanup"]];
    expect(new Set(labels.filter(label => label?.trim())).size, locale).toBe(7);
    expect(labels.join(""), locale).not.toContain("{name}");
  }
});

test("each language names Motion, distinguishes all three levels and supplies search terms", () => {
  for (const [locale, catalog] of Object.entries(catalogs)) {
    expect(catalog["general.motion"]?.trim(), locale).toBeTruthy();
    const options = [catalog["general.motion.full"], catalog["general.motion.reduced"], catalog["general.motion.off"]];
    expect(new Set(options.filter(label => label?.trim())).size, locale).toBe(3);
    expect(catalog["settings.keywords.motion"]?.trim(), locale).toBeTruthy();
  }
});

test("every selectable avatar style, palette, part and variant has a localized label", () => {
  const choices = new Set<string>();
  for (const style of avatarStyles.values()) {
    if (!style.fixedColors) for (const palette of Object.keys(style.palettes)) choices.add(palette);
    for (const [part, spec] of Object.entries(style.variants)) {
      choices.add(part);
      for (const variant of spec.choices) choices.add(variant);
    }
  }
  for (const [locale, catalog] of Object.entries(catalogs)) {
    const messages = new Map<string, string>(Object.entries(catalog));
    for (const { id, name } of avatarStyles.values()) {
      const label = messages.get(`avatar.style.${id}`)?.trim();
      expect(label, `${locale}: ${id}`).toBeTruthy();
      if (locale === "en" || id === "metheus") expect(label).toBe(name);
    }
    for (const choice of choices) expect(messages.get(`avatar.choice.${choice}`)?.trim(), `${locale}: ${choice}`).toBeTruthy();
  }
});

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
