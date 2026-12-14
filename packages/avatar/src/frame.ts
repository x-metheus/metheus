export const avatarStates = [
  "idle", "queued", "thinking", "working", "reading", "writing", "replying",
  "searching", "executing", "waiting", "attention", "blocked", "sleeping", "unknown",
] as const;

export type AvatarState = typeof avatarStates[number];
export type AvatarEmotion = "neutral" | "happy" | "curious" | "focused" | "concerned";
export type AvatarAction = "done";

/** Reuse the cue ID across updates to the same one-time action. */
export interface AvatarFrame {
  pose: AvatarState;
  emotion?: AvatarEmotion;
  cue?: { kind: AvatarAction; id: string };
}
