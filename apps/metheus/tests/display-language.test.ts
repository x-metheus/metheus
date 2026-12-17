import { expect, test } from "bun:test";
import { libraryDay, libraryTimestamp } from "../src/lib/botLibrary.ts";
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

test("Library dates use the Daemon calendar across midnight and a short daylight-saving week", () => {
  const now = "2026-03-15T00:02:00-04:00";
  expect(libraryDay(now, "2026-03-15T00:01:00-04:00")).toBe("today");
  expect(libraryDay(now, "2026-03-14T23:59:00-04:00")).toBe("week");
  expect(libraryDay(now, "2026-03-08T00:00:00-05:00")).toBe("week");
  expect(libraryDay(now, "2026-03-07T23:59:00-05:00")).toBe("older");
  const date = "2026-03-07T23:59:00-05:00";
  expect(libraryTimestamp("en", date)).toContain("Mar 7");
  expect(libraryTimestamp("ja", date)).toContain("3月7日");
});

test.each([{ tags: [] }, { tags: ["fr-FR", "de-DE"] }])("System falls back to English for $tags", ({ tags }) => {
  expect(resolveSystemLanguage(tags)).toEqual({ locale: "en", isFallback: true });
});
