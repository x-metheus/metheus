import { expect, test } from "bun:test";
import { avatarStates, type AvatarClock, type AvatarFrame, type AvatarIdentity, type AvatarProps } from "../src";
import { withOfflineHost } from "./offline";
import { workSequence } from "../src/replay";
import { pixelbot } from "../src/styles/pixelbot";

declare global {
  interface Window {
    AvatarClock: typeof AvatarClock;
    show(size: number, frame?: AvatarFrame, choices?: Partial<AvatarIdentity>, detail?: AvatarProps["detail"],
      options?: Partial<AvatarProps>): void;
    hide(): void;
  }
}

test("reduced motion holds readable poses and gives requests and failures priority over smiles and done", async () => {
  await withOfflineHost(async page => {
    await page.emulateMedia({ reducedMotion: "reduce" });
    const stills = await page.evaluate(states => {
      function still(frame: AvatarFrame) {
        window.show(96, frame);
        const svg = document.querySelector("svg")!;
        return { eyes: svg.querySelector('[data-part="left-eye"]')!.outerHTML,
          mouth: svg.querySelector('[data-part="mouth"]')!.outerHTML };
      }
      return states.map(pose => ({ pose, normal: still({ pose }),
        happy: still({ pose, emotion: "happy", cue: { kind: "done", id: pose } }) }));
    }, [...avatarStates]);
    const poses = new Map(stills.map(s => [s.pose, s]));
    for (const key of ["attention", "blocked", "unknown"] as const) {
      expect(poses.get(key)!.normal).toEqual(poses.get(key)!.happy);
    }
    expect(poses.get("working")!.normal.mouth).not.toEqual(poses.get("working")!.happy.mouth);
    expect(poses.get("waiting")!.normal.eyes).not.toEqual(poses.get("attention")!.normal.eyes);
    expect(poses.get("blocked")!.normal.mouth).not.toEqual(poses.get("unknown")!.normal.mouth);
    expect(new Set(stills.map(s => JSON.stringify(s.normal))).size).toBe(avatarStates.length);
  });
}, 15000);

test("mouth variants keep their distinct silhouettes while changing expression at full and compact sizes", async () => {
  await withOfflineHost(async page => {
    const results = await page.evaluate(() => {
      const samples = [];
      for (const size of [16, 96]) {
        for (const emotion of ["happy", "concerned"] as const) {
          samples.push(["smile", "slot", "grin"].map(mouth => {
            window.show(size, { pose: "working", emotion }, { variants: { mouth } }, undefined, { mode: "static" });
            return document.querySelector('[data-part="mouth"] path')!.getAttribute("d");
          }));
        }
      }
      return samples;
    });
    for (const group of results) expect(new Set(group).size).toBe(3);
    for (let i = 0; i < 3; i++) {
      expect(results[0]![i]).not.toEqual(results[1]![i]);
      expect(results[2]![i]).not.toEqual(results[3]![i]);
    }
  });
}, 15000);

test("the wide grin stays below the eyes during speech, attention and completion", async () => {
  await withOfflineHost(async page => {
    const gap = await page.evaluate(sequence => {
      const clock = new window.AvatarClock(sequence, 9000);
      let minimum = Infinity;
      for (const detail of ["compact", "full"] as const) {
        window.show(96, undefined, { variants: { mouth: "grin", eyes: "block" } }, detail, { clock, behaviorSeed: "preview" });
        const bounds = (id: string) => document.querySelector(`[data-part="${id}"]`)!.getBoundingClientRect();
        for (let i = 0; i < 9000; i += 16) {
          clock.seek(i);
          minimum = Math.min(minimum, bounds("mouth").top - bounds("left-eye").bottom);
        }
      }
      return minimum;
    }, workSequence);
    expect(gap).toBeGreaterThan(1);
  });
}, 15000);

test("live updates keep phase and stop scheduling when still, offscreen, hidden or unmounted", async () => {
  await withOfflineHost(async page => {
    const result = await page.evaluate(async definition => {
      const tick = window.requestAnimationFrame.bind(window);
      let scheduled = 0;
      window.requestAnimationFrame = callback => { scheduled++; return tick(callback); };
      async function frames(count: number) {
        for (let i = 0; i < count; i++) await new Promise(tick);
      }
      async function running() {
        await frames(3);
        const before = scheduled;
        await frames(3);
        return scheduled > before;
      }
      const frame: AvatarFrame = { pose: "replying" };
      window.show(96, frame);
      const svg = document.querySelector("svg")!;
      const active = await running();
      const before = svg.outerHTML;
      window.show(96, { ...frame });
      const repeated = svg.outerHTML;
      await frames(3);
      const animated = svg.outerHTML !== repeated;
      svg.style.marginTop = "2000px";
      const offscreen = await running();
      svg.style.marginTop = "0";
      const resumed = await running();
      Object.defineProperty(document, "hidden", { configurable: true, value: true });
      document.dispatchEvent(new Event("visibilitychange"));
      const hidden = await running();
      Reflect.deleteProperty(document, "hidden");
      document.dispatchEvent(new Event("visibilitychange"));
      window.show(96, frame, undefined, undefined, { mode: "static" });
      const still = await running();
      window.show(96);
      const identity = await running();
      window.show(96, frame);
      await frames(3);
      window.hide();
      const unmounted = await running();
      const play = (name: string) => window.show(96, undefined, undefined, undefined, { definition, clip: { name, id: 1 } });
      play("loop");
      const looping = await running();
      window.show(96, undefined, undefined, undefined, { definition });
      const stopped = await running();
      play("once");
      await new Promise(resolve => setTimeout(resolve, 120));
      const finished = await running();
      play("loop");
      await frames(3);
      window.hide();
      const left = await running();
      return { active, animated, preserved: before === repeated, resumed, offscreen, hidden, still, identity, unmounted,
        looping, stopped, finished, left };
    }, { ...pixelbot, motion: { clips: {
      once: { duration: 100, keyframes: [{ at: 50, pose: { lean: 5 } }] },
      loop: { repeat: true, duration: 100, keyframes: [{ at: 50, pose: { lean: 5 } }] },
    } } });
    expect(result).toEqual({ active: true, animated: true, preserved: true, resumed: true,
      offscreen: false, hidden: false, still: false, identity: false, unmounted: false,
      looping: true, stopped: false, finished: false, left: false });
  });
}, 15000);

