export const avatarStates = [
  "idle", "queued", "thinking", "working", "reading", "writing", "replying",
  "searching", "executing", "waiting", "attention", "blocked", "sleeping", "unknown",
] as const;

export type AvatarState = typeof avatarStates[number];
export const avatarPersonalities = ["calm", "curious", "playful", "focused", "energetic", "sleepy"] as const;
export type AvatarPersonality = typeof avatarPersonalities[number];
export const avatarEmotions = ["neutral", "happy", "curious", "focused", "concerned"] as const;
export type AvatarEmotion = typeof avatarEmotions[number];
export type MotionMode = "full" | "face-only" | "body-only" | "static";
export type AvatarAction = "done";

/** Reuse the cue ID across updates to the same one-time action. */
export interface AvatarFrame {
  pose: AvatarState;
  emotion?: AvatarEmotion;
  cue?: { kind: AvatarAction; id: string };
}
