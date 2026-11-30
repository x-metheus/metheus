import { expect, test } from "bun:test";
import { resolveSettingsRoute } from "../src/components/settings/Settings.tsx";

test.each([
  ["#/settings", "Settings"],
  ["#/settings/general", "General"],
  ["#/settings/providers", "Providers"],
  ["#/settings/bot", "Bot"],
  ["#/settings/connect-apps", "Connect Apps"],
])("resolves %s to %s", (href, title) => {
  expect(resolveSettingsRoute(href)).toMatchObject({ href, page: { title } });
});

test("a direct Permissions link resolves with links to both parent pages", () => {
  expect(resolveSettingsRoute("#/settings/bot/permissions")).toMatchObject({
    href: "#/settings/bot/permissions",
    page: { title: "Permissions" },
    parents: [
      { href: "#/settings", title: "Settings" },
      { href: "#/settings/bot", title: "Bot" },
    ],
  });
});

test("unknown settings paths open the closest known page", () => {
  expect(resolveSettingsRoute("#/settings/unknown")?.href).toBe("#/settings");
  expect(resolveSettingsRoute("#/settings/bot/unknown")?.href).toBe("#/settings/bot");
  expect(resolveSettingsRoute("#/settings/bot/permissions/")?.href).toBe("#/settings/bot/permissions");
});

test("other locations leave the Conversation visible", () => {
  expect(resolveSettingsRoute("")).toBeNull();
  expect(resolveSettingsRoute("#/settings-other")).toBeNull();
});
