import { expect, test } from "bun:test";
import { avatarEmotions, avatarStates, resolveIdentity, workSequence, type AvatarDefinition } from "../src";
import { catalog } from "../src/catalog";
import { withOfflineHost } from "./offline";

const styles = ["gaze", "gaze-3d", "initial-face"];

for (const style of styles) {
  test(`${style} keeps readable colors and locked features through rerolls`, () => {
    const definition = catalog.get(style);
    expect(definition).toBeDefined();
    const face = definition!;
    const reference = style === "initial-face"
      ? { face: "#e2f299", ink: "#28321b" }
      : { face: "#9bd78d", ink: "#0f172a" };
    expect(resolveIdentity(face).colors).toMatchObject(reference);
    const generated = resolveIdentity(face, { seed: "orbit" });
    expect(resolveIdentity(face, { seed: "orbit" })).toEqual(generated);
    expect(resolveIdentity(face, { seed: "dawn" }).variants).not.toEqual(generated.variants);
    expect(Object.keys(face.palettes).length).toBeGreaterThanOrEqual(8);
    for (const [palette, colors] of Object.entries(face.palettes)) {
      expect(resolveIdentity(face, { seed: "orbit", palette }).colors).toEqual(colors);
      expect(() => resolveIdentity(face, { palette, colors: { ink: colors.face! } })).toThrow(/contrast/i);
    }
    expect(Object.keys(face.variants).length).toBeGreaterThanOrEqual(3);
    for (const [axis, { choices }] of Object.entries(face.variants)) {
      expect(choices.length).toBeGreaterThanOrEqual(3);
      for (const value of choices) {
        expect(resolveIdentity(face, { seed: "orbit", variants: { [axis]: value } }).variants)
          .toEqual({ ...generated.variants, [axis]: value });
      }
    }
  });
}

function combinations(definition: AvatarDefinition) {
  let variants: Record<string, string>[] = [{}];
  for (const [axis, { choices }] of Object.entries(definition.variants)) {
    variants = variants.flatMap(set => choices.map(value => ({ ...set, [axis]: value })));
  }
  return variants.map(set => resolveIdentity(definition, { variants: set }));
}

test("compact and full features stay inside the face in every combination and sustained pose", async () => {
  await withOfflineHost(async page => {
    await page.emulateMedia({ reducedMotion: "reduce" });
    for (const style of styles) {
      const definition = catalog.get(style)!;
      const escaped = await page.evaluate(({ definition, identities, states }) => {
        const failures = new Set<string>();
        // Cache local outlines between poses. The mouth contour can change during playback.
        const outlines = new Map<string, DOMPoint[]>();
        function outline(path: SVGPathElement) {
          const d = path.getAttribute("d")!;
          let points = outlines.get(d);
          if (!points) {
            const step = path.getTotalLength() / 24;
            points = Array.from({ length: 24 }, (_, i) => path.getPointAtLength(i * step));
            outlines.set(d, points);
          }
          return points;
        }
        for (const identity of identities) {
          for (const size of [16, 96]) {
            for (const pose of states) {
              window.show(size, { pose }, undefined, undefined, { definition, identity });
              const svg = document.querySelector("svg")!;
              const face = svg.querySelector<SVGPathElement>('[data-part="panel"] path, [data-part="orb"] path:last-child')!;
              const inverse = face.getCTM()!.inverse();
              const lip = svg.querySelector<SVGPathElement>('[data-part="mouth"] path:last-child')!;
              const lips = inverse.multiply(lip.getCTM()!);
              const top = Math.min(...outline(lip).map(point => point.matrixTransform(lips).y));
              for (const path of svg.querySelectorAll<SVGPathElement>('[data-part$="-eye"] path, [data-part="mouth"] path')) {
                const relative = inverse.multiply(path.getCTM()!);
                const points = outline(path).map(point => point.matrixTransform(relative));
                if (path.parentElement!.dataset.part?.endsWith("-eye") && points.some(point => point.y >= top)) {
                  failures.add(`${definition.id} ${size} ${pose} ${identity.variants.eyes} reaches mouth`);
                }
                if (points.some(point => !face.isPointInFill(point))) {
                  failures.add(`${definition.id} ${size} ${pose} ${path.parentElement!.dataset.part}`);
                }
              }
            }
          }
        }
        window.hide();
        return [...failures];
      }, { definition, identities: combinations(definition), states: [...avatarStates] });
      expect(escaped).toEqual([]);
    }
  });
}, 15000);

