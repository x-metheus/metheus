import { expect, test } from "bun:test";
import { resolveSystemLanguage } from "../src/lib/i18n/locale.ts";

test.each([
  { tags: ["zh-HK"], locale: "zh-Hant" },
  { tags: ["zh-MO"], locale: "zh-Hant" },
  { tags: ["zh-TW"], locale: "zh-Hant" },
  { tags: ["zh-Hant-CN"], locale: "zh-Hant" },
  { tags: ["yue-Hant-HK"], locale: "zh-Hant" },
  { tags: ["nan-Hant-TW", "ja-JP"], locale: "zh-Hant" },
  { tags: ["zh"], locale: "zh-Hans" },
  { tags: ["zh-SG"], locale: "zh-Hans" },
  { tags: ["wuu-Hans-CN"], locale: "zh-Hans" },
  { tags: ["zh-Hans-HK"], locale: "zh-Hans" },
  { tags: ["ja-JP"], locale: "ja" },
  { tags: ["fr-FR", "en-GB", "ja-JP"], locale: "en" },
  { tags: ["fr-FR", "zh-HK"], locale: "zh-Hant" },
  { tags: ["", "und", "ja-JP"], locale: "ja" },
])("System resolves $tags to $locale", ({ tags, locale }) => {
  expect(resolveSystemLanguage(tags)).toEqual({ locale, isFallback: false });
});

test.each([{ tags: [] }, { tags: ["fr-FR", "de-DE"] }])("System falls back to English for $tags", ({ tags }) => {
  expect(resolveSystemLanguage(tags)).toEqual({ locale: "en", isFallback: true });
});
