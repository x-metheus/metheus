import { expect, test } from "bun:test";
import { avatarPersonalities, resolveIdentity, type AvatarPersonality } from "../src";
import { clay } from "../src/styles/clay";
import { withOfflineHost } from "./offline";

test("idle has irregular blinks, double blinks and gaze holds that can be isolated from breathing", async () => {
  await withOfflineHost(async page => {
    const result = await page.evaluate(() => {
      const clock = new window.AvatarClock([{ at: 0, frame: { pose: "idle" } }], 60000);
      function inspect(blink: boolean, gaze: boolean, breathing: boolean) {
        window.show(96, undefined, undefined, undefined, { clock, behaviorSeed: "garden", behavior: { blink, gaze, breathing } });
        const eye = document.querySelector('[data-part="left-eye"]')!;
        const closures: number[] = [];
        let closed = false, last = 0, hold = 0;
        const holds: number[] = [], heights = new Set<number>();
        for (let at = 0; at < clock.duration; at += 40) {
          clock.seek(at);
          const bounds = eye.getBoundingClientRect();
          if (bounds.height < 12 && !closed) closures.push(at);
          closed = bounds.height < 12;
          if (last === bounds.x) hold += 40;
          else {
            if (hold) holds.push(hold);
            hold = 0;
          }
          last = bounds.x;
          heights.add(bounds.y);
        }
        return { closures, holds, heights: heights.size };
      }
      return { face: inspect(true, true, false), body: inspect(false, false, true), still: inspect(false, false, false) };
    });
    const intervals = result.face.closures.slice(1).map((at, i) => at - result.face.closures[i]!);
    expect(intervals.some(ms => ms >= 200 && ms <= 400)).toBe(true);
    expect(new Set(intervals.filter(ms => ms > 1000)).size).toBeGreaterThan(4);
    expect(Math.max(...intervals)).toBeLessThan(6000);
    expect(new Set(result.face.holds).size).toBeGreaterThan(4);
    expect(result.body.closures).toEqual([]);
    expect(result.body.heights).toBeGreaterThan(10);
    expect(result.still).toEqual({ closures: [], holds: [], heights: 1 });
  });
}, 15000);

test("pointer reactions are opt-in, yield to urgent and reduced poses, and release listeners and playback", async () => {
  await withOfflineHost(async page => {
    const result = await page.evaluate(async () => {
      const clock = new window.AvatarClock([{ at: 0, frame: { pose: "idle" } }], 3000);
      const interaction = { trackPointer: true, hover: true, press: true };
      const show = (enabled: boolean) => window.show(96, undefined, undefined, undefined,
        { clock, behaviorSeed: "pointer", ...(enabled && { interaction }) });
      show(false);
      const tick = () => new Promise(requestAnimationFrame);
      const svg = document.querySelector("svg")!;
      await new Promise<void>(resolve => {
        const observer = new IntersectionObserver(([entry]) => {
          if (!entry?.isIntersecting) return;
          observer.disconnect();
          resolve();
        });
        observer.observe(svg);
      });
      // The engine's observer may run after this test's observer in the same delivery cycle.
      await tick();
      const target: EventTarget = svg;
      const listeners = new Set<string>();
      const add = target.addEventListener.bind(target), remove = target.removeEventListener.bind(target);
      target.addEventListener = (type, handler, options) => { listeners.add(type); add(type, handler, options); };
      target.removeEventListener = (type, handler, options) => { listeners.delete(type); remove(type, handler, options); };
      const fire = (type: string, x = 0) => {
        svg.dispatchEvent(new PointerEvent(type, { clientX: svg.getBoundingClientRect().left + x }));
        return svg.innerHTML;
      };
      const initial = svg.innerHTML;
      const disabled = fire("pointerdown");
      show(true);
      const hover = fire("pointerenter", 48), look = fire("pointermove", 86), press = fire("pointerdown", 86);
      const release = fire("pointerup", 86);
      fire("pointerdown", 86);
      const protectedStates = ["attention", "blocked", "unknown"] as const;
      const protectedPoses = protectedStates.map(pose => {
        clock.interrupt({ pose });
        const held = fire("pointerdown", 86);
        show(false);
        const matches = held === svg.innerHTML;
        show(true);
        return matches;
      });
      clock.interrupt({ pose: "idle" });
      await new Promise<void>(resolve => {
        const stop = clock.subscribe(() => {
          if (clock.time === 0) return;
          stop();
          resolve();
        });
        clock.play();
      });
      const running = clock.time > 0;
      window.hide();
      const stoppedAt = clock.time;
      await tick(); await tick();
      return { optedOut: initial === disabled, reactions: new Set([initial, hover, look, press]).size,
        released: release === look, protectedPoses, running, stopped: clock.time === stoppedAt, listeners: listeners.size };
    });
    expect(result).toEqual({ optedOut: true, reactions: 4, released: true, protectedPoses: [true, true, true],
      running: true, stopped: true, listeners: 0 });
    await page.emulateMedia({ reducedMotion: "reduce" });
    expect(await page.evaluate(async () => {
      window.show(96, { pose: "idle" }, undefined, undefined, { interaction: { trackPointer: true, hover: true, press: true } });
      await new Promise(requestAnimationFrame);
      await new Promise(requestAnimationFrame);
      const svg = document.querySelector("svg")!;
      const before = svg.innerHTML;
      svg.dispatchEvent(new PointerEvent("pointerdown"));
      await new Promise(requestAnimationFrame);
      return before === svg.innerHTML;
    })).toBe(true);
  });
}, 15000);

