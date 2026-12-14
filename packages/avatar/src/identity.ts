import type { AvatarDefinition } from "./definition";

/** Serializable appearance, independent of activity, size and playback time. */
export interface AvatarIdentity {
  style: string;
  seed: string;
  palette: string;
  colors: Record<string, string>;
  variants: Record<string, string>;
  personality: "calm" | "curious" | "playful" | "focused" | "energetic" | "sleepy";
}

export function resolveIdentity(definition: AvatarDefinition): AvatarIdentity {
  return {
    style: definition.id,
    seed: "",
    palette: definition.defaultPalette,
    colors: { ...definition.palettes[definition.defaultPalette] },
    variants: {},
    personality: "calm",
  };
}