test("a repeated state or cue and a fleeting ordinary phase do not restart motion", async () => {
  await withOfflineHost(async page => {
    const matches = await page.evaluate(() => {
      const frame: AvatarFrame = { pose: "idle", cue: { kind: "done", id: "one" } };
      const clock = new window.AvatarClock([{ at: 0, frame }], 3000);
      window.show(96, undefined, undefined, undefined, { clock, behaviorSeed: "studio" });
      const sample = (at: number) => {
        clock.seek(at);
        return document.querySelector("svg")!.innerHTML;
      };
      const expected = [300, 1300, 2000].map(sample);
      clock.seek(160);
      clock.interrupt(frame);
      clock.seek(800);
      clock.interrupt({ pose: "idle" });
      clock.seek(900);
      clock.interrupt(frame);
      clock.seek(1780);
      clock.interrupt({ pose: "executing" });
      clock.seek(1860);
      clock.interrupt({ pose: "idle" });
      return [300, 1300, 2000].map((at, i) => sample(at) === expected[i]);
    });
    expect(matches).toEqual([true, true, true]);
  });
}, 15000);

test("the same visible trajectory survives backward seeks, rapid updates and interrupting done at either refresh rate", async () => {
  await withOfflineHost(async page => {
    const result = await page.evaluate(sequence => {
      const clock = new window.AvatarClock(sequence, 9000);
      window.show(96, undefined, undefined, undefined, { clock, behaviorSeed: "studio" });
      const svg = document.querySelector("svg")!;
      const part = (id: string) => svg.querySelector<SVGGElement>(`[data-part="${id}"]`)!;
      const panel = part("panel").outerHTML;
      const eye = part("left-eye");
      const mouth = part("mouth");
      const origin = svg.getBoundingClientRect();
      const sample = (ms: number) => {
        clock.seek(ms);
        const rect = eye.getBoundingClientRect();
        return { x: rect.x - origin.x + rect.width / 2, y: rect.y - origin.y + rect.height / 2,
          height: rect.height, mouth: mouth.getBoundingClientRect().width };
      };
      const before = sample(7300);
      const entering = sample(7299);
      clock.seek(7300);
      clock.interrupt({ pose: "working" });
      const start = sample(7300);
      const leaving = sample(7301);
      const settled = sample(7700);
      for (const [i, pose] of (["thinking", "waiting", "replying", "attention"] as const).entries()) {
        clock.seek(7700 + 80 * i);
        clock.interrupt({ pose });
      }
      const response = sample(8120);
      let maxJump = 0, inBounds = true, fixed = true;
      function render(hz: number) {
        let last = sample(0);
        const checkpoints = [];
        for (let i = 0; i <= 9 * hz; i++) {
          const current = sample(i * 1000 / hz);
          if (i % (hz / 60) === 0) checkpoints.push(current);
          maxJump = Math.max(maxJump, Math.hypot(current.x - last.x, current.y - last.y));
          fixed &&= part("panel").outerHTML === panel;
          for (const id of ["left-eye", "right-eye", "mouth"]) {
            const rect = part(id).getBoundingClientRect();
            inBounds &&= rect.left > origin.left + 4 && rect.right < origin.right - 4 &&
              rect.top > origin.top + 4 && rect.bottom < origin.bottom - 4;
          }
          last = current;
        }
        return checkpoints;
      }
      const slow = render(60);
      const fast = render(120);
      const speaking = slow.slice(120, 186);
      return { before, start, settled, entering, leaving, response, maxJump, fixed, inBounds,
        same: JSON.stringify(slow) === JSON.stringify(fast),
        speech: Math.max(...speaking.map(p => p.mouth)) - Math.min(...speaking.map(p => p.mouth)),
        blink: Math.min(...slow.map(p => p.height)), waiting: sample(5000), attention: sample(5280) };
    }, workSequence);
    expect(result.fixed && result.inBounds && result.same).toBe(true);
    expect(result.maxJump).toBeLessThan(3);
    expect(result.blink).toBeLessThan(6);
    expect(result.speech).toBeGreaterThan(5);
    expect(result.waiting.x).toBeLessThan(25);
    for (const pose of [result.response, result.attention]) {
      expect(Math.abs(pose.x - 28)).toBeLessThan(0.5);
      expect(pose.height).toBeGreaterThan(28);
    }
    expect(result.start).toEqual(result.before);
    expect(result.settled.y - result.start.y).toBeGreaterThan(5);
    for (const axis of ["x", "y", "height", "mouth"] as const) {
      const incoming = result.before[axis] - result.entering[axis];
      const outgoing = result.leaving[axis] - result.start[axis];
      expect(Math.abs(incoming - outgoing)).toBeLessThan(0.03);
    }
  });
}, 15000);
