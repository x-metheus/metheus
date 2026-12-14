import { expect, test } from "bun:test";
import { AvatarClock, type AvatarEvent } from "../src";

const events: AvatarEvent[] = [
  { at: 0, frame: { pose: "working" } },
  { at: 80, frame: { pose: "replying" } },
  { at: 160, frame: { pose: "waiting" } },
  { at: 240, frame: { pose: "attention" } },
];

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
