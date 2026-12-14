import { DefinitionError, type AvatarDefinition } from "./definition";
import { rest, type Pose } from "./motion";
import { spring } from "./spring";

export interface ClipCue {
  name: string;
  /** Change to play the same clip again. Ordinary rerenders preserve progress. */
  id: number;
}

export interface Playback {
  cue: ClipCue;
  end: number;
  sample(time: number): Pose;
}

/** Authored gestures without spontaneous behavior or a sustained activity state. */
export function playClip(definition: AvatarDefinition, cue: ClipCue, start: number, previous?: Playback): Playback {
  const clip = definition.motion?.clips?.[cue.name];
  if (!clip) throw new DefinitionError([`Unknown clip ${cue.name}`]);
  const { duration, keyframes } = clip;
  const frames = [{ at: 0, pose: rest }, ...keyframes.map(({ at, pose }) => ({ at, pose: { ...rest, ...pose } })),
    { at: duration, pose: rest }];
  const settle = previous && previous.end > start ? spring(previous.sample, rest, start, 180) : undefined;
  const keys = Object.keys(rest) as (keyof Pose)[];
  return {
    cue,
    end: start + duration,
    sample(time) {
      const elapsed = Math.max(0, time - start);
      if (elapsed >= duration) return rest;
      const i = frames.findIndex(frame => frame.at > elapsed);
      const a = frames[i - 1]!, b = frames[i]!;
      const t = (elapsed - a.at) / (b.at - a.at);
      const weight = t * t * (3 - 2 * t);
      const pose = settle?.(Math.max(time, start)) ?? { ...rest };
      for (const key of keys) pose[key] += a.pose[key] - rest[key] + (b.pose[key] - a.pose[key]) * weight;
      return pose;
    },
  };
}
