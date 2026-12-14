import { expect, test } from "bun:test";
import { loadDefinition, resolveIdentity } from "../src";
import source from "../src/styles/pixelbot.json";
import { pixelbot } from "../src/styles/pixelbot";

test("Pixelbot reproduces a seed, defaults to the reference and accepts a saved selection", () => {
  expect(resolveIdentity(pixelbot)).toMatchObject({
    seed: "", palette: "mint", variants: { eyes: "spark", mouth: "smile", cheeks: "clear" },
  });
  const generated = resolveIdentity(pixelbot, { seed: "orbit" });
  expect(generated).toEqual({
    style: "pixelbot", seed: "orbit", personality: "calm", palette: "peach",
    colors: { panel: "#422432", light: "#ffcf98", rim: "#874653", accent: "#ff9496" },
    variants: { eyes: "spark", mouth: "smile", cheeks: "bars" },
  });
  const chosen = resolveIdentity(pixelbot, { seed: "orbit", palette: "mint", variants: { eyes: "arch" } });
  expect(chosen).toEqual({ ...generated, palette: "mint", colors: source.palettes.mint,
    variants: { ...generated.variants, eyes: "arch" } });
  expect(resolveIdentity(pixelbot, JSON.parse(JSON.stringify(chosen)))).toEqual(chosen);
});

test("a style can suggest a personality without changing the seeded artwork or a saved choice", () => {
  const style = loadDefinition({ ...source, defaultPersonality: "curious" });
  const original = resolveIdentity(pixelbot, { seed: "orbit" });
  expect(resolveIdentity(style, { seed: "orbit" })).toEqual({ ...original, personality: "curious" });
  expect(resolveIdentity(style, original)).toEqual(original);
  expect(() => loadDefinition({ ...source, defaultPersonality: "invalid" })).toThrow(/defaultPersonality/);
  expect(() => resolveIdentity(style, JSON.parse('{"personality":"invalid"}'))).toThrow(/personality/);
});

test("designed palettes and saved colors keep facial features legible against the panel", () => {
  expect(Object.keys(pixelbot.palettes).length).toBeGreaterThanOrEqual(8);
  for (const [palette, colors] of Object.entries(pixelbot.palettes)) {
    expect(resolveIdentity(pixelbot, { palette }).colors).toEqual(colors);
  }
  const lowContrast = { ...source.palettes.mint, light: "#1c333c" };
  expect(() => loadDefinition({ ...source, palettes: { mint: lowContrast } })).toThrow(/mint.*contrast.*light.*panel/i);
  expect(() => resolveIdentity(pixelbot, { colors: lowContrast })).toThrow(/contrast.*light.*panel/i);
  expect(() => resolveIdentity(pixelbot, { colors: { light: "red" } })).toThrow(/light/);
  expect(resolveIdentity(pixelbot, { colors: { light: "#ffffff" } }).colors.light).toBe("#ffffff");
});

test("fixed colors survive saved identities without permitting a recolor", () => {
  const fixed = loadDefinition({ ...source, fixedColors: true, palettes: { mint: source.palettes.mint } });
  const saved = resolveIdentity(fixed, { seed: "orbit" });
  expect(resolveIdentity(fixed, { ...saved, colors: { ...saved.colors, light: "#86EFAC" } })).toEqual(saved);
  expect(() => resolveIdentity(fixed, { colors: { light: "#ffffff" } })).toThrow(/light.*fixed/);
});

test("adding a cheek choice leaves eyes, mouth and palette alone and conflicts respect explicit locks", () => {
  const expanded = structuredClone(source);
  expanded.variants.cheeks.choices.push("freckles");
  const seed = "orbit";
  const before = resolveIdentity(pixelbot, { seed });
  const after = resolveIdentity(loadDefinition(expanded), { seed });
  expect(after).toMatchObject({ palette: before.palette, colors: before.colors,
    variants: { eyes: before.variants.eyes, mouth: before.variants.mouth } });
  expect(after.variants.cheeks).not.toBe(before.variants.cheeks);
  const locked = resolveIdentity(pixelbot, { seed, variants: { mouth: "grin" } });
  expect(locked.variants.mouth).toBe("grin");
  expect(locked.variants.cheeks).not.toBe("bars");
  expect(() => resolveIdentity(pixelbot, { variants: { mouth: "grin", cheeks: "bars" } })).toThrow(/grin.*bars/i);
  expect(() => resolveIdentity(pixelbot, { variants: { eyes: "missing" } })).toThrow(/eyes.*missing/);
  expect(() => resolveIdentity(pixelbot, { palette: "invalid" })).toThrow(/palette.*invalid/);
});
