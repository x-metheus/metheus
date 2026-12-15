import { expect, test } from "bun:test";
import { resolveSettingsSection, searchSettingsItems } from "../src/components/settings/Settings.tsx";

test.each([
  ["#/settings", "general"],
  ["#/settings/general", "general"],
  ["#/settings/providers", "providers"],
  ["#/settings/bot", "bot"],
  ["#/settings/bot/permissions/", "bot"],
  ["#/settings/connect-apps", "connect-apps"],
  ["#/settings/credential-vault", "credential-vault"],
  ["#/settings/about", "about"],
  ["#/settings/unknown", "general"],
] as const)("opens %s in the %s section", (hash, id) => {
  expect(resolveSettingsSection(hash)?.id).toBe(id);
});

test("other locations leave Settings closed", () => {
  expect(resolveSettingsSection("")).toBeNull();
  expect(resolveSettingsSection("#/settings-other")).toBeNull();
});

test.each([
  ["  ", []],
  ["proVIDers", ["settings-providers"]],
  ["theme", ["appearance-label"]],
  ["Connector", ["settings-connect-apps"]],
  ["store   MCP", ["settings-connect-apps"]],
  ["rotate login", ["settings-credential-vault"]],
  ["always ask", ["rules-always-ask"]],
  ["approval rules", ["rules-always-ask", "rules-allow"]],
  ["check for updates", ["about-app-updates", "automatic-update-checks"]],
  ["report a problem", ["about-diagnostics"]],
  ["model MCP", []],
])("matches specific settings for %j", (query, ids) => {
  expect(searchSettingsItems(query).map(({ item }) => item.id)).toEqual(ids);
});

test("a search result includes the item title and its destination section", () => {
  expect(searchSettingsItems("appearance")).toMatchObject([
    { item: { id: "appearance-label" }, section: { id: "general" }, itemTitle: "Appearance", sectionTitle: "General" },
  ]);
});

test.each([
  ["en", "avatar animations", "Motion"],
  ["zh-Hans", "减少动态效果", "动态效果"],
  ["zh-Hant", "減少動態效果", "動態效果"],
  ["ja", "視差効果を減らす", "モーション"],
] as const)("%s motion keywords find the General control", (locale, query, title) => {
  expect(searchSettingsItems(query, locale)).toMatchObject([
    { item: { id: "motion-label" }, section: { id: "general" }, itemTitle: title },
  ]);
});

test("Settings search accepts localized titles and keywords alongside English keywords", () => {
  expect(searchSettingsItems("模型供應商", "zh-Hant").map(({ item }) => item.id)).toEqual(["settings-providers"]);
  expect(searchSettingsItems("プロバイダー", "ja").map(({ item }) => item.id)).toEqual(["settings-providers"]);
  expect(searchSettingsItems("API key", "ja").map(({ item }) => item.id)).toEqual(["settings-providers"]);
  expect(searchSettingsItems("MCP 應用程式商店", "zh-Hant")).toMatchObject([
    { item: { id: "settings-connect-apps" }, itemTitle: "連接器", sectionTitle: "連接器" },
  ]);
  for (const query of ["外観", "テーマ", "theme", "theme テーマ"]) {
    expect(searchSettingsItems(query, "ja")).toMatchObject([
      { item: { id: "appearance-label" }, itemTitle: "外観", sectionTitle: "一般" },
    ]);
  }
  expect(searchSettingsItems("Appearance", "ja")).toEqual([]);
});
