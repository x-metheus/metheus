import { expect, test } from "bun:test";
import { avatarEmotions, avatarStates, resolveIdentity, workSequence } from "../src";
import { attachmentSequence, withOfflineHost } from "./offline";
import { catalog } from "../src/catalog";

const styles = ["clay", "critters", "thumbs"];

for (const style of styles) {
  test(`${style} supports reproducible combinations and rejects hidden facial features`, () => {
    const definition = catalog.get(style)!;
    expect(definition).toBeDefined();
    const seeded = resolveIdentity(definition, { seed: "Mia" });
    expect(resolveIdentity(definition, { seed: "Mia" })).toEqual(seeded);
    expect(resolveIdentity(definition, { seed: "River" }).variants).not.toEqual(seeded.variants);
    expect(Object.keys(definition.palettes).length).toBeGreaterThanOrEqual(8);
    for (const [palette, colors] of Object.entries(definition.palettes)) {
      expect(resolveIdentity(definition, { seed: "Mia", palette }).colors).toEqual(colors);
      expect(() => resolveIdentity(definition, { palette, colors: { ink: colors.body! } })).toThrow(/contrast/i);
    }
    expect(Object.keys(definition.variants).length).toBeGreaterThanOrEqual(3);
    for (const [axis, { choices }] of Object.entries(definition.variants)) {
      expect(choices.length).toBeGreaterThanOrEqual(3);
      for (const choice of choices) {
        expect(resolveIdentity(definition, { seed: "Mia", variants: { [axis]: choice } }).variants)
          .toEqual({ ...seeded.variants, [axis]: choice });
      }
    }
  });

  test(`${style} keeps the face legible on every silhouette in reduced motion`, async () => {
    const definition = catalog.get(style)!;
    let combinations: Record<string, string>[] = [{}];
    for (const [axis, { choices }] of Object.entries(definition.variants)) {
      combinations = combinations.flatMap(set => choices.map(value => ({ ...set, [axis]: value })));
    }
    const identities = combinations.map(variants => resolveIdentity(definition, { variants }));
    await withOfflineHost(async page => {
      await page.emulateMedia({ reducedMotion: "reduce" });
      const result = await page.evaluate(({ definition, identities, states, emotions }) => {
        const failures = new Set<string>();
        const outlines = new Map<string, DOMPoint[]>();
        function points(path: SVGPathElement) {
          const d = path.getAttribute("d")!;
          if (!outlines.has(d)) {
            const step = path.getTotalLength() / 16;
            outlines.set(d, Array.from({ length: 16 }, (_, i) => path.getPointAtLength(i * step)));
          }
          return outlines.get(d)!;
        }
        const part = (name: string) => document.querySelector<SVGGElement>(`[data-part="${name}"]`)!;
        for (const identity of identities) {
          for (const size of [16, 96]) {
            for (const pose of states) {
              window.show(size, { pose }, undefined, undefined, { definition, identity });
              const body = part("body").querySelector("path")!;
              const inverse = body.getCTM()!.inverse();
              for (const id of ["left-eye", "right-eye", "mouth"]) {
                const feature = part(id);
                const relative = inverse.multiply(feature.getCTM()!);
                for (const path of feature.querySelectorAll("path")) {
                  if (points(path).some(point => !body.isPointInFill(point.matrixTransform(relative)))) {
                    failures.add(`${size} ${pose} ${id} outside ${Object.values(identity.variants)}`);
                  }
                }
              }
              if (pose === "attention" || pose === "waiting") {
                const eye = part("left-eye").getBoundingClientRect();
                if (eye.width < 1 || (pose === "attention" ? eye.height < eye.width : eye.height > eye.width * 0.85)) {
                  failures.add(`${size} ${pose} illegible eye ${Object.values(identity.variants)}`);
                }
              }
            }
          }
        }
        const expressions = emotions.map(emotion => {
          window.show(96, { pose: "idle", emotion }, undefined, undefined, { definition, identity: identities[0]! });
          return document.querySelector("svg")!.innerHTML;
        });
        window.hide();
        return { failures: [...failures], expressions: new Set(expressions).size, mounted: !!document.querySelector("svg") };
      }, { definition, identities, states: avatarStates, emotions: avatarEmotions });
      expect(result.failures).toEqual([]);
      expect(result.expressions).toBe(avatarEmotions.length);
      expect(result.mounted).toBe(false);
    });
  }, 15000);

  test(`${style} speaks independently and clears the canvas during completion`, async () => {
    const definition = catalog.get(style)!;
    const identities = [0, 1, 2].map(index => resolveIdentity(definition, {
      variants: Object.fromEntries(Object.entries(definition.variants).map(([name, axis]) => [name, axis.choices[index]!])),
    }));
    await withOfflineHost(async page => {
      const result = await page.evaluate(({ definition, identities, workSequence }) => {
        const clock = new window.AvatarClock(workSequence, 9000);
        let margin = Infinity;
        const ranges = [];
        for (const identity of identities) {
          window.show(96, undefined, undefined, undefined, { clock, definition, identity, behaviorSeed: "preview" });
          const svg = document.querySelector("svg")!;
          const bounds = svg.getBoundingClientRect();
          const matrix = (name: string) => svg.querySelector<SVGGElement>(`[data-part="${name}"]`)!.getCTM()!;
          const eyes = [], mouths = [], lifts = [];
          for (let t = 2150; t < 3200; t += 25) {
            clock.seek(t);
            const body = matrix("body");
            const inverse = body.inverse();
            eyes.push(inverse.multiply(matrix("left-eye")).e);
            mouths.push(inverse.multiply(matrix("mouth")).d);
            lifts.push(body.f);
          }
          const span = (values: number[]) => Math.max(...values) - Math.min(...values);
          ranges.push(span(eyes), span(mouths), span(lifts));
          for (let t = 7000; t < 7800; t += 10) {
            clock.seek(t);
            for (const node of svg.querySelectorAll("g")) {
              const box = node.getBoundingClientRect();
              margin = Math.min(margin, box.left - bounds.left, box.top - bounds.top, bounds.bottom - box.bottom, bounds.right - box.right);
            }
          }
        }
        return { margin, ranges };
      }, { definition, identities, workSequence });
      expect(Math.min(...result.ranges)).toBeGreaterThan(0.1);
      expect(result.margin).toBeGreaterThan(0);
    });
  });

  test(`${style} rebounds and stays joined through interrupted landings at 60 and 120 Hz`, async () => {
    const definition = catalog.get(style)!;
    const identity = resolveIdentity(definition);
    await withOfflineHost(async page => {
      const result = await page.evaluate(({ definition, identity, sequence }) => {
        const clock = new window.AvatarClock(sequence, 2700);
        window.show(100, undefined, undefined, undefined, { definition, identity, clock,
          behavior: { breathing: false, gaze: false, blink: false } });
        const svg = document.querySelector("svg")!;
        const group = (name: string) => svg.querySelector<SVGGElement>(`[data-part="${name}"]`)!;
        const body = group("body");
        const joints = {
          clay: [{ id: "pattern", x: 50, y: 74, rotation: -6 }],
          critters: [{ id: "left-ear", x: 37, y: 38, rotation: 0 }, { id: "right-ear", x: 63, y: 38, rotation: 0 }],
          thumbs: [{ id: "face", x: 46, y: 48, rotation: -18 }],
        }[definition.id]!;
        const distance = (a: DOMPoint, b: DOMPoint) => Math.hypot(a.x - b.x, a.y - b.y);
        let error = 0, jump = 0, lag = 0, residual = 0, margin = Infinity;
        const bounds = svg.getBoundingClientRect();
        const height = (ms: number) => {
          clock.seek(ms);
          const { c, d } = body.getCTM()!;
          return Math.hypot(c, d);
        };
        const rebound = [130, 290, 470, 590, 740].map(height);
        for (const hz of [60, 120]) {
          const last = new Map<string, DOMPoint>();
          for (let i = 0; i <= hz * 2.5; i++) {
            const ms = i * 1000 / hz;
            clock.seek(ms);
            const matrix = body.getCTM()!;
            if (definition.id === "thumbs") {
              const base = new DOMPoint(46, 85).matrixTransform(matrix);
              error = Math.max(error, Math.abs(base.x - 46));
            }
            for (const joint of joints) {
              const child = group(joint.id).getCTM()!;
              const point = new DOMPoint().matrixTransform(child);
              error = Math.max(error, distance(point, new DOMPoint(joint.x, joint.y).matrixTransform(matrix)));
              if (last.has(joint.id)) jump = Math.max(jump, distance(point, last.get(joint.id)!));
              last.set(joint.id, point);
              const relative = matrix.inverse().multiply(child);
              const angle = Math.abs(Math.atan2(relative.b, relative.a) - joint.rotation * Math.PI / 180);
              lag = Math.max(lag, angle);
              if (ms >= 2400) residual = Math.max(residual, angle);
            }
            for (const node of svg.querySelectorAll("g")) {
              const box = node.getBoundingClientRect();
              margin = Math.min(margin, box.left - bounds.left, box.top - bounds.top, bounds.bottom - box.bottom, bounds.right - box.right);
            }
          }
        }
        window.hide();
        return { error, jump, lag, residual, margin, rebound };
      }, { definition, identity, sequence: attachmentSequence() });
      expect(result.error).toBeLessThan(0.001);
      expect(result.jump).toBeGreaterThan(0.1);
      expect(result.jump).toBeLessThan(6);
      expect(result.margin).toBeGreaterThan(0);
      expect(result.rebound[0]).toBeLessThan(0.93);
      expect(result.rebound[1]).toBeGreaterThan(1.04);
      expect(result.rebound[2]).toBeLessThan(0.96);
      expect(result.rebound[3]).toBeGreaterThan(1.01);
      expect(result.rebound[4]).toBeCloseTo(1);
      if (style === "clay") expect(result.lag).toBeLessThan(0.001);
      else expect(result.lag).toBeGreaterThan(0.05);
      expect(result.residual).toBeLessThan(0.01);
    });
  });
}
