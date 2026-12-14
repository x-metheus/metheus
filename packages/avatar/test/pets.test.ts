import { expect, test } from "bun:test";
import { avatarStates, resolveIdentity, type AvatarFrame } from "../src";
import { withOfflineHost } from "./offline";
import { catalog } from "../src/catalog";

for (const style of ["cats", "dogs"]) {
  test(`${style} keeps a seeded coat and eyes when choosing a different tail`, () => {
    const definition = catalog.get(style)!;
    expect(definition).toBeDefined();
    const seed = "Mia";
    const pet = resolveIdentity(definition, { seed });
    expect(resolveIdentity(definition, { seed })).toEqual(pet);
    const palettes = Object.keys(definition.palettes);
    expect(palettes.length).toBeGreaterThanOrEqual(8);
    const { ears, eyes, pattern, tail } = definition.variants;
    for (const axis of [ears, eyes, pattern, tail]) expect(axis!.choices.length).toBeGreaterThanOrEqual(3);
    for (const choice of tail!.choices) {
      expect(resolveIdentity(definition, { seed, variants: { tail: choice } })).toEqual({
        ...pet, variants: { ...pet.variants, tail: choice },
      });
    }
    for (const palette of palettes) {
      const { colors } = resolveIdentity(definition, { palette });
      for (const ink of [colors.white!, colors.muzzle!]) {
        expect(() => resolveIdentity(definition, { palette, colors: { ink } })).toThrow(/contrast/);
      }
      if (style === "cats") {
        expect(() => resolveIdentity(definition, { palette, colors: { nose: colors.muzzle! } })).toThrow(/contrast/);
      }
      for (const ear of ears!.choices) for (const eye of eyes!.choices) {
        for (const marking of pattern!.choices) for (const shape of tail!.choices) {
          const variants = { ears: ear, eyes: eye, pattern: marking, tail: shape };
          expect(resolveIdentity(definition, { seed, palette, variants })).toMatchObject({ palette, variants });
        }
      }
    }
  });

  test(`${style} keeps the face legible on a fixed canvas in every reduced-motion state`, async () => {
    const definition = catalog.get(style)!;
    const identities = Object.keys(definition.palettes).map((palette, i) => resolveIdentity(definition, {
      palette, variants: Object.fromEntries(Object.entries(definition.variants).map(([axis, { choices }]) =>
        [axis, choices[i % choices.length]!])),
    }));
    await withOfflineHost(async page => {
      await page.emulateMedia({ reducedMotion: "reduce" });
      const results = await page.evaluate(({ definition, identities, states }) => {
        return [16, 24, 32, 48, 96].map(size => {
          let inside = true, eyeWidth = Infinity, mouthWidth = Infinity;
          const still = (frame: AvatarFrame) => {
            window.show(size, frame, undefined, undefined, { definition, identity: identities[0]! });
            return document.querySelector("svg")!.innerHTML;
          };
          const poses = new Set(states.map(pose => still({ pose })));
          const happy = still({ pose: "working", emotion: "happy" });
          const concerned = still({ pose: "working", emotion: "concerned" });
          for (const identity of identities) for (const pose of states) {
            window.show(size, { pose }, undefined, undefined, { definition, identity });
            const svg = document.querySelector("svg")!;
            const bounds = svg.getBoundingClientRect();
            inside &&= bounds.width === size && bounds.height === size;
            for (const part of svg.querySelectorAll("g")) {
              const box = part.getBoundingClientRect();
              inside &&= box.left >= bounds.left && box.right <= bounds.right && box.top >= bounds.top && box.bottom <= bounds.bottom;
              if (part.dataset.part === "pupils") eyeWidth = Math.min(eyeWidth, box.width);
              if (part.dataset.part === "mouth") mouthWidth = Math.min(mouthWidth, box.width);
            }
          }
          return { inside, poses: poses.size, expressive: happy !== concerned, eyeWidth, mouthWidth };
        });
      }, { definition, identities, states: [...avatarStates] });
      for (const result of results) {
        expect(result.inside).toBe(true);
        expect(result.poses).toBe(14);
        expect(result.expressive).toBe(true);
        expect(result.eyeWidth).toBeGreaterThan(3);
        expect(result.mouthWidth).toBeGreaterThan(1);
      }
    });
  });

  test(`${style} looks around and speaks independently while breathing`, async () => {
    const definition = catalog.get(style)!;
    await withOfflineHost(async page => {
      const result = await page.evaluate(options => {
        const clock = new window.AvatarClock([{ at: 0, frame: { pose: "replying" } }], 4000);
        window.show(120, undefined, undefined, undefined, { ...options, clock, behaviorSeed: "preview" });
        const part = (id: string) => document.querySelector<SVGGElement>(`[data-part="${id}"]`)!;
        const matrix = (id: string) => part(id).getCTM()!;
        const local = (id: string) => matrix("head").inverse().multiply(matrix(id));
        const range = (samples: number[]) => Math.max(...samples) - Math.min(...samples);
        const gaze = [], jaw = [], breathing = [], tilt = [];
        let overflow = -Infinity;
        for (let t = 0; t < 4000; t += 20) {
          clock.seek(t);
          const eyes = local("eyes"), pupils = local("pupils");
          gaze.push(pupils.e - eyes.e);
          jaw.push(local("mouth").a);
          breathing.push(matrix("chest").d);
          tilt.push(matrix("chest").inverse().multiply(matrix("head")).b);
          const lid = part("eyes").getBBox().height * eyes.d / 2;
          const pupil = part("pupils").getBBox().height * pupils.d / 2;
          overflow = Math.max(overflow, Math.abs(pupils.f - eyes.f) + pupil - lid);
        }
        window.hide();
        return { gaze: range(gaze), jaw: range(jaw), breathing: range(breathing), tilt: range(tilt), overflow,
          unmounted: !document.querySelector("svg") };
      }, { definition, identity: resolveIdentity(definition) });
      expect(result.gaze).toBeGreaterThan(1);
      expect(result.jaw).toBeGreaterThan(0.25);
      expect(result.breathing).toBeGreaterThan(0.01);
      expect(result.tilt).toBeGreaterThan(0.01);
      expect(result.overflow).toBeLessThan(0.01);
      expect(result.unmounted).toBe(true);
    });
  });
}
