import type { Pose } from "./motion";

/** Critically damped spring. Retain the incoming pose and tangent, never a chain of trajectories. */
export function spring(from: (time: number) => Pose, next: Pose, at: number, duration: number) {
  const position = from(at), left = from(at - 0.1), right = from(at + 0.1);
  // Keep the incoming angular velocity, but settle toward the nearest upright orientation.
  position.turn -= 360 * Math.round(position.turn / 360);
  right.turn -= 360 * Math.round((right.turn - left.turn) / 360);
  const keys = Object.keys(next) as (keyof Pose)[];
  const omega = 5.8 / duration;
  return (time: number) => {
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
