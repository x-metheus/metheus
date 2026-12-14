import { expect, test } from "bun:test";
import { avatarStates, loadDefinition, resolveIdentity, workSequence, type AvatarEvent } from "../src";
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
      const eyes = new Map<string, number>();
      for (const size of [16, 24, 32, 48, 96]) {
        for (const [i, pose] of states.entries()) {
          const identity = appearances[i % appearances.length]!;
          window.show(size, { pose }, undefined, undefined, { definition, identity });
          const svg = document.querySelector("svg")!;
          const bounds = svg.getBoundingClientRect();
          const eye = svg.querySelector('[data-part="left-eye"]')!.getBoundingClientRect();
          minimumEye = Math.min(minimumEye, eye.width);
          if (size === 96) eyes.set(pose, eye.height / eye.width);
          for (const part of svg.querySelectorAll("g")) {
            const box = part.getBoundingClientRect();
            inside &&= box.left >= bounds.left && box.right <= bounds.right && box.top >= bounds.top && box.bottom <= bounds.bottom;
          }
          poses.add([...svg.querySelectorAll("g")].map(part => part.getAttribute("transform")).join("/"));
        }
      }
      return { inside, minimumEye, poses: poses.size, attention: eyes.get("attention")!, waiting: eyes.get("waiting")! };
    }, { definition, appearances, states: [...avatarStates] });
    expect(results.inside).toBe(true);
    expect(results.minimumEye).toBeGreaterThan(1);
    expect(results.attention).toBeGreaterThan(0.9);
    expect(results.waiting).toBeLessThan(0.55);
    expect(results.poses).toBe(avatarStates.length);
  });
});

test("the leaves respond to each sustained speaking beat and freeze with the body", async () => {
  const definition = catalog.get("sprouts")!;
  await withOfflineHost(async page => {
    const result = await page.evaluate(options => {
      const clock = new window.AvatarClock([{ at: 0, frame: { pose: "replying" } }], 3000);
      return (["full", "face-only"] as const).map(mode => {
        window.show(100, undefined, undefined, undefined, { ...options, clock, mode, behaviorSeed: "preview" });
        const matrix = (id: string) => document.querySelector<SVGGElement>(`[data-part="${id}"]`)!.getCTM()!;
        const angles = [];
        for (let t = 500; t < 2500; t += 40) {
          clock.seek(t);
          angles.push(matrix("stem").inverse().multiply(matrix("leaves")).b);
        }
        return Math.max(...angles) - Math.min(...angles);
      });
    }, { definition, identity: resolveIdentity(definition) });
    expect(result[0]!).toBeGreaterThan(0.01);
    expect(result[1]!).toBeLessThan(0.001);
  });
});

test.each(["sprouts", "cats", "dogs"])("%s clears the canvas through the shared completion and landing", async style => {
  const definition = catalog.get(style)!;
  const identity = resolveIdentity(definition, style === "sprouts"
    ? { variants: { pot: "footed", flowers: "daisies" } }
    : { personality: "energetic" });
  await withOfflineHost(async page => {
    const margins = await page.evaluate(({ options, workSequence }) => {
      const clock = new window.AvatarClock(workSequence, 9000);
      return [16, 96].map(size => {
        const behaviorSeed = options.definition.id === "sprouts" ? "preview" : "studio";
        window.show(size, undefined, undefined, undefined, { ...options, clock, behaviorSeed });
        const svg = document.querySelector("svg")!;
        const canvas = svg.getBoundingClientRect();
        const parts = svg.querySelectorAll("g");
        let margin = Infinity;
        for (let t = 7000; t <= 7800; t += 8) {
          clock.seek(t);
          for (const part of parts) {
            const box = part.getBoundingClientRect();
            margin = Math.min(margin, box.left - canvas.left, box.top - canvas.top, canvas.right - box.right, canvas.bottom - box.bottom);
          }
        }
        return margin;
      });
    }, { options: { definition, identity }, workSequence });
    expect(Math.min(...margins)).toBeGreaterThan(0);
  });
});

function attachmentSequence(): AvatarEvent[] {
  return [
    { at: 0, frame: { pose: "idle", cue: { kind: "done", id: "land" } } },
    { at: 1000, frame: { pose: "idle", cue: { kind: "done", id: "jump" } } },
    { at: 1250, frame: { pose: "working" } },
    { at: 1330, frame: { pose: "replying" } },
    { at: 1410, frame: { pose: "attention" } },
    { at: 1490, frame: { pose: "waiting" } },
    { at: 1570, frame: { pose: "blocked" } },
  ];
}

