import { expect, test } from "bun:test";
import { resolveMotion, savedMotion } from "../src/lib/motion.ts";

test("desktop CSS and Motion transitions share durations, curves and spring parameters", async () => {
  const { motionTokens } = await import("../src/lib/motionTokens.ts");
  const css = await Bun.file(new URL("../src/index.css", import.meta.url)).text();
  for (const [name, seconds] of Object.entries(motionTokens.duration)) {
    expect(css).toContain(`--motion-${name}: ${seconds * 1000}ms;`);
  }
  for (const [name, curve] of Object.entries(motionTokens.ease)) {
    expect(css).toContain(`--motion-${name}: cubic-bezier(${curve.join(", ")});`);
  }
  for (const [name, value] of Object.entries(motionTokens.spring)) {
    if (name !== "type") expect(css).toContain(`--motion-spring-${name}: ${value};`);
  }
});

test("only a missing Motion choice inherits disabled Bot avatars as Reduced", () => {
  expect(savedMotion(null, "false")).toBe("reduced");
  expect(savedMotion(null, "true")).toBe("full");
  expect(savedMotion(null, null)).toBe("full");
  expect(savedMotion("invalid", "false")).toBe("full");
  for (const level of ["full", "reduced", "off"] as const) {
    expect(savedMotion(level, "false")).toBe(level);
  }
});

test.each([
  ["full", "full", "reduced"],
  ["reduced", "reduced", "reduced"],
  ["off", "off", "off"],
] as const)("Motion %s respects the stricter of the setting and OS", (setting, normal, reduced) => {
  expect(resolveMotion(setting, false)).toBe(normal);
  expect(resolveMotion(setting, true)).toBe(reduced);
});
