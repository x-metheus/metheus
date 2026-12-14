import type { AvatarEvent } from "./clock";
import type { AvatarState } from "./frame";

/** Common recording for the authoring preview and offline host. */
export const workSequence: readonly AvatarEvent[] = [
  { at: 0, frame: { pose: "queued" } },
  { at: 700, frame: { pose: "working" } },
  { at: 1800, frame: { pose: "replying" } },
  { at: 3200, frame: { pose: "working" } },
  { at: 4100, frame: { pose: "waiting" } },
  { at: 5100, frame: { pose: "attention" } },
  { at: 6100, frame: { pose: "waiting" } },
  complete(7000),
];

function complete(at: number): AvatarEvent {
  return { at, frame: { pose: "idle", cue: { kind: "done", id: "complete" } } };
}

function state(at: number, pose: AvatarState): AvatarEvent {
  return { at, frame: { pose } };
}

/** Deterministic examples shared by the offline host and Playground. Times are in ms. */
export const avatarScenarios: readonly { name: string; duration: number; events: readonly AvatarEvent[] }[] = [
  {
    name: "Normal work", duration: 5500,
    events: [state(0, "queued"), state(700, "working"), state(2000, "replying"), complete(3500)],
  },
  {
    name: "Multiple replies", duration: 8000,
    events: [state(0, "working"), state(900, "replying"), state(2000, "working"), state(3000, "replying"),
      state(4000, "working"), state(4900, "replying"), complete(6000)],
  },
  {
    name: "Delegation", duration: 7000,
    events: [state(0, "working"), state(1100, "waiting"), state(2800, "working"), state(3800, "replying"), complete(5000)],
  },
  { name: "Approval", duration: 9000, events: workSequence },
  {
    name: "Blocked and retry", duration: 7600,
    events: [state(0, "working"), state(1000, "blocked"), state(2700, "queued"), state(3400, "working"),
      state(4500, "replying"), complete(5600)],
  },
  {
    name: "Reconnect", duration: 4200,
    events: [state(0, "working"), state(1200, "unknown"), state(2700, "idle")],
  },
  {
    name: "Interrupted celebration", duration: 4200,
    events: [state(0, "working"), complete(1200), state(1600, "working"), state(2800, "replying")],
  },
  {
    name: "Rapid changes · 80 ms", duration: 1600,
    events: [state(0, "queued"), state(80, "working"), state(160, "replying"), state(240, "working"),
      state(320, "waiting"), state(400, "attention"), state(480, "blocked"), state(560, "unknown"), state(640, "working")],
  },
];
