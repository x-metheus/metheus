import { expect, test } from "bun:test";
import { avatarEmotions, avatarStates, resolveIdentity } from "../src";
import { catalog } from "../src/catalog";
import { withOfflineHost } from "./offline";

for (const [style, axes, backing] of [
  ["voxel-art", ["hair", "outfit", "eyes"], "skin"],
  ["voxel-bot", ["head", "antenna", "panel", "body"], "screen"],
] as const) {
  test(`${style} keeps seeded choices, readable palettes and distinct blocks at desktop sizes`, async () => {
    const definition = catalog.get(style)!;
    expect(definition).toBeDefined();
    const seed = "orbit";
    const rolled = resolveIdentity(definition, { seed });
    expect(resolveIdentity(definition, { seed })).toEqual(rolled);
    expect(resolveIdentity(definition, { seed: "nova" }).variants).not.toEqual(rolled.variants);
    const palettes = Object.keys(definition.palettes);
    expect(palettes.length).toBeGreaterThanOrEqual(8);
    for (const palette of palettes) {
      const identity = resolveIdentity(definition, { palette, seed });
      expect(identity.palette).toBe(palette);
      for (const surface of style === "voxel-art" ? [backing, "white", "beard"] : [backing]) {
        expect(() => resolveIdentity(definition, { palette, colors: { ink: identity.colors[surface]! } })).toThrow(/contrast/i);
      }
    }
    let combinations: Record<string, string>[] = [{}];
    for (const axis of axes) {
      const { choices } = definition.variants[axis]!;
      expect(choices.length).toBeGreaterThanOrEqual(3);
      for (const value of choices) {
        expect(resolveIdentity(definition, { seed, variants: { [axis]: value } }).variants)
          .toEqual({ ...rolled.variants, [axis]: value });
      }
      combinations = combinations.flatMap(set => choices.map(value => ({ ...set, [axis]: value })));
    }
    const identities = combinations.map(variants => resolveIdentity(definition, { variants }));
    await withOfflineHost(async page => {
      const counts = await page.evaluate(async ({ definition, identities }) => {
        const canvas = document.createElement("canvas");
        const ctx = canvas.getContext("2d")!;
        const counts = [];
        for (const size of [16, 96]) {
          canvas.width = canvas.height = size;
          const images = new Set<string>();
          for (const identity of identities) {
            window.show(size, undefined, undefined, undefined, { definition, identity });
            const image = new Image();
            image.src = `data:image/svg+xml,${encodeURIComponent(document.querySelector("svg")!.outerHTML)}`;
            await image.decode();
            ctx.clearRect(0, 0, size, size);
            ctx.drawImage(image, 0, 0);
            images.add(canvas.toDataURL());
          }
          counts.push(images.size);
        }
        return counts;
      }, { definition, identities });
      expect(counts).toEqual([identities.length, identities.length]);
    });
  });

  test(`${style} keeps its face legible in still poses and articulates replies within the face`, async () => {
    const definition = catalog.get(style)!;
    const options = { definition, identity: resolveIdentity(definition, { variants: style === "voxel-bot" ? { panel: "visor" } : {} }) };
    await withOfflineHost(async page => {
      await page.emulateMedia({ reducedMotion: "reduce" });
      const stills = await page.evaluate(({ options, states, emotions, palettes }) => {
        const poses = new Set<string>(), expressions = new Set<string>();
        let smallestEye = Infinity, lid = Infinity;
        const openness = new Map<string, number>();
        for (const size of [16, 24, 32, 48, 96]) {
          for (const [index, pose] of states.entries()) {
            window.show(size, { pose }, undefined, undefined, { ...options, identity: palettes[index % palettes.length]! });
            const svg = document.querySelector("svg")!;
            const eyes = svg.querySelectorAll('[data-part$="-eye"]');
            for (const eye of eyes) {
              const box = eye.getBoundingClientRect();
              smallestEye = Math.min(smallestEye, box.width);
              if (pose === "sleeping") lid = Math.min(lid, box.height);
              if (size === 96) openness.set(pose, box.height / box.width);
            }
            poses.add([...svg.children].map(g => g.getAttribute("transform")).join("/"));
          }
        }
        for (const emotion of emotions) {
          window.show(96, { pose: "working", emotion }, undefined, undefined, options);
          expressions.add(document.querySelector('[data-part="mouth"]')!.outerHTML);
        }
        window.hide();
        return { poses: poses.size, expressions: expressions.size, smallestEye, lid, unmounted: !document.querySelector("svg"),
          attention: openness.get("attention")!, waiting: openness.get("waiting")! };
      }, { options, states: [...avatarStates], emotions: [...avatarEmotions],
        palettes: Object.keys(definition.palettes).map(palette => resolveIdentity(definition, { palette })) });
      expect(stills.poses).toBe(avatarStates.length);
      expect(stills.expressions).toBe(avatarEmotions.length);
      expect(stills.smallestEye).toBeGreaterThan(1);
      expect(stills.lid).toBeGreaterThan(0.45);
      expect(stills.attention).toBeGreaterThan(stills.waiting * 1.5);
      expect(stills.unmounted).toBe(true);
      await page.emulateMedia({ reducedMotion: "no-preference" });
      const speech = await page.evaluate(options => {
        const clock = new window.AvatarClock([{ at: 0, frame: { pose: "replying" } }], 3000);
        return [16, 96].map(size => {
          window.show(size, undefined, undefined, undefined, { ...options, clock, behaviorSeed: "preview" });
          const part = (name: string) => document.querySelector<SVGGElement>(`[data-part="${name}"]`)!;
          const gaze = [], jaw = [];
          let margin = Infinity;
          for (let t = 0; t < 3000; t += 20) {
            clock.seek(t);
            const local = part("head").getCTM()!.inverse();
            const mouth = part("mouth");
            const movement = local.multiply(mouth.getCTM()!);
            const box = mouth.getBBox();
            // Lower edge of the chin or the inset visor, in the head's coordinates.
            const bottom = options.identity.style === "voxel-art" ? 87 : 75;
            margin = Math.min(margin, bottom - (movement.f + movement.d * (box.y + box.height)));
            gaze.push(local.multiply(part("left-eye").getCTM()!).e);
            jaw.push(movement.a);
          }
          return { margin, glance: Math.max(...gaze) - Math.min(...gaze), speech: Math.max(...jaw) - Math.min(...jaw) };
        });
      }, options);
      for (const sample of speech) {
        expect(sample.margin).toBeGreaterThan(0);
        expect(sample.glance).toBeGreaterThan(0.5);
        expect(sample.speech).toBeGreaterThan(0.3);
      }
    });
  });
}
