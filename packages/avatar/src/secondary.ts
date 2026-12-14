import type { AvatarDefinition } from "./definition";
import type { Pose } from "./motion";

export type Sample = Pose & { secondary?: ReadonlyMap<string, number> };

// Integrate on the recording's time grid, independent of display refresh rate.
// A fractional step is only projected for display, never carried into the next tick.
const step = 8;
const dt = step / 1000;
const drive = (pose: Pose) => pose.lean - 0.55 * pose.lift + 14 * (pose.stretch - 1);

export function secondaryMotion(definition: AvatarDefinition, start: number, body: (at: number) => Pose) {
  const springs = definition.parts.flatMap(({ id, spring }) => spring ? [{
    id, ...spring, omega: 2 * Math.PI * spring.frequency, position: 0, velocity: 0,
  }] : []);
  if (!springs.length) return;
  let last = start;
  function reset() {
    const initial = drive(body(last));
    for (const spring of springs) {
      spring.position = initial;
      spring.velocity = 0;
    }
  }
  reset();
  const angles = new Map<string, number>();
  return (at: number, pose?: Pose) => {
    // Skip settled history on long seeks or when returning from a hidden tab.
    if (at - last > 4000) {
      last += Math.floor((at - last - 4000) / step) * step;
      reset();
    }
    while (last + step <= at) {
      last += step;
      const target = drive(body(last));
      for (const spring of springs) {
        const { position, velocity, omega, damping } = spring;
        spring.velocity += dt * omega * (omega * (target - position) - 2 * damping * velocity);
        spring.position += dt * spring.velocity;
      }
    }
    if (pose) {
      const target = drive(pose);
      for (const { id, position, velocity, strength } of springs) {
        angles.set(id, strength * (position + velocity * (at - last) / 1000 - target));
      }
    }
    return angles;
  };
}
