import { Animation, replay } from "./animation";
import { createBehavior, type AvatarBehavior, type Personality } from "./behavior";
import type { AvatarClock } from "./clock";
import type { AvatarDefinition, AvatarPart } from "./definition";
import type { AvatarFrame, MotionMode } from "./frame";
import { target } from "./motion";
import { bindPointer, type AvatarInteraction } from "./interaction";
import { createPainter } from "./paint";
import { onFrame } from "./scheduler";

/** React supplies new inputs. Only this binding subscribes to time and writes to SVG. */
export function mountAvatar(svg: SVGSVGElement, definition: AvatarDefinition, seed: string, personality: Personality, clock?: AvatarClock) {
  let paint: ReturnType<typeof createPainter>;
  let artwork: string | undefined;
  const reduced = matchMedia("(prefers-reduced-motion: reduce)");
  const recorded = clock && replay(definition, personality, clock);
  const cycles = createBehavior(seed, personality);
  let behavior: AvatarBehavior | undefined;
  let interaction: AvatarInteraction | undefined;
  let pointer: ReturnType<typeof bindPointer> | undefined;
  const start = performance.now();
  let frame: AvatarFrame | undefined;
  let mode: MotionMode = "full";
  let animation: Animation | undefined;
  let stop: (() => void) | undefined;
  let inView: boolean | undefined;
  let disposed = false;
  let stillFrame: AvatarFrame | undefined;

  function draw(now: number) {
    const input = clock?.frame ?? frame;
    if (!input) return;
    if (reduced.matches || mode === "static") {
      if (stillFrame?.pose !== input.pose || stillFrame.emotion !== input.emotion) {
        paint(target(definition, input), mode);
        stillFrame = input;
      }
      return;
    }
    stillFrame = undefined;
    const at = clock?.time ?? now - start;
    const pose = cycles(recorded ? recorded() : animation!.sample(at), at, behavior);
    pointer?.apply(pose, input.pose, personality.amplitude);
    paint(pose, mode);
  }

  function refresh() {
    stop?.();
    stop = undefined;
    pointer?.dispose();
    pointer = undefined;
    if (disposed || document.hidden || !inView) return;
    draw(performance.now());
    if (reduced.matches || mode === "static") return;
    if (interaction?.trackPointer || interaction?.hover || interaction?.press) {
      pointer = bindPointer(svg, interaction, () => {
        // A paused recording has no scheduled frame to pick up the pointer change.
        if (clock && !clock.playing) draw(performance.now());
      });
    }
    stop = clock ? clock.observe() : onFrame(draw);
  }

  const observer = new IntersectionObserver(entries => {
    inView = entries[entries.length - 1].isIntersecting;
    refresh();
  });
  observer.observe(svg);
  reduced.addEventListener("change", refresh);
  document.addEventListener("visibilitychange", refresh);
  const unsubscribe = clock?.subscribe(() => {
    if (inView !== false && !document.hidden) draw(performance.now());
  });

  return {
    update(input: AvatarFrame | undefined, nextMode: MotionMode, key: string, parts: AvatarPart[],
      options?: AvatarBehavior, reactions?: AvatarInteraction) {
      const changed = mode !== nextMode || artwork !== key || reactions?.trackPointer !== interaction?.trackPointer ||
        reactions?.hover !== interaction?.hover || reactions?.press !== interaction?.press;
      const movementChanged = behavior?.blink !== options?.blink || behavior?.gaze !== options?.gaze ||
        behavior?.breathing !== options?.breathing;
      interaction = reactions;
      behavior = options;
      if (artwork !== key) {
        paint = createPainter(svg, parts, definition.canvas);
        artwork = key;
      }
      mode = nextMode;
      if (input && !clock) {
        const at = performance.now() - start;
        if (animation) animation.update(input, at);
        else animation = new Animation(definition, personality, input, at);
      }
      frame = input;
      if (changed) {
        stillFrame = undefined;
        refresh();
      }
      if (inView === undefined || (!changed && inView && !document.hidden && (movementChanged || reduced.matches || mode === "static"))) {
        draw(performance.now());
      }
    },
    dispose() {
      disposed = true;
      stop?.();
      pointer?.dispose();
      unsubscribe?.();
      observer.disconnect();
      reduced.removeEventListener("change", refresh);
      document.removeEventListener("visibilitychange", refresh);
      paint();
    },
  };
}
