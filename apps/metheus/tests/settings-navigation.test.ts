import { expect, test } from "bun:test";
import { resolveSettingsSection, searchSettingsItems } from "../src/components/settings/Settings.tsx";

test.each([
  ["#/settings", "General"],
  ["#/settings/general", "General"],
  ["#/settings/providers", "Providers"],
  ["#/settings/bot", "Bot permissions"],
  ["#/settings/bot/permissions/", "Bot permissions"],
  ["#/settings/connect-apps", "Connect Apps"],
  ["#/settings/credential-vault", "Credential Vault"],
  ["#/settings/unknown", "General"],
])("opens %s in the %s section", (hash, title) => {
  expect(resolveSettingsSection(hash)?.title).toBe(title);
});

test("other locations leave Settings closed", () => {
  expect(resolveSettingsSection("")).toBeNull();
  expect(resolveSettingsSection("#/settings-other")).toBeNull();
});

test.each([
  ["  ", []],
  ["proVIDers", ["settings-providers"]],
  ["theme", ["appearance-label"]],
  ["store   MCP", ["settings-connect-apps"]],
  ["rotate login", ["settings-credential-vault"]],
  ["always ask", ["rules-always-ask"]],
  ["approval rules", ["rules-always-ask", "rules-allow"]],
  ["model MCP", []],
])("matches specific settings for %j", (query, ids) => {
  expect(searchSettingsItems(query).map(({ item }) => item.id)).toEqual(ids);
});

test("a search result includes the item title and its destination section", () => {
  expect(searchSettingsItems("appearance")).toMatchObject([
    { item: { title: "Appearance", id: "appearance-label" }, section: { id: "general", title: "General" } },
  ]);
});
