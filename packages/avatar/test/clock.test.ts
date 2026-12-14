import { expect, test } from "bun:test";
import { AvatarClock, type AvatarEvent } from "../src";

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
