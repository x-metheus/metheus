import type { AvatarEvent } from "./clock";

/** Common recording for the authoring preview and offline host. */
export const workSequence: readonly AvatarEvent[] = [
  { at: 0, frame: { pose: "queued" } },
  { at: 700, frame: { pose: "working" } },
  { at: 1800, frame: { pose: "replying" } },
  { at: 3200, frame: { pose: "working" } },
  { at: 4100, frame: { pose: "waiting" } },
  { at: 5100, frame: { pose: "attention" } },
  { at: 6100, frame: { pose: "waiting" } },
  { at: 7000, frame: { pose: "idle", cue: { kind: "done", id: "complete" } } },
];
