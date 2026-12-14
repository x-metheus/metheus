import { expect, test } from "bun:test";
import { AvatarClock, avatarScenarios, type AvatarEvent } from "../src";

test("work recordings only celebrate confirmed completion, including a mid-gesture interruption", () => {
  const recordings = avatarScenarios.map(({ events, duration }) => {
    const clock = new AvatarClock(events, duration);
    return events.map(({ at }) => {
      clock.seek(at);
      const { pose, cue } = clock.frame;
      return cue ? `${pose}+${cue.kind}` : pose;
    }).join(" ");
  });
  expect(recordings).toEqual([
    "queued working replying idle+done",
    "working replying working replying working replying idle+done",
    "working waiting working replying idle+done",
    "queued working replying working waiting attention waiting idle+done",
    "working blocked queued working replying idle+done",
    "working unknown idle",
    "working idle+done working replying",
    "queued working replying working waiting attention blocked unknown working",
  ]);
  const interrupted = avatarScenarios[6]!.events;
  expect(interrupted[2]!.at - interrupted[1]!.at).toBe(400);
  expect(avatarScenarios[7]!.events.map(event => event.at)).toEqual([0, 80, 160, 240, 320, 400, 480, 560, 640]);
});

const events: AvatarEvent[] = [
  { at: 0, frame: { pose: "working" } },
  { at: 80, frame: { pose: "replying" } },
  { at: 160, frame: { pose: "waiting" } },
  { at: 240, frame: { pose: "attention" } },
];

test("playback steps pause at frame boundaries and replay resumes from the beginning", () => {
  const clock = new AvatarClock(events, 1000);
  clock.speed = 0.25;
  clock.play();
  expect(clock.playing).toBe(true);
  clock.step(1);
  expect(clock.playing).toBe(false);
  expect(clock.time).toBeCloseTo(16.667, 2);
  clock.step(-1);
  expect(clock.time).toBe(0);
  clock.seek(1000);
  clock.play();
  expect(clock.frame.pose).toBe("working");
  expect(clock.speed).toBe(0.25);
  clock.pause();
  expect(clock.playing).toBe(false);
});

test("a selected loop constrains playback but leaves the entire recording inspectable", () => {
  const clock = new AvatarClock(events, 1000);
  for (const range of [[80, 80], [100, 80], [0, 1001], [-1, 500], [0, NaN]] as const) {
    expect(() => { clock.loop = range; }).toThrow(RangeError);
  }
  clock.loop = [80, 240];
  clock.play();
  expect(clock.time).toBe(80);
  clock.pause();
  clock.seek(300);
  expect(clock.frame.pose).toBe("attention");
  clock.play();
  expect(clock.frame.pose).toBe("replying");
  clock.loop = undefined;
  clock.seek(1000);
  expect(clock.playing).toBe(false);
});

test("a live interrupt replaces the future at the playhead and survives backward seeks", () => {
  const clock = new AvatarClock(events, 1000);
  clock.seek(159);
  expect(clock.frame.pose).toBe("replying");
  clock.seek(160);
  expect(clock.frame.pose).toBe("waiting");
  clock.interrupt({ pose: "blocked" });
  clock.seek(2000);
  expect(clock.time).toBe(1000);
  expect(clock.frame.pose).toBe("blocked");
  clock.seek(-1);
  expect(clock.frame.pose).toBe("working");
  clock.seek(160);
  expect(clock.frame.pose).toBe("blocked");
});
