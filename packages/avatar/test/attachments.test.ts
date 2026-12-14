import { expect, test } from "bun:test";
import { avatarStates, loadDefinition, resolveIdentity } from "../src";
import { catalog } from "../src/catalog";
import { withOfflineHost } from "./offline";

test("Sprouts keeps the same legible face across palettes, sizes and reduced-motion poses", async () => {
  const definition = catalog.get("sprouts")!;
  expect(definition).toBeDefined();
  expect(Object.keys(definition.palettes).length).toBeGreaterThanOrEqual(8);
  expect(Object.keys(definition.variants).length).toBeGreaterThanOrEqual(3);
  for (const axis of Object.values(definition.variants)) expect(axis.choices.length).toBeGreaterThanOrEqual(3);
  const appearances = Object.keys(definition.palettes).map(palette => resolveIdentity(definition, { palette }));
  await withOfflineHost(async page => {
    await page.emulateMedia({ reducedMotion: "reduce" });
    const results = await page.evaluate(({ definition, appearances, states }) => {
      let inside = true, minimumEye = Infinity;
      const poses = new Set<string>();
      for (const size of [16, 24, 32, 48, 96]) {
        for (const [i, pose] of states.entries()) {
          const identity = appearances[i % appearances.length];
          window.show(size, { pose }, undefined, undefined, { definition, identity });
          const svg = document.querySelector("svg")!;
          const bounds = svg.getBoundingClientRect();
          const eye = svg.querySelector('[data-part="left-eye"]')!.getBoundingClientRect();
          minimumEye = Math.min(minimumEye, eye.width);
          for (const part of svg.querySelectorAll("g")) {
            const box = part.getBoundingClientRect();
            inside &&= box.left >= bounds.left && box.right <= bounds.right && box.top >= bounds.top && box.bottom <= bounds.bottom;
          }
          poses.add([...svg.querySelectorAll("g")].map(part => part.getAttribute("transform")).join("/"));
        }
      }
      return { inside, minimumEye, poses: poses.size };
    }, { definition, appearances, states: [...avatarStates] });
    expect(results.inside).toBe(true);
    expect(results.minimumEye).toBeGreaterThan(1);
    expect(results.poses).toBe(avatarStates.length);
  });
});

test("a child stays at its transformed anchor while following half of its parent's rotation", async () => {
  const paths = [{ fill: "ink", d: "M0 0h10v10H0Z" }];
  const definition = loadDefinition({
    version: 1, id: "fixture", name: "Fixture", canvas: 100,
    palettes: { day: { ink: "#223344" } }, defaultPalette: "day",
    motion: { states: { idle: { lean: 60 } } },
    parts: [
      { id: "tip", pivot: [2, 3], paths, parent: { part: "arm", anchor: "end", follow: 0.5 } },
      { id: "arm", pivot: [10, 10], anchors: { end: [20, 10] }, paths,
        initial: { x: 20, y: 30, rotation: 30, scaleX: 2 }, motion: { role: "body" } },
    ],
  });
  await withOfflineHost(async page => {
    const positions = await page.evaluate(options => {
      return [undefined, { pose: "idle" } as const, undefined].map(frame => {
        window.show(100, frame, undefined, undefined, { ...options, mode: "static" });
        const tip = document.querySelector<SVGGElement>('[data-part="tip"]')!.getCTM()!;
        const { x, y } = new DOMPoint(2, 3).matrixTransform(tip);
        return { x, y, degrees: Math.atan2(tip.b, tip.a) * 180 / Math.PI };
      });
    }, { definition, identity: resolveIdentity(definition) });
    expect(positions[0].x).toBeCloseTo(47.32);
    expect(positions[0].y).toBeCloseTo(50);
    expect(positions[0].degrees).toBeCloseTo(15);
    expect(positions[1].x).toBeCloseTo(30);
    expect(positions[1].y).toBeCloseTo(60);
    expect(positions[1].degrees).toBeCloseTo(45);
    expect(positions[2]).toEqual(positions[0]);
  });
});
