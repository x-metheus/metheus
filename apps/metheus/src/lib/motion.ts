export const motionLevels = ["full", "reduced", "off"] as const;
export type MotionLevel = typeof motionLevels[number];

export function isMotionLevel(value: unknown): value is MotionLevel {
  return motionLevels.some(level => level === value);
}

export function savedMotion(value: string | null, legacyAnimateAvatars: string | null): MotionLevel {
  if (value === null && legacyAnimateAvatars === "false") return "reduced";
  return isMotionLevel(value) ? value : "full";
}

export function resolveMotion(setting: MotionLevel, prefersReducedMotion: boolean): MotionLevel {
  return prefersReducedMotion && setting === "full" ? "reduced" : setting;
}