test("emotion, speech and a mid-hop interruption leave the canvas and Initial Face backing in place", async () => {
  await withOfflineHost(async page => {
    for (const style of styles) {
      const definition = catalog.get(style)!;
      const result = await page.evaluate(({ definition, identity, sequence, emotions }) => {
        const options = { definition, identity, behaviorSeed: "preview" };
        const expressions = emotions.map(emotion => {
          window.show(96, { pose: "idle", emotion }, undefined, undefined, { ...options, mode: "static" });
          return document.querySelector("svg")!.innerHTML;
        });
        // The eyes follow the orb's tilt when looking away.
        window.show(96, { pose: "waiting" }, undefined, undefined, { ...options, mode: "static" });
        const tilted = document.querySelector('[data-part="right-eye"]')!.getBoundingClientRect().top -
          document.querySelector('[data-part="left-eye"]')!.getBoundingClientRect().top;
        // Hold a reply across multiple seeded gaze changes before replaying the work sequence.
        let clock = new window.AvatarClock([{ at: 0, frame: { pose: "replying" } }], 2000);
        window.show(96, undefined, undefined, undefined, { ...options, clock });
        const svg = document.querySelector("svg")!;
        const part = (id: string) => svg.querySelector<SVGGElement>(`[data-part="${id}"]`)!;
        const bounds = svg.getBoundingClientRect();
        const surface = part(definition.id === "initial-face" ? "panel" : "orb");
        const shapes = new Set<string>();
        let clipped = false;
        function sample(time: number) {
          clock.seek(time);
          shapes.add(surface.outerHTML);
          const rect = svg.getBoundingClientRect();
          const body = surface.getBoundingClientRect();
          clipped ||= rect.x !== bounds.x || rect.y !== bounds.y || rect.width !== 96 || rect.height !== 96 ||
            body.top < bounds.top || body.bottom > bounds.bottom || body.left < bounds.left || body.right > bounds.right;
          const eye = part("left-eye").getBoundingClientRect();
          const other = part("right-eye").getBoundingClientRect();
          const mouth = part("mouth").getBoundingClientRect();
          return { x: (eye.left + other.right) / 2, y: eye.y, height: eye.height, jaw: mouth.width };
        }
        const speaking = Array.from({ length: 120 }, (_, i) => sample(i * 1000 / 60));
        clock = new window.AvatarClock(sequence, 9000);
        window.show(96, undefined, undefined, undefined, { ...options, clock });
        const range = (key: "x" | "jaw") => {
          const values = speaking.map(point => point[key]);
          return Math.max(...values) - Math.min(...values);
        };
        const waiting = sample(4900), attention = sample(5500);
        const before = sample(7290);
        clock.interrupt({ pose: "replying" });
        const after = sample(7290), settled = sample(7750);
        clock.interrupt({ pose: "attention" });
        const interrupted = sample(7750);
        for (let i = 0; i <= 9 * 120; i++) sample(i * 1000 / 120);
        window.hide();
        return { tilted, expressions: new Set(expressions).size, gaze: range("x"), jaw: range("jaw"), waiting, attention,
          before, after, settled, interrupted, surfaces: shapes.size, clipped, unmounted: !document.querySelector("svg") };
      }, { definition, identity: resolveIdentity(definition), sequence: workSequence, emotions: [...avatarEmotions] });
      if (style !== "initial-face") expect(result.tilted).toBeLessThan(0);
      expect(result.expressions).toBe(avatarEmotions.length);
      expect(result.waiting.x).toBeLessThan(result.attention.x - 3);
      expect(result.waiting.height).toBeLessThan(result.attention.height);
      expect(result.gaze).toBeGreaterThan(4);
      expect(result.jaw).toBeGreaterThan(5);
      expect(result.before).toEqual(result.after);
      expect(result.settled.y).toBeGreaterThan(result.before.y + 2);
      expect(result.interrupted).toEqual(result.settled);
      expect(result.surfaces === 1).toBe(style === "initial-face");
      expect(result.clipped).toBe(false);
      expect(result.unmounted).toBe(true);
    }
  });
}, 15000);
