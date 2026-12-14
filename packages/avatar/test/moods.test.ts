import { expect, test } from "bun:test";
import { avatarStates, resolveIdentity, workSequence, type AvatarFrame } from "../src";
import { catalog } from "../src/catalog";
import { withOfflineHost } from "./offline";

const moods = catalog.get("moods")!;
const identities = [
  resolveIdentity(moods),
  resolveIdentity(moods, { variants: { face: "round", eyes: "tall", mouth: "bow" } }),
  resolveIdentity(moods, { variants: { face: "cushion", eyes: "almond", mouth: "grin" } }),
];

test("Moods reproduces seeded faces, honors overrides and rejects unreadable eyes and mouths", () => {
  expect(moods.name).toBe("Moods");
  expect(resolveIdentity(moods)).toMatchObject({
    colors: { face: "#fcd34d", ink: "#1e293b" },
    variants: { face: "wide", eyes: "round", mouth: "smirk" },
  });
  const seed = "orbit";
  expect(resolveIdentity(moods, { seed })).toMatchObject({
    palette: "lagoon", variants: { face: "round", eyes: "round", mouth: "smirk" },
  });
  expect(Object.keys(moods.palettes).length).toBeGreaterThanOrEqual(8);
  for (const palette of Object.keys(moods.palettes)) {
    for (const face of ["wide", "round", "cushion"]) {
      for (const eyes of ["round", "tall", "almond"]) {
        for (const mouth of ["smirk", "bow", "grin"]) {
          const variants = { face, eyes, mouth };
          const identity = resolveIdentity(moods, { seed, variants, palette, personality: "playful" });
          expect(identity).toMatchObject({ variants, palette, personality: "playful" });
        }
      }
    }
  }
  for (const ink of ["#fcd34d", "#ffffff"]) {
    expect(() => resolveIdentity(moods, { colors: { ink } })).toThrow(/contrast/);
  }
});

test("Moods retains each silhouette and morphs both eyes and mouth in reduced motion", async () => {
  await withOfflineHost(async page => {
    await page.emulateMedia({ reducedMotion: "reduce" });
    const results = await page.evaluate(({ definition, identities, states }) => {
      return [16, 96].flatMap(size => identities.map(identity => {
        function still(frame: AvatarFrame) {
          window.show(size, frame, undefined, undefined, { definition, identity });
          const svg = document.querySelector("svg")!;
          const shape = (id: string) => svg.querySelector(`[data-part="${id}"] path`)!.getAttribute("d");
          return { face: shape("face"), eyes: shape("eyes"), mouth: shape("mouth"), image: svg.innerHTML };
        }
        const poses = states.map(pose => still({ pose }).image);
        const happy = still({ pose: "working", emotion: "happy" });
        const concerned = still({ pose: "working", emotion: "concerned" });
        const attention = still({ pose: "attention" });
        const important = still({ pose: "attention", emotion: "happy", cue: { kind: "done", id: "end" } });
        return { size, happy, concerned, count: new Set(poses).size, held: attention.image === important.image };
      }));
    }, { definition: moods, identities, states: [...avatarStates] });
    for (const { happy, concerned, count, held } of results) {
      expect(held).toBe(true);
      expect(count).toBe(avatarStates.length);
      expect(happy.face).toEqual(concerned.face);
      expect(happy.eyes).not.toEqual(concerned.eyes);
      expect(happy.mouth).not.toEqual(concerned.mouth);
    }
    for (const size of [16, 96]) {
      const examples = results.filter(result => result.size === size);
      for (const part of ["face", "eyes", "mouth"] as const) {
        expect(new Set(examples.map(item => item.happy[part])).size).toBe(3);
      }
    }
  });
}, 15000);

