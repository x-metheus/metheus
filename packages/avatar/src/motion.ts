import type { AvatarDefinition } from "./definition";
import type { AvatarEmotion, AvatarFrame, AvatarState } from "./frame";

// Translations use hundredths of the canvas. Angles use degrees.
export const rest = {
  gazeX: 0, gazeY: 0, eyes: 1, smile: 1, jaw: 0, mouthOpacity: 1,
  lean: 0, turn: 0, lift: 0, scale: 1, stretch: 1, opacity: 1,
  scan: 0, bob: 0, speech: 0, blink: 1, breath: 1, pulse: 0,
};
export type Pose = typeof rest;
type State = Partial<Pose> & { emotion: AvatarEmotion };

const expressions: Record<AvatarEmotion, Partial<Pose>> = {
  neutral: { smile: 0.25 },
  happy: { smile: 1, eyes: 0.75 },
  curious: { smile: 0.32, eyes: 1.08, jaw: 0.24 },
  focused: { smile: 0.45, eyes: 0.86 },
  concerned: { smile: -0.85, eyes: 0.55 },
};

const states: Record<AvatarState, State> = {
  idle: { emotion: "neutral", smile: 1, scan: 1.5 },
  queued: { emotion: "neutral", lift: 3, stretch: 0.8, eyes: 0.7, bob: 0.8 },
  thinking: { emotion: "curious", gazeX: 4, gazeY: -4, lean: 7, scan: 1 },
  working: { emotion: "focused", gazeY: 1, scan: 3.2, bob: 1.3, lean: 3 },
  reading: { emotion: "focused", gazeY: 3, scan: 5, lean: -3 },
  writing: { emotion: "focused", gazeY: 2, scan: 4, lean: 6, bob: 1.6 },
  replying: { emotion: "neutral", gazeY: -1, jaw: 0.52, speech: 1, scan: 3.8, bob: 1.7, stretch: 1.04 },
  searching: { emotion: "curious", scan: 6, gazeY: -2, scale: 1.05, lean: -5 },
  executing: { emotion: "focused", eyes: 0.64, lift: 2, lean: 5, bob: 2.2, stretch: 0.94 },
  waiting: { emotion: "neutral", gazeX: -4, gazeY: -4, lean: -8, scale: 0.91, eyes: 0.86 },
  attention: { emotion: "curious", jaw: 0.54, lift: -1.6, scale: 1.11, blink: 0, breath: 0.2 },
  blocked: { emotion: "concerned", lift: 3, lean: 9, stretch: 0.8, scale: 0.94, blink: 0 },
  sleeping: { emotion: "neutral", eyes: 0.09, lift: 3, lean: -6, jaw: 0.2, blink: 0 },
  unknown: { emotion: "neutral", smile: 0, eyes: 0.6, scale: 0.7, blink: 0, breath: 0 },
};

export function important(pose: AvatarState) {
  return pose === "attention" || pose === "blocked" || pose === "unknown";
}

export function target(definition: AvatarDefinition, frame: AvatarFrame): Pose {
  const { motion } = definition;
  const { emotion, ...state } = { ...states[frame.pose], ...motion?.states?.[frame.pose] };
  const override = !important(frame.pose) && frame.emotion;
  const name = override || emotion || states[frame.pose].emotion;
  const face = { ...expressions[name], ...motion?.expressions?.[name] };
  return withRest(override ? { ...state, ...face } : { ...face, ...state });
}

export function withRest(changes: { [K in keyof Pose]?: number | undefined }): Pose {
  const pose = { ...rest };
  for (const key of Object.keys(rest) as (keyof Pose)[]) {
    pose[key] = changes[key] ?? rest[key];
  }
  return pose;
}
