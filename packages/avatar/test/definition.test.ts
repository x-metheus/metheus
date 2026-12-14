import { expect, test } from "bun:test";
import { createCatalog, loadDefinition } from "../src";
import { pixelbot } from "../src/styles/pixelbot";
import source from "../src/styles/pixelbot.json";

test("a registered Pixelbot has a stationary panel and independently addressable facial features", () => {
  const catalog = createCatalog(pixelbot);
  expect(catalog.get("pixelbot")).toMatchObject({
    name: "Pixelbot",
    canvas: 96,
    palettes: { mint: { panel: "#152f38", light: "#86efac" } },
    parts: [
      { id: "panel", fixed: true },
      { id: "left-eye" },
      { id: "right-eye" },
      { id: "mouth" },
      { id: "cheeks" },
    ],
  });
  expect(loadDefinition(source)).toEqual(pixelbot);
});

test("authoring diagnostics identify invalid fields, broken palette references and colliding IDs", () => {
  expect(() => loadDefinition({ ...source, version: 2 })).toThrow(/version/);
  expect(() => loadDefinition({ ...source, canvas: 0 })).toThrow(/canvas/);
  expect(() => loadDefinition({ ...source, parts: [...source.parts, source.parts[0]] })).toThrow(/duplicate.*panel/i);
  expect(() => loadDefinition({ ...source, defaultPalette: "missing" })).toThrow(/defaultPalette.*missing/);
  expect(() => loadDefinition({ ...source, palettes: { mint: { panel: "#152f38" } } })).toThrow(/left-eye.*mint.*light/);
  expect(() => createCatalog(pixelbot, pixelbot)).toThrow(/duplicate.*pixelbot/i);
});

test("attachments resolve independently of paint order and reject missing or circular connections", () => {
  const base = { ...source.parts[0], fixed: false, anchors: { rim: [48, 40] }, order: 1 };
  const leaf = { ...source.parts[1], parent: { part: "panel", anchor: "rim", follow: 0.6 }, order: -1 };
  const load = (parts: unknown[]) => loadDefinition({ ...source, parts });
  expect(load([base, leaf]).parts.map(part => part.id)).toEqual(["left-eye", "panel"]);
  expect(() => load([leaf])).toThrow(/left-eye.*parent.*panel/);
  expect(() => load([leaf, { ...base, anchors: {} }])).toThrow(/left-eye.*anchor.*rim/);
  expect(() => load([leaf, { ...base, parent: { part: "left-eye", anchor: "eye" } }])).toThrow(/cycle/i);
  expect(() => load([{ ...base, parent: leaf.parent }])).toThrow(/cycle/i);
  expect(() => load([base, { ...leaf, fixed: true }])).toThrow(/fixed.*left-eye/i);
  expect(() => load([base, { ...leaf, parent: { ...leaf.parent, follow: 2 } }])).toThrow(/follow/);
});

test("authors see conflicts in the default selection and broken variant references", () => {
  const invalid = structuredClone(source);
  invalid.variants.mouth.default = "grin";
  invalid.variants.cheeks.default = "bars";
  expect(() => loadDefinition(invalid)).toThrow(/incompatible defaults.*grin/i);
  invalid.variants.eyes.choices.pop();
  expect(() => loadDefinition(invalid)).toThrow(/left-eye.*unknown eyes arch/);
  const variants = { ...source.variants, palette: source.variants.eyes };
  expect(() => loadDefinition({ ...source, variants })).toThrow(/palette.*reserved/i);
});

test("split JSON and local SVG artwork assemble into the same definition as inline paths", () => {
  const { parts, ...manifest } = source;
  const [panel, ...face] = parts;
  const split = { ...manifest, parts: [{ ...panel, paths: [{ fill: "panel", svg: "panel.svg" }] }, ...face] };
  const svg = `<svg xmlns="http://www.w3.org/2000/svg"><path d="${panel!.paths[0]!.d}"/></svg>`;
  expect(loadDefinition(split, { "panel.svg": svg })).toEqual(pixelbot);
  expect(() => loadDefinition(split)).toThrow(/panel.svg/);
  expect(() => loadDefinition(split, { "panel.svg": "<svg><image href='remote'/></svg>" })).toThrow(/panel.svg/);
  expect(() => loadDefinition(split, { "panel.svg": "<svg><path d='M 0 H'/></svg>" })).toThrow(/panel/);
});
