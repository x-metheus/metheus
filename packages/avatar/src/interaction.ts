import { important, type Pose } from "./motion";
import type { AvatarState } from "./frame";

/** Local reactions on the SVG. All are off by default and leave host click handling alone. */
export interface AvatarInteraction {
  trackPointer?: boolean;
  hover?: boolean;
  press?: boolean;
}

export function hasInteraction(options: AvatarInteraction | undefined): options is AvatarInteraction {
  return !!(options?.trackPointer || options?.hover || options?.press);
}

const events = ["pointerenter", "pointermove", "pointerdown", "pointerup", "pointerleave", "pointercancel"] as const;
const clamp = (value: number) => Math.max(-1, Math.min(1, value));

export function bindPointer(svg: SVGSVGElement, options: AvatarInteraction, redraw: () => void) {
  let inside = false, pressed = false, x = 0, y = 0;
  function handle(event: PointerEvent) {
    inside = event.type !== "pointerleave" && event.type !== "pointercancel";
    if (!inside || event.type === "pointerup") pressed = false;
    if (event.type === "pointerdown" && event.button === 0) pressed = true;
    if (inside && options.trackPointer) {
      const rect = svg.getBoundingClientRect();
      x = clamp(2 * (event.clientX - rect.left) / (rect.width || 1) - 1);
      y = clamp(2 * (event.clientY - rect.top) / (rect.height || 1) - 1);
    }
    redraw();
  }
  for (const type of events) svg.addEventListener(type, handle);
  return {
    apply(pose: Pose, state: AvatarState, amplitude: number) {
      if (important(state)) {
        inside = pressed = false;
        return false;
      }
      if (!inside || !(options.trackPointer || options.hover || (options.press && pressed))) return false;
      if (options.trackPointer) {
        // Aim at the pointer instead of adding its displacement to an ongoing scan.
        pose.gazeX = 3.5 * x * amplitude;
        pose.gazeY = 1.5 * y * amplitude;
      }
      if (options.press && pressed) {
        pose.lift += 1.8 * amplitude;
        pose.stretch *= 1 - 0.08 * amplitude;
      } else if (options.hover) {
        pose.lift -= 1.2 * amplitude;
        pose.scale *= 1 + 0.03 * amplitude;
      }
      return true;
    },
    dispose() {
      for (const type of events) svg.removeEventListener(type, handle);
    },
  };
}