test.each(["sprouts", "cats", "dogs"])("%s stays joined during landing, rapid interruptions and repeated seeks", async style => {
  const definition = catalog.get(style)!;
  const sequence = attachmentSequence();
  await withOfflineHost(async page => {
    const result = await page.evaluate(({ options, sequence }) => {
      const clock = new window.AvatarClock(sequence, 2700);
      window.show(100, undefined, undefined, undefined, { ...options, clock, behaviorSeed: "studio" });
      const matrix = (id: string) => document.querySelector<SVGGElement>(`[data-part="${id}"]`)!.getCTM()!;
      const point = (m: DOMMatrix, x = 0, y = 0) => new DOMPoint(x, y).matrixTransform(m);
      const distance = (a: DOMPoint, b: DOMPoint) => Math.hypot(a.x - b.x, a.y - b.y);
      const { id } = options.definition;
      const earY = id === "cats" ? 35 : 30;
      // Points on the drawing, independent of the declared parent anchors.
      const joints: [string, string, number, number, number?, number?][] = id === "sprouts"
        ? [["pot", "stem", 50, 46, 0, 0], ["stem", "right-flower", 11, -23, 0, 3]]
        : [["chest", "head", 50, 70], ["chest", "tail", id === "cats" ? 34 : 66, 91],
          ["head", "left-ear", 30, earY], ["head", "right-ear", 70, earY]];
      let error = 0, jump = 0, lag = 0;
      const sample = (ms: number) => {
        clock.seek(ms);
        for (const [parent, child, x, y, u = x, v = y] of joints) {
          error = Math.max(error, distance(point(matrix(parent), x, y), point(matrix(child), u, v)));
        }
        if (id === "sprouts") {
          const flower = matrix("right-flower");
          lag = Math.max(lag, Math.abs(matrix("stem").inverse().multiply(flower).b));
          return point(flower);
        }
        const ear = matrix("head").inverse().multiply(matrix("left-ear"));
        const tail = matrix("chest").inverse().multiply(matrix("tail"));
        lag = Math.max(lag, Math.abs(ear.b - tail.b));
        return point(matrix("head"), 50, 48);
      };
      const checkpoints = [130, 290, 470, 740, 1250, 1300, 1410, 1700, 2200];
      const direct = checkpoints.map(sample);
      for (const hz of [60, 120]) {
        let last = sample(0);
        for (let i = 1; i <= hz * 2.5; i++) {
          const current = sample(i * 1000 / hz);
          jump = Math.max(jump, distance(current, last));
          last = current;
        }
      }
      const replayError = Math.max(...checkpoints.reverse().map(ms => distance(sample(ms), direct.pop()!)));
      return { jump, error, lag, replayError };
    }, { options: { definition, identity: resolveIdentity(definition) }, sequence });
    expect(result.error).toBeLessThan(0.001);
    expect(result.jump).toBeLessThan(6);
    expect(result.replayError).toBeLessThan(0.001);
    expect(result.lag).toBeGreaterThan(0.08);
  });
});

for (const style of ["voxel-art", "voxel-bot"]) {
  test(`${style} keeps feet planted and joints connected through rebound, interruption and rest`, async () => {
    const definition = catalog.get(style)!;
    const identity = resolveIdentity(definition, { personality: "energetic",
      variants: style === "voxel-art" ? { hair: "crest" } : { antenna: "fork" } });
    const sequence = attachmentSequence();
    sequence.push({ at: 1900, frame: { pose: "idle" } });
    await withOfflineHost(async page => {
      const result = await page.evaluate(({ options, sequence }) => {
        const clock = new window.AvatarClock(sequence, 3100);
        window.show(140, undefined, undefined, undefined, { ...options, clock, behavior: { breathing: false } });
        const svg = document.querySelector("svg")!;
        const matrix = (id: string) => svg.querySelector<SVGGElement>(`[data-part="${id}"]`)!.getCTM()!;
        const point = (m: DOMMatrix, x: number, y: number) => new DOMPoint(x, y).matrixTransform(m);
        const distance = (a: DOMPoint, b: DOMPoint) => Math.hypot(a.x - b.x, a.y - b.y);
        const foot = point(matrix("base"), 40, 125);
        const top = svg.querySelector('[data-part="antenna"]') ?? svg.querySelector('[data-part="head"]')!;
        const rest = point(matrix("head"), 64, 26);
        let error = 0, jump = 0, turn = 0, lift = 0, compression = 0, margin = Infinity;
        for (const hz of [60, 120]) {
          let previous = rest;
          for (let i = 0; i <= hz * 3; i++) {
            clock.seek(i * 1000 / hz);
            const base = matrix("base"), chest = matrix("chest"), head = matrix("head");
            const socket = point(head, 64, 26);
            error = Math.max(error, distance(foot, point(base, 40, 125)),
              distance(point(chest, 60, 82), point(head, 60, 82)));
            if (options.identity.style === "voxel-bot") error = Math.max(error, distance(socket, point(matrix("antenna"), 0, 0)));
            // The torso telescopes over the legs, whose upper edge is at y=96.
            const waist = point(chest, 60, 106);
            margin = Math.min(margin, waist.y - point(base, 60, 96).y, top.getBoundingClientRect().top - svg.getBoundingClientRect().top);
            turn = Math.max(turn, Math.abs(chest.inverse().multiply(head).b));
            jump = Math.max(jump, distance(socket, previous));
            lift = Math.max(lift, rest.y - socket.y);
            compression = Math.max(compression, 24 - distance(waist, point(chest, 60, 82)));
            previous = socket;
          }
        }
        const settle = distance(rest, point(matrix("head"), 64, 26));
        // This breath peaks during the upward rebound, reducing headroom.
        window.show(140, undefined, undefined, undefined, { ...options, clock, behaviorSeed: "5" });
        for (let t = 240; t <= 390; t += 8) {
          clock.seek(t);
          margin = Math.min(margin, top.getBoundingClientRect().top - svg.getBoundingClientRect().top);
        }
        return { error, jump, turn, lift, compression, margin, settle };
      }, { options: { definition, identity }, sequence });
      expect(result.error).toBeLessThan(0.001);
      expect(result.margin).toBeGreaterThan(0);
      expect(result.jump).toBeLessThan(6);
      expect(result.turn).toBeGreaterThan(0.05);
      expect(result.lift).toBeGreaterThan(5);
      expect(result.compression).toBeGreaterThan(2);
      expect(result.settle).toBeLessThan(0.1);
    });
  });
}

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
    expect(positions[0]!.x).toBeCloseTo(47.32);
    expect(positions[0]!.y).toBeCloseTo(50);
    expect(positions[0]!.degrees).toBeCloseTo(15);
    expect(positions[1]!.x).toBeCloseTo(30);
    expect(positions[1]!.y).toBeCloseTo(60);
    expect(positions[1]!.degrees).toBeCloseTo(45);
    expect(positions[2]).toEqual(positions[0]);
  });
});