test("without a live frame, pointer reactions restore the original artwork and never start playback", async () => {
  await withOfflineHost(async page => {
    await page.evaluate(() => {
      const interaction = { trackPointer: true, hover: true, press: true };
      window.show(48, undefined, undefined, undefined, { interaction });
      const request = window.requestAnimationFrame.bind(window);
      window.requestAnimationFrame = callback => {
        document.body.dataset.requested = "true";
        return request(callback);
      };
    });
    const avatar = page.getByRole("img", { name: "Preview" });
    const before = await avatar.innerHTML();
    await avatar.hover({ position: { x: 6, y: 24 } });
    const left = await avatar.innerHTML();
    expect(left).not.toBe(before);
    await avatar.hover({ position: { x: 42, y: 24 } });
    const right = await avatar.innerHTML();
    expect(right).not.toBe(left);
    await page.mouse.down();
    expect(await avatar.innerHTML()).not.toBe(right);
    await page.mouse.up();
    expect(await avatar.innerHTML()).toBe(right);
    await page.mouse.move(100, 100);
    expect(await avatar.innerHTML()).toBe(before);
    expect(await page.evaluate(() => document.body.dataset.requested)).toBeUndefined();
  });
}, 15000);

test("press-only avatars leave the original eyes unchanged while hovering", async () => {
  await withOfflineHost(async page => {
    await page.evaluate(options => window.show(48, undefined, undefined, undefined, options),
      { definition: clay, identity: resolveIdentity(clay), interaction: { press: true } });
    const avatar = page.getByRole("img", { name: "Preview" });
    const before = await avatar.innerHTML();
    await avatar.hover();
    expect(await avatar.innerHTML()).toBe(before);
    await page.mouse.down();
    expect(await avatar.innerHTML()).not.toBe(before);
    await page.mouse.up();
    expect(await avatar.innerHTML()).toBe(before);
  });
}, 15000);

test("selecting a still avatar preserves the stationary pointer through connection and idle", async () => {
  await withOfflineHost(async page => {
    await page.clock.install();
    const show = (pose?: "unknown" | "idle") => page.evaluate(pose => {
      window.show(48, pose && { pose }, undefined, undefined, {
        interaction: { trackPointer: true, hover: true, press: true },
        mode: pose === "unknown" ? "static" : "full",
        behavior: { blink: false, gaze: false, breathing: false },
      });
    }, pose);
    await show();
    const avatar = page.getByRole("img", { name: "Preview" });
    const eye = page.locator('[data-part="left-eye"]');
    await avatar.click({ position: { x: 44, y: 24 } });
    await show("unknown");
    await show("idle");
    await page.clock.runFor(1200);
    const looking = await eye.boundingBox();
    await page.mouse.move(120, 120);
    await page.clock.runFor(100);
    expect(looking!.x).toBeGreaterThan((await eye.boundingBox())!.x + 0.5);
  });
}, 15000);

test("changing personality during live activity does not repeat a completed gesture", async () => {
  await withOfflineHost(async page => {
    await page.clock.install();
    const show = (personality: AvatarPersonality) => page.evaluate(personality => {
      window.show(96, { pose: "idle", cue: { kind: "done", id: "one" } }, { personality }, undefined,
        { behavior: { blink: false, gaze: false, breathing: false } });
    }, personality);
    const eye = page.locator('[data-part="left-eye"]');
    await show("calm");
    await eye.waitFor();
    await page.clock.runFor(1200);
    const settled = await eye.boundingBox();
    await show("playful");
    await page.clock.runFor(290);
    expect(await eye.boundingBox()).toEqual(settled);
  });
}, 15000);

test("the same character moves differently for each personality and reproduces a seeded replay", async () => {
  await withOfflineHost(async page => {
    const result = await page.evaluate(personalities => {
      const clock = new window.AvatarClock([
        { at: 0, frame: { pose: "idle" } }, { at: 500, frame: { pose: "working" } },
      ], 3000);
      function preview(personality: AvatarPersonality, behaviorSeed: string) {
        clock.seek(0);
        window.show(96, undefined, { personality, seed: "orbit" }, undefined, { clock, behaviorSeed });
        const svg = document.querySelector("svg")!;
        const artwork = Array.from(svg.querySelectorAll("path"), path => path.outerHTML).join("");
        const positions = [0, 700, 1800, 2300].map(time => {
          clock.seek(time);
          return svg.querySelector('[data-part="left-eye"]')!.getBoundingClientRect().toJSON();
        });
        return { artwork, positions };
      }
      const previews = personalities.map(personality => preview(personality, "a"));
      const independent = preview("calm", "b");
      window.hide();
      return { previews, independent, repeated: preview("calm", "a") };
    }, [...avatarPersonalities]);
    expect(new Set(result.previews.map(item => item.artwork)).size).toBe(1);
    expect(new Set(result.previews.map(item => JSON.stringify(item.positions))).size).toBe(6);
    expect(result.previews[0]!.positions).not.toEqual(result.independent.positions);
    expect(result.previews[0]).toEqual(result.repeated);
  });
}, 15000);