test("Moods looks away, holds attention and speaks without shifting the canvas", async () => {
  await withOfflineHost(async page => {
    const result = await page.evaluate(({ definition, identity, sequence }) => {
      const clock = new window.AvatarClock(sequence, 9000);
      window.show(100, undefined, undefined, undefined, { definition, identity, clock, behaviorSeed: "preview" });
      const svg = document.querySelector("svg")!;
      const bounds = (id: string) => svg.querySelector(`[data-part="${id}"]`)!.getBoundingClientRect();
      const center = (rect: DOMRect) => rect.left + rect.width / 2;
      const canvas = svg.getBoundingClientRect();
      function sample(time: number) {
        clock.seek(time);
        const eyes = bounds("eyes"), face = bounds("face");
        return { gaze: center(bounds("pupils")) - center(eyes), eyes: eyes.height, mouth: bounds("mouth").width,
          top: face.top, clipped: face.top < canvas.top || face.bottom > canvas.bottom ||
            face.left < canvas.left || face.right > canvas.right || center(svg.getBoundingClientRect()) !== center(canvas) };
      }
      const frames = Array.from({ length: 540 }, (_, i) => sample(i * 1000 / 60));
      const speech = frames.slice(132, 190);
      const eyes = svg.querySelector<SVGPathElement>('[data-part="eyes"] path')!;
      const pupils = svg.querySelector<SVGPathElement>('[data-part="pupils"] path')!;
      const { x, y, height } = pupils.getBBox();
      const centerOfPupil = new DOMPoint(x + height / 2, y + height / 2);
      let detached = false;
      for (const pose of ["waiting", "reading", "thinking", "searching"] as const) {
        clock.seek(0);
        clock.interrupt({ pose });
        for (let t = 0; t < 3400; t += 1000 / 60) {
          clock.seek(t);
          const toEyes = eyes.getCTM()!.inverse().multiply(pupils.getCTM()!);
          detached ||= !eyes.isPointInFill(centerOfPupil.matrixTransform(toEyes));
        }
      }
      function range(values: number[]) { return Math.max(...values) - Math.min(...values); }
      return { detached, clipped: frames.some(frame => frame.clipped), blink: Math.min(...frames.map(frame => frame.eyes)),
        gaze: range(speech.map(frame => frame.gaze)), mouth: range(speech.map(frame => frame.mouth)),
        bob: range(speech.map(frame => frame.top)), waiting: frames[300]!.gaze,
        attention: frames.slice(324, 360).map(frame => frame.gaze) };
    }, { definition: moods, identity: resolveIdentity(moods), sequence: workSequence });
    expect(result.detached).toBe(false);
    expect(result.clipped).toBe(false);
    expect(result.blink).toBeLessThan(3);
    expect(result.gaze).toBeGreaterThan(2);
    expect(result.mouth).toBeGreaterThan(5);
    expect(result.bob).toBeGreaterThan(2);
    expect(result.waiting).toBeLessThan(-2);
    for (const gaze of result.attention) expect(Math.abs(gaze)).toBeLessThan(0.1);
  });
}, 15000);

test("Moods keeps contours open and continuous through a change of emotion and interrupted completion", async () => {
  await withOfflineHost(async page => {
    const results = await page.evaluate(({ definition, identities, sequence }) => {
      // Signed area catches a lip folding through itself even when its bounding box stays wide.
      function area(path: SVGPathElement) {
        const length = path.getTotalLength();
        let previous = path.getPointAtLength(0), twiceArea = 0;
        for (let i = 1; i <= 12; i++) {
          const next = path.getPointAtLength(length * i / 12);
          twiceArea += previous.x * next.y - previous.y * next.x;
          previous = next;
        }
        return twiceArea / 2;
      }
      return [16, 96].flatMap(size => identities.map(identity => {
        const clock = new window.AvatarClock(sequence, 9000);
        window.show(size, undefined, undefined, undefined, { definition, identity, clock, behaviorSeed: "preview" });
        const svg = document.querySelector("svg")!;
        const eyes = svg.querySelector<SVGPathElement>('[data-part="eyes"] path')!;
        const mouth = svg.querySelector<SVGPathElement>('[data-part="mouth"] path')!;
        function contours() {
          return [eyes, mouth].map(path => {
            const length = path.getTotalLength();
            return Array.from({ length: 16 }, (_, i) => {
              // Sample between subpath boundaries so the two eyes never share a sample.
              const { x, y } = path.getPointAtLength((i + 0.5) * length / 16);
              return [x.toFixed(2), y.toFixed(2)];
            });
          });
        }
        clock.seek(9000);
        const rest = contours();
        clock.seek(7180);
        clock.interrupt({ pose: "idle", emotion: "concerned" });
        clock.seek(7260);
        const moving = svg.innerHTML;
        clock.interrupt({ pose: "replying" });
        const continuous = moving === svg.innerHTML;
        clock.seek(7600);
        clock.interrupt({ pose: "idle" });
        const eye = eyes.cloneNode() as SVGPathElement;
        let minArea = Infinity;
        for (let t = 7180; t < 8100; t += 1000 / 60) {
          clock.seek(t);
          for (const contour of eyes.getAttribute("d")!.split("M").slice(1)) {
            eye.setAttribute("d", `M${contour}`);
            minArea = Math.min(minArea, area(eye));
          }
          minArea = Math.min(minArea, area(mouth));
        }
        clock.seek(9000);
        const settled = contours();
        window.hide();
        return { minArea, continuous, rest, settled, unmounted: !document.querySelector("svg") };
      }));
    }, { definition: moods, identities, sequence: workSequence });
    for (const { minArea, continuous, rest, settled, unmounted } of results) {
      expect(minArea).toBeGreaterThan(40);
      expect(continuous && unmounted).toBe(true);
      expect(settled).toEqual(rest);
    }
  });
}, 15000);
