import type { AvatarClock, AvatarEvent } from "./clock";
import type { AvatarDefinition } from "./definition";
import type { AvatarFrame } from "./frame";
import { important, target, type Pose } from "./motion";
import { secondaryMotion, type Sample } from "./secondary";

// at (ms), lift, lean, stretch, eyelid change. Anticipation, jump, landing, settle.
const done = [
  [0, 0, 0, 0, 0], [130, 3, -5, -0.17, -0.35], [290, -7, 8, 0.1, -0.3],
  [470, 2, 0, -0.12, -0.15], [590, -1, 0, 0.04, 0], [740, 0, 0, 0, 0],
] as const;
const leap = [
  [0, 0, 0, 0, 0], [180, 5, -6, -0.2, -0.3], [430, -10, 0, 0.04, -0.5],
  [680, 4, 0, -0.18, -0.2], [815, -2, 0, 0.07, 0], [970, 0, 0, 0, 0],
] as const;
type Gesture = typeof done | typeof leap;

function smooth(t: number) {
  return t * t * (3 - 2 * t);
}

function gesture(pose: Pose, elapsed: number, steps: Gesture) {
  if (elapsed <= 0 || elapsed >= steps.at(-1)![0]) return;
  const i = steps.findIndex(([at]) => at >= elapsed);
  const a = steps[i - 1]!, b = steps[i]!;
  const t = smooth((elapsed - a[0]) / (b[0] - a[0]));
  const tween = (key: 1 | 2 | 3 | 4) => a[key] + (b[key] - a[key]) * t;
  if (steps === leap) {
    const airborne = Math.min(1, Math.max(0, (elapsed - leap[1][0]) / (leap[3][0] - leap[1][0])));
    pose.turn += 360 * smooth(airborne);
    pose.scale -= 0.1 * Math.sin(Math.PI * airborne) ** 2;
  }
  pose.lift += tween(1);
  pose.lean += tween(2);
  pose.stretch += tween(3);
  pose.eyes += tween(4);
}

function phase(seed: string) {
  let hash = 2166136261;
  for (const c of seed) hash = Math.imul(hash ^ c.charCodeAt(0), 16777619);
  return (hash >>> 0) / 4294967296 * 3200;
}

// Keep phase on the instance timeline. Only the amplitudes change during a transition.
function cycles(p: Pose, ms: number) {
  const blink = Math.max(0, 1 - Math.abs(ms % 3200 - 1600) / 92);
  p.eyes *= 1 - 0.93 * p.blink * blink * blink * (3 - 2 * blink);
  p.gazeX += p.scan * Math.tanh(2 * Math.sin(ms * 0.004));
  p.jaw += p.speech * (0.32 * Math.sin(ms * 0.026) + 0.13 * Math.sin(ms * 0.039));
  p.lift += p.bob * Math.sin(ms * 0.011) + p.breath * Math.sin(ms * 0.0023);
  p.stretch += p.breath * 0.018 * Math.cos(ms * 0.0023);
  p.lean += p.bob * Math.sin(ms * 0.005);
  p.pulse = p.breath * Math.sin(ms * 0.009);
  return p;
}

function same(a: AvatarFrame, b: AvatarFrame) {
  return a.pose === b.pose && a.emotion === b.emotion;
}

/** One active trajectory, plus at most one short-lived ordinary state. */
export class Animation {
  private readonly offset: number;
  private readonly steps: Gesture;
  private readonly seen = new Set<string>();
  private action = -Infinity;
  private pending: AvatarEvent | undefined;
  private trajectory: (ms: number) => Pose;
  private readonly secondary: ReturnType<typeof secondaryMotion>;

  constructor(private readonly definition: AvatarDefinition, seed: string, private frame: AvatarFrame, at = 0) {
    this.offset = phase(seed);
    this.steps = definition.motion?.turnAtSize ? leap : done;
    const initial = target(definition, frame);
    this.trajectory = () => ({ ...initial });
    if (this.consume(frame)) this.action = at;
    this.secondary = secondaryMotion(definition, at, time => this.body(time));
  }

  private consume({ cue, pose }: AvatarFrame) {
    if (!cue || this.seen.has(cue.id)) return false;
    this.seen.add(cue.id);
    return !important(pose);
  }

  update(frame: AvatarFrame, at: number) {
    this.advance(at);
    const trigger = this.consume(frame);
    if (!trigger && same(frame, this.pending?.frame ?? this.frame)) return;
    this.pending = undefined;
    if (!trigger && same(frame, this.frame)) return;
    if (!trigger && !important(frame.pose) && frame.pose !== "replying" &&
        frame.pose !== this.frame.pose && at >= this.action + this.steps.at(-1)![0]) {
      this.pending = { frame, at: at + 85 };
    } else {
      this.transition(frame, at, trigger);
    }
  }

  private advance(at: number) {
    if (this.pending && this.pending.at <= at) {
      this.transition(this.pending.frame, this.pending.at, false);
      this.pending = undefined;
    }
  }

  private transition(frame: AvatarFrame, at: number, trigger: boolean) {
    this.secondary?.(at);
    const next = target(this.definition, frame);
    const timing = this.definition.motion?.transitions;
    const urgent = important(frame.pose);
    const duration = urgent ? timing?.attention ?? 150 : timing?.ordinary ?? 260;
    const omega = 5.8 / duration;
    const previous = this.trajectory;
    const interrupt = trigger || frame.pose !== this.frame.pose;
    const from = (time: number) => {
      const pose = previous(time);
      if (interrupt) gesture(pose, time - this.action, this.steps);
      return pose;
    };
    const position = from(at), left = from(at - 0.1), right = from(at + 0.1);
    // Keep the incoming angular velocity, but settle toward the nearest upright orientation.
    position.turn -= 360 * Math.round(position.turn / 360);
    right.turn -= 360 * Math.round((right.turn - left.turn) / 360);
    if (interrupt) this.action = trigger ? at : -Infinity;
    this.frame = frame;
    const keys = Object.keys(next) as (keyof Pose)[];
    // Closed-form critically damped spring, initialized with the incoming tangent.
    // Keep only the sampled boundary values, never a chain of previous animations.
    this.trajectory = time => {
      const t = time - at;
      const pose = { ...next };
      const decay = Math.exp(-omega * t);
      for (const key of keys) {
        const delta = position[key] - next[key];
        const velocity = (right[key] - left[key]) / 0.2;
        pose[key] += (delta + (velocity + omega * delta) * t) * decay;
      }
      return pose;
    };
  }

  sample(at: number): Sample {
    this.advance(at);
    const pose = this.body(at);
    return this.secondary ? { ...pose, secondary: this.secondary(at, pose) } : pose;
  }

  private body(at: number) {
    const pose = this.trajectory(at);
    gesture(pose, at - this.action, this.steps);
    return cycles(pose, at + this.offset);
  }
}

/** Rebuild only on rewinds or edits. Forward seeks advance the same springs as playback. */
export function replay(definition: AvatarDefinition, seed: string, clock: AvatarClock) {
  let events: readonly AvatarEvent[] | undefined;
  let animation: Animation;
  let index = 0, last = -1;
  return () => {
    if (clock.events !== events || clock.time < last) {
      events = clock.events;
      animation = new Animation(definition, seed, events[0]!.frame);
      index = 1;
    }
    last = clock.time;
    while (index < events.length) {
      const { at, frame } = events[index]!;
      if (at > last) break;
      animation.update(frame, at);
      index++;
    }
    return animation.sample(last);
  };
}
